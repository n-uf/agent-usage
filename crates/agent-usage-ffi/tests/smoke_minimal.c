/* The smallest host there is: one folder of its own, and a measurement it already has. No
 * provider asked, no credential, no network, no environment. It publishes the measurement,
 * reads the selection back, and gets what contract/v2 says it must.
 *
 *   smoke_minimal <an empty folder of this user's>
 */
#include <stdio.h>
#include <stdlib.h>
#include <string.h>

#include "agent_usage.h"

static int failures = 0;

static void check(int good, const char *what, const char *got) {
    if (!good) {
        fprintf(stderr, "FAIL: %s: %s\n", what, got ? got : "(null)");
        failures++;
    }
}

static int has(const char *text, const char *part) { return text && strstr(text, part) != NULL; }

#define SEAT "anthropic/s-9de432187002a1d3"

/* 23 December 2026, 09:00:00 and 09:03:00 UTC */
#define MEASURED "2026-12-23T09:00:00Z"
#define NOW "1798016580"

int main(int argc, char **argv) {
    if (argc != 2 || argv[1][0] != '/') {
        fprintf(stderr, "usage: smoke_minimal <absolute path of an empty folder>\n");
        return 64;
    }
    const char *root = argv[1];
    char request[4096];

    char *r = au_v2_seat_key("{\"vendor\": \"anthropic\", \"accountId\": \"acct-example\", "
                             "\"organizationId\": \"org-personal\"}");
    check(has(r, SEAT), "the example's seat key", r);
    au_free(r);

    r = au_v2_local_seat_key("{\"machineId\": \"machine-example\", \"vendor\": \"google\", "
                             "\"product\": \"antigravity\", \"profile\": \"default\"}");
    check(has(r, "\"google/local-edfe66d90b5c9017\""), "the example's local key", r);
    au_free(r);
    /* and this machine's own, whose id the library knows */
    r = au_v2_local_seat_key("{\"vendor\": \"google\", \"product\": \"antigravity\", \"profile\": \"default\"}");
    check(has(r, "\"google/local-") && !has(r, "error"), "this machine's local key", r);
    au_free(r);

    /* before anything is known */
    snprintf(request, sizeof request,
             "{\"now\": " NOW ", \"ownerRoot\": \"%s\", \"seatKey\": \"" SEAT "\", \"product\": \"claude\"}", root);
    r = au_v2_peek(request);
    check(has(r, "\"snapshot\":null") && has(r, "\"resultVersion\":1"), "nothing is known yet", r);
    au_free(r);

    snprintf(request, sizeof request,
             "{\"now\": " NOW ", \"ownerRoot\": \"%s\", \"identity\": {\"verifiedSeatKey\": \"" SEAT "\"}, \"record\": {"
             "\"schemaVersion\": 2, \"producerVersion\": \"1.0\", \"vendor\": \"anthropic\", \"product\": \"claude\","
             "\"seatKey\": \"" SEAT "\", \"verifiedIdentity\": \"claimed\", \"credits\": [],"
             "\"checks\": [{\"source\": \"subscription_api\", \"outcome\": \"ok\", \"checkedAt\": \"" MEASURED "\"}],"
             "\"windows\": [{\"id\": \"weekly\", \"scope\": \"all\", \"cadence\": {\"kind\": \"fixed\", \"seconds\": 604800},"
             "\"state\": \"active\", \"unit\": \"percent\", \"used\": \"62\", \"limit\": \"100\", \"remaining\": \"38\","
             "\"resetsAt\": \"2026-12-24T09:00:00Z\", \"observedAt\": \"" MEASURED "\", \"timeBasis\": \"source\","
             "\"source\": \"subscription_api\"}]}}",
             root);
    r = au_v2_observe(request);
    check(has(r, "\"published\":true"), "the measurement is published", r);
    au_free(r);

    snprintf(request, sizeof request,
             "{\"now\": " NOW ", \"ownerRoot\": \"%s\", \"seatKey\": \"" SEAT "\", \"product\": \"claude\"}", root);
    r = au_v2_peek(request);
    check(has(r, "\"remaining\":\"38\"") && has(r, "\"ageSeconds\":180") && has(r, "\"freshness\":\"fresh\""),
          "it is read back with its age", r);
    /* six days and three minutes of the week are gone, and 62 percent of the limit */
    check(has(r, "\"level\":\"amber\"") && has(r, "\"verdict\":\"spare\"") && has(r, "\"blocker\":null"),
          "and with what it means", r);
    check(has(r, "\"verifiedIdentity\":\"claimed\""), "and with how its writer knew the account", r);
    printf("%s\n", r);
    au_free(r);

    /* as a peer's, the seat is listed; the lock of its refresh has one path */
    snprintf(request, sizeof request, "{\"now\": " NOW ", \"peerRoots\": [\"%s\"]}", root);
    r = au_v2_list_peer_seats(request);
    check(has(r, "\"seatKey\":\"" SEAT "\"") && has(r, "\"ageSeconds\":180"), "a peer's seat", r);
    au_free(r);
    r = au_v2_lock_path("{\"seatKey\": \"" SEAT "\", \"product\": \"claude\"}");
    check(has(r, "/n-uf-au/v2/locks/anthropic.s-9de432187002a1d3.claude.lock\""), "the lock's path", r);
    au_free(r);

    /* once more as the reader of its own record, for the refresh below */
    snprintf(request, sizeof request,
             "{\"now\": " NOW ", \"ownerRoot\": \"%s\", \"seatKey\": \"" SEAT "\", \"product\": \"claude\"}", root);

    /* there is no source, and none is needed */
    r = au_v2_refresh(request);
    check(has(r, "\"refresh\":\"no_source\"") && has(r, "\"remaining\":\"38\""), "a refresh without a source", r);
    au_free(r);

    /* what is wrong is an object too, and says nothing of what it was given */
    r = au_v2_peek("{\"now\": 1, \"seatKey\": \"ann@example.com\", \"product\": \"claude\"}");
    check(has(r, "\"kind\":\"badInput\"") && !has(r, "ann@"), "a bad key", r);
    au_free(r);

    r = au_providers();
    check(has(r, "\"claude_code\""), "the providers", r);
    au_free(r);

    if (failures) return 1;
    puts("smoke (C, a host of its own): ok");
    return 0;
}
