/* Smoke test of the direct read (agent_usage_direct.h, the consumer library) from C: version, one
 * contract case, the credential callback, the host's transport callback (canned replies, no
 * network), and the error object for a bad call. */
#include <math.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>

#include "agent_usage_direct.h"

static int failures = 0;

#define CHECK(cond, what)                                                        \
    do {                                                                         \
        if (!(cond)) {                                                           \
            fprintf(stderr, "FAIL: %s\n", what);                                 \
            failures++;                                                          \
        }                                                                        \
    } while (0)

/* ---- the host: credentials and a canned transport ---- */

typedef struct {
    int asked;      /* credential requests */
    int requests;   /* http requests */
    int bearer_ok;  /* the token came in `bearer`, and only there */
    int headers_ok; /* no header holds the token */
    int status;     /* what the canned transport answers; 0: a lost connection */
} Host;

static void token(void *ctx, AuCredentialSink *sink) {
    ((Host *)ctx)->asked++;
    au_credential_provide(sink, 0, "sk-sample-token-not-real", NULL, NAN, NULL);
}

static void denied(void *ctx, AuCredentialSink *sink) {
    ((Host *)ctx)->asked++;
    au_credential_provide(sink, 2, NULL, NULL, NAN, NULL);
}

static void http(void *ctx, const AuHttpRequest *req, AuHttpSink *sink) {
    Host *h = (Host *)ctx;
    h->requests++;
    h->bearer_ok = req->bearer && strcmp(req->bearer, "sk-sample-token-not-real") == 0;
    h->headers_ok = 1;
    for (const char *const *p = req->headers; *p; p++)
        if (strstr(*p, "sk-sample")) h->headers_ok = 0;
    if (h->status == 0) {
        au_http_fail(sink, 0, NULL);
        return;
    }
    static const char body[] =
        "{\"five_hour\": {\"utilization\": 41, \"resets_at\": \"2027-01-15T10:00:00Z\"}}";
    au_http_respond(sink, h->status, (const uint8_t *)body, sizeof body - 1);
}

int main(void) {
    const char *v = au_version();
    CHECK(v != NULL && strlen(v) > 0, "au_version");
    printf("agent-usage %s\n", v);

    char *r = au_eval("limit.full",
                      "{\"percent\": 100, \"mode\": \"display\", \"now\": 1800000000}");
    CHECK(r != NULL, "au_eval returned NULL");
    CHECK(r && strstr(r, "\"rounded100\":true") != NULL, "limit.full 100 is rounded100");
    printf("limit.full -> %s\n", r);
    au_free(r);

    r = au_eval("limit.full", "{\"percent\": 100, \"mode\": \"display\"}");
    CHECK(r && strstr(r, "\"kind\":\"badInput\"") != NULL, "there is no default clock");
    au_free(r);

    /* the reader: events in, actions out, a snapshot that restores */
    char *err = NULL;
    AuReader *reader = au_reader_new("{\"firstFetch\": 1800000000}", &err);
    CHECK(reader != NULL && err == NULL, "au_reader_new");
    const char *tick =
        "{\"event\": \"tick\", \"now\": 1800000000, \"statusLine\": null, \"folderThere\": true}";
    r = au_reader_handle(reader, tick);
    CHECK(r && strstr(r, "\"action\":\"readSignIn\"") != NULL, "a first tick asks for the sign-in");
    printf("reader.handle(tick) -> %s\n", r);
    au_free(r);
    r = au_reader_view(reader, 1800000001.0);
    CHECK(r && strstr(r, "\"stateKind\":\"idle\"") != NULL && strstr(r, "\"inFlight\":true") != NULL,
          "the view says a read is under way");
    CHECK(strstr(r, "\"kept\":null") != NULL && strstr(r, "\"loginEmail\":null") != NULL &&
              strstr(r, "\"lastLoginRead\":null") != NULL &&
              strstr(r, "\"loginRejected\":false") != NULL && strstr(r, "\"rewriteDue\":false") != NULL,
          "the view has the sign-in's members, empty before one is read");
    printf("reader.view -> %s\n", r);
    au_free(r);
    char *snap = au_reader_snapshot(reader);
    AuReader *resumed = au_reader_resume(snap, &err);
    CHECK(resumed != NULL && err == NULL, "au_reader_resume");
    r = au_reader_view(resumed, 1800000001.0);
    CHECK(r && strstr(r, "\"inFlight\":false") != NULL, "a resumed reader has no read under way");
    au_free(r);
    au_reader_free(resumed);
    AuReader *again = au_reader_restore(snap, &err);
    CHECK(again != NULL && err == NULL, "au_reader_restore");
    char *snap2 = au_reader_snapshot(again);
    CHECK(snap && snap2 && strcmp(snap, snap2) == 0, "a restored reader has the same state");
    /* the operations on a reader's snapshot, through au_eval */
    char *op_in = malloc(strlen(snap) + 64);
    CHECK(op_in != NULL, "malloc");
    sprintf(op_in, "{\"now\": 1800000001, \"reader\": %s}", snap);
    r = au_eval("reader.needs_sign_in_read", op_in);
    CHECK(r && strstr(r, "\"needsSignInRead\":") != NULL, "reader.needs_sign_in_read answers");
    au_free(r);
    r = au_eval("reader.inspect", op_in);
    CHECK(r && strstr(r, "\"forceLoginRead\":false") != NULL && strstr(r, "\"ownerByKey\":{}") != NULL,
          "reader.inspect answers the inner fields");
    au_free(r);
    free(op_in);
    au_free(snap);
    au_free(snap2);
    au_reader_free(again);
    r = au_reader_handle(reader, "{\"event\": \"nope\"}");
    CHECK(r && strstr(r, "\"kind\":\"badInput\"") != NULL, "an event that is not one is badInput");
    au_free(r);
    au_reader_free(reader);
    AuReader *none = au_reader_new("{}", &err);
    CHECK(none == NULL && err && strstr(err, "\"kind\":\"badInput\"") != NULL,
          "a config without firstFetch gives no reader and an error");
    au_free(err);
    err = NULL;
    /* the reader's intervals: given in the config, and read back from the view */
    AuReader *timed = au_reader_new(
        "{\"firstFetch\": 1800000000, \"pollSeconds\": 120, \"timing\": {\"signInRetry\": 5}}", &err);
    CHECK(timed != NULL && err == NULL, "au_reader_new with a timing");
    r = au_reader_view(timed, 1800000000.0);
    CHECK(r && strstr(r, "\"signInRetry\":5.0") != NULL && strstr(r, "\"poll\":120.0") != NULL &&
              strstr(r, "\"keptSignInRetry\":600.0") != NULL,
          "the view's timing is the given intervals over the defaults");
    au_free(r);
    au_reader_free(timed);
    AuReader *typo = au_reader_new("{\"firstFetch\": 1800000000, \"timing\": {\"signInRetyr\": 5}}", &err);
    CHECK(typo == NULL && err && strstr(err, "\"kind\":\"badInput\"") != NULL &&
              strstr(err, "signInRetyr") != NULL,
          "an unknown interval is refused by name");
    au_free(err);
    au_reader_free(NULL);

    r = au_eval("no.such.op", NULL);
    CHECK(r && strstr(r, "\"kind\":\"unknownOp\"") != NULL, "unknown op is an error object");
    au_free(r);

    r = au_eval(NULL, NULL);
    CHECK(r && strstr(r, "\"kind\":\"badInput\"") != NULL, "NULL op is an error object");
    au_free(r);

    /* a denied credential is an outcome, and no request is made */
    Host h = {0};
    AuHost host = {sizeof(AuHost), &h, denied, http};
    r = au_claude_read("{\"now\": 1800000000}", &host);
    CHECK(r && strstr(r, "\"outcome\":\"denied\"") != NULL, "denied credential is an outcome");
    CHECK(h.asked == 1 && h.requests == 0, "one credential request, no http request");
    printf("claude_read (denied) -> %s\n", r);
    au_free(r);

    /* a read through the host's transport */
    memset(&h, 0, sizeof h);
    h.status = 200;
    host.credential = token;
    r = au_claude_read("{\"now\": 1800000000}", &host);
    CHECK(r && strstr(r, "\"outcome\":\"ok\"") != NULL, "a read through the host's http is ok");
    CHECK(r && strstr(r, "\"fiveHour\":41") != NULL, "the numbers came through");
    CHECK(r && strstr(r, "sk-sample") == NULL, "the token is in no result");
    CHECK(h.requests == 1 && h.bearer_ok && h.headers_ok, "the token came in `bearer` only");
    printf("claude_read (ok) -> %s\n", r);
    au_free(r);

    /* the transport's failures are the read's failures */
    h.status = 0;
    r = au_claude_read("{\"now\": 1800000000}", &host);
    CHECK(r && strstr(r, "\"outcome\":\"offline\"") != NULL, "au_http_fail(0) is offline");
    au_free(r);
    h.status = 429;
    r = au_claude_read("{\"now\": 1800000000}", &host);
    CHECK(r && strstr(r, "\"outcome\":\"busy\"") != NULL, "a 429 is busy");
    CHECK(r && strstr(r, "\"backoffSecs\":120") != NULL, "and carries the backoff");
    au_free(r);

    /* no transport of the host's: the macOS library has none of its own */
    host.http = NULL;
    r = au_claude_read("{\"now\": 1800000000}", &host);
    CHECK(r && strstr(r, "\"kind\":\"noTransport\"") != NULL, "no http callback is noTransport");
    au_free(r);
    r = au_claude_read("{\"now\": 1800000000}", NULL);
    CHECK(r && strstr(r, "\"kind\":\"noTransport\"") != NULL, "a NULL host is noTransport");
    au_free(r);

    host.http = http;
    int before = h.asked;
    r = au_claude_read("{}", &host);
    CHECK(r && strstr(r, "\"kind\":\"badInput\"") != NULL, "a read without now is refused");
    CHECK(h.asked == before, "no credential is read for a bad request");
    au_free(r);

    au_free(NULL);

    if (failures) {
        fprintf(stderr, "%d failure(s)\n", failures);
        return 1;
    }
    puts("smoke (C): ok");
    return 0;
}
