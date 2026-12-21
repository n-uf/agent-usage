/*
 * agent_usage.h: the C ABI of agent-usage (libagent_usage.a).
 *
 * Hand-written; kept in step with crates/agent-usage-ffi/src/lib.rs (scripts/smoke.sh
 * checks that every function declared here is in the library and the other way round).
 *
 * THE RULES OF THE BOUNDARY
 *
 *  - Every function returning `char *` returns a newly allocated, NUL-terminated UTF-8
 *    JSON object and NEVER NULL. Release it with au_free(). A call that cannot be made
 *    (a NULL or non-UTF-8 argument, a request that is not what the call takes, a panic
 *    caught inside) returns {"error": "<words>", "kind": "<kind>"} instead of a result,
 *    kind being one of "badInput", "unknownOp", "noTransport", "internal". "noTransport":
 *    no host->http was given and this library has no transport of its own.
 *  - au_version() returns a static string: never NULL, never freed.
 *  - Time is an argument ("now", seconds since 1970): nothing here reads a clock.
 *  - The library never reads a credential. The host answers the credential callback with
 *    au_credential_provide(); the token is copied, used for the request and dropped, and is
 *    in no result, log or file.
 *  - Panics never cross the boundary.
 *  - Calls may block (network, `claude`, a file lock): call them off the UI thread. They
 *    may be called from any thread.
 *  - au_eval() is the contract/test surface (cl_audit's language-neutral cases); production
 *    reading goes through the au_claude_* and au_cache_* calls.
 */
#ifndef AGENT_USAGE_H
#define AGENT_USAGE_H

#include <stddef.h>
#include <stdint.h>

#ifdef __cplusplus
extern "C" {
#endif

/* The library's version, "major.minor.patch". Static; never NULL; never freed. */
const char *au_version(void);

/* Releases a string returned by this library. NULL is fine. */
void au_free(char *s);

/*
 * Runs one operation of the contract: `op` is its name ("limit.full"), `input_json` its
 * input object (NULL is "{}"). Returns the operation's JSON result, or {"error": ...,
 * "kind": "unknownOp" | "badInput"}. Never NULL; release with au_free().
 */
char *au_eval(const char *op, const char *input_json);

/* ---- credentials ------------------------------------------------------------------ */

/* Opaque: what a credential callback fills in. */
typedef struct AuCredentialSink AuCredentialSink;

/*
 * The host's credential source. Called, on the calling thread, when a call needs a token;
 * it must answer by calling au_credential_provide(sink, ...) before it returns (it may
 * block, for a Keychain prompt). Not answering means "no sign-in".
 */
typedef void (*AuCredentialCb)(void *ctx, AuCredentialSink *sink);

/*
 * Answers a credential request; call once, from inside the callback.
 *   status      0 a token (`token` required), 1 no sign-in, 2 the store refused or timed
 *               out, 3 an item that is not in a readable form.
 *   token       the access token (status 0); copied.
 *   key         the sign-in's short key, or NULL for the first 8 hex characters of the
 *               token's SHA-256 (what cl_audit uses).
 *   expires_at  seconds since 1970, or NAN when not known.
 *   plan        the plan's name as the sign-in record says it, or NULL.
 * Every string is copied before this returns.
 */
void au_credential_provide(AuCredentialSink *sink, int32_t status, const char *token,
                           const char *key, double expires_at, const char *plan);

/* ---- the host's network ------------------------------------------------------------ */

/* Opaque: where the host puts the answer to an HTTP request. Valid only inside the AuHttpCb
 * it was given to. */
typedef struct AuHttpSink AuHttpSink;

/* One GET, as the library asks the host to make it. Every pointer is valid only for the
 * duration of the callback. */
typedef struct {
    uint32_t size;               /* sizeof(AuHttpRequest) of this header */
    const char *url;             /* always https */
    const char *const *headers;  /* name, value, name, value, ..., NULL. No secret in them. */
    const char *bearer;          /* send as "Authorization: Bearer <bearer>". Valid only during
                                    the callback: never log it, never keep it (the library
                                    overwrites its copy when the callback returns). NULL: none. */
    double timeout_secs;         /* the request's whole time limit */
    size_t max_body;             /* a longer reply body is cut: do not read more */
} AuHttpRequest;

/*
 * The host's HTTP. Make the request in `req` with the host's own network stack (so system
 * proxies, PAC files and the user's own certificate authorities apply) and answer it with
 * au_http_respond() or au_http_fail() on `sink` BEFORE THE CALLBACK RETURNS. It is called on
 * the thread that called au_claude_read(): block it until the reply is in (a semaphore is
 * fine), and never call au_claude_read() on the host's main thread. Follow redirects only to
 * https on the same host (the token goes nowhere else); give any other redirect as it is.
 */
typedef void (*AuHttpCb)(void *ctx, const AuHttpRequest *req, AuHttpSink *sink);

/* The reply: `status` 100..599, `body` of `len` bytes (copied, cut at max_body). A second
 * answer to the same sink is ignored. */
void au_http_respond(AuHttpSink *sink, int32_t status, const uint8_t *body, size_t len);

/*
 * No reply. `kind`: 0 no connection (no network, a lost connection, data not allowed),
 * 1 timed out, 2 anything else. `words` (or NULL): a few words saying why, never the URL, a
 * header or the token (64 characters are kept). A second answer to the same sink is ignored.
 */
void au_http_fail(AuHttpSink *sink, int32_t kind, const char *words);

/*
 * The host's side of a call. Set `size` to sizeof(AuHost) of the header you built with: a
 * field past what the library's own header has is ignored, and one an older header lacked
 * reads as NULL. Zero the struct first, then fill it in.
 */
typedef struct {
    uint32_t size;
    void *ctx;                   /* handed to both callbacks */
    AuCredentialCb credential;   /* where tokens come from; NULL: no sign-in */
    AuHttpCb http;               /* the transport; NULL: the library's own if it was built with
                                    one (the macOS library is not), else "noTransport" */
} AuHost;

/* ---- the collector ---------------------------------------------------------------- */

/*
 * One direct read of a profile's usage from Anthropic's endpoints, with the token from
 * host->credential and the network from host->http. `host` may be NULL (no sign-in, the
 * library's own transport if any).
 *
 * Request (JSON): { "now": 1800000000,             required: when the call is made; its own
 *                                                  time moves on from it
 *                   "timeoutSecs": 20, "userAgent": "usage-dock/0.1", "source": "Anthropic",
 *                   "profile": false,              also look up the account and plan (not
 *                                                  after offline or a rejected sign-in)
 *                   "backoffSecs": 0,              your busy backoff so far
 *                   "cache": { "dir": "/path", "key": "acct/org",
 *                              "account": "acct", "organization": "org",
 *                              "maxAge": 60, "attemptGap": 5, "lockWaitSecs": 30,
 *                              "force": false } }
 * Result (JSON):  { "outcome": "ok" | "noSignIn" | "denied" | "unreadable" |
 *                   "busyElsewhere" | "signInRejected" | "busy" | "http" | "offline" |
 *                   "network" | "unexpectedReply",
 *                   "now", "signInKey", "usage", "failure", "profile", "fromCache",
 *                   "cacheProblem", "nextTry", "backoffSecs" }   absent parts are null.
 *
 * With a cache, the entry is looked at BEFORE the credential is read (a fresh entry costs the
 * host no keychain access), `key` must name the seat the credential belongs to (a profile
 * that switches account must switch its key) and `account`/`organization`, when given, must
 * match the entry's. The cache folder is the cache's alone: give it a folder of its own.
 * "busyElsewhere": another process is reading that seat; nothing was fetched. "nextTry" and
 * "backoffSecs": after "busy", when to ask again and the backoff to pass next time.
 */
char *au_claude_read(const char *request_json, const AuHost *host);

/*
 * The fallback: one short ask of the installed `claude` (initialize and get_usage over
 * stream-json, nothing kept, a cleaned environment, the profile's folder as
 * CLAUDE_CONFIG_DIR, a temporary working folder). No token is involved.
 *
 * Request: { "now": 1800000000,                    required
 *            "claude": "/Users/ann/.local/bin/claude",   required, absolute
 *            "configDir": "/Users/ann/.claude-work",     null: the default folder
 *            "timeoutSecs": 30, "graceSecs": 1.5, "source": "Claude Code",
 *            "environment": { "HOME": "..." } }           optional base environment
 * Result:  { "outcome": "answered" | "timedOut" | "exited" | "couldNotStart",
 *            "usage", "noLimits", "account": {"email","organization"}, "stop",
 *            "exitStatus", "signaled" }
 */
char *au_claude_ask(const char *request_json);

/* Reads a shared cache entry, no lock: { "dir", "key", "now" } -> { "entry": <JSON>|null }. */
char *au_cache_read(const char *request_json);

/* cl_audit's file-only places for `claude`: { "home" } -> { "path": <text>|null }. */
char *au_find_claude(const char *request_json);

#ifdef __cplusplus
}
#endif

#endif /* AGENT_USAGE_H */
