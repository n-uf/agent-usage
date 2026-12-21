/* Smoke test of libagent_usage.a from C: version, one contract case, the credential
 * callback, and the error object for a bad call. No network: the callback says "denied". */
#include <math.h>
#include <stdio.h>
#include <string.h>

#include "agent_usage.h"

static int failures = 0;

#define CHECK(cond, what)                                                        \
    do {                                                                         \
        if (!(cond)) {                                                           \
            fprintf(stderr, "FAIL: %s\n", what);                                 \
            failures++;                                                          \
        }                                                                        \
    } while (0)

static int asked = 0;

static void denied(void *ctx, AuCredentialSink *sink) {
    asked += *(int *)ctx;
    au_credential_provide(sink, 2, NULL, NULL, NAN, NULL);
}

int main(void) {
    const char *v = au_version();
    CHECK(v != NULL && strlen(v) > 0, "au_version");
    printf("agent-usage %s\n", v);

    char *r = au_eval("limit.full", "{\"percent\": 100, \"mode\": \"display\"}");
    CHECK(r != NULL, "au_eval returned NULL");
    CHECK(r && strstr(r, "\"rounded100\":true") != NULL, "limit.full 100 is rounded100");
    printf("limit.full -> %s\n", r);
    au_free(r);

    r = au_eval("no.such.op", NULL);
    CHECK(r && strstr(r, "\"kind\":\"unknownOp\"") != NULL, "unknown op is an error object");
    au_free(r);

    r = au_eval(NULL, NULL);
    CHECK(r && strstr(r, "\"kind\":\"badInput\"") != NULL, "NULL op is an error object");
    au_free(r);

    int one = 1;
    r = au_claude_read("{\"now\": 1800000000}", denied, &one);
    CHECK(r && strstr(r, "\"outcome\":\"denied\"") != NULL, "denied credential is an outcome");
    CHECK(asked == 1, "the credential callback was called once");
    printf("claude_read (denied) -> %s\n", r);
    au_free(r);

    r = au_claude_read("{}", denied, &one);
    CHECK(r && strstr(r, "\"kind\":\"badInput\"") != NULL, "a read without now is refused");
    CHECK(asked == 1, "no credential is read for a bad request");
    au_free(r);

    au_free(NULL);

    if (failures) {
        fprintf(stderr, "%d failure(s)\n", failures);
        return 1;
    }
    puts("smoke (C): ok");
    return 0;
}
