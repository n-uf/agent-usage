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
 *    kind being one of "badInput", "unknownOp", "noTransport", "internal".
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

/* ---- the collector ---------------------------------------------------------------- */

/*
 * One direct read of a profile's usage (and, by default, its account and plan) from
 * Anthropic's endpoints, with the token from `cb`.
 *
 * Request (JSON): { "now": 1800000000,             required
 *                   "timeoutSecs": 20, "userAgent": "usage-dock/0.1", "source": "Anthropic",
 *                   "profile": true,
 *                   "cache": { "dir": "/path", "key": "acct/org", "maxAge": 60,
 *                              "attemptGap": 5, "lockWaitSecs": 30, "force": false } }
 * Result (JSON):  { "outcome": "ok" | "noSignIn" | "denied" | "unreadable" |
 *                   "signInRejected" | "busy" | "http" | "offline" | "network" |
 *                   "unexpectedReply",
 *                   "now", "signInKey", "usage", "failure", "profile", "fromCache",
 *                   "cacheProblem" }   absent parts are null.
 */
char *au_claude_read(const char *request_json, AuCredentialCb cb, void *ctx);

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
