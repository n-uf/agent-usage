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
 *    kind being one of "badInput", "unknownOp", "noTransport", "unsupported", "internal".
 *    "noTransport": no host->http was given and this library has no transport of its own.
 *    "unsupported": this library was built without that provider.
 *  - au_version() returns a static string: never NULL, never freed.
 *  - Time is an argument ("now", seconds since 1970): nothing here reads a clock.
 *  - The library never reads a credential. The host answers the credential callback with
 *    au_credential_provide(); the token is copied, used for the request and dropped, and is
 *    in no result, log or file.
 *  - Panics never cross the boundary.
 *  - Calls may block (network, `claude`, a file lock): call them off the UI thread. They
 *    may be called from any thread.
 *  - au_eval() is the model's host surface: cl_audit's rules with the host's own clock and
 *    source ("now", and "source" where numbers are read, are required; there is no default
 *    clock). The 181 contract cases run against the model's fixed-clock form, which is not on
 *    this ABI. Reading goes through the au_claude_* and au_cache_* calls, and the reader's
 *    decisions through au_reader_*.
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
 * Runs one host operation: `op` is its name ("limit.full"), `input_json` its input object
 * (NULL is "{}"). An operation that judges a time takes "now" (seconds since 1970), and one
 * that reads numbers from a reply takes "source" ("endpoint", "Claude Code", "status line"
 * or the host's own word) as well; without them the call is "badInput". Returns the
 * operation's JSON result, or {"error": ..., "kind": "unknownOp" | "badInput"}. Never NULL;
 * release with au_free(). The operations are listed in docs/model.md.
 *
 * The operations on a reader take its au_reader_snapshot() text as "reader": "reader.view"
 * (the view au_reader_view() answers), "reader.needs_sign_in_read" ({"reader", "now"}: whether
 * the kept sign-in is to be read again, the rule the reader's tick applies) and, for tests and
 * diagnostics only, "reader.inspect" ({"reader"}: the reader's inner fields). "reader.inspect"
 * is not covered by this library's compatibility promises: its members may change with any
 * release. "profile.parse" also answers "accountKeys" and "organizationKeys": the sorted member
 * names, never the values, of the profile reply's account and organization objects.
 *
 * "subscription.resolve", in a library built with the subscriptions feature (the consumer
 * variant), resolves what was purchased and until when: a register of
 * contract/v2/subscription.schema.json in, its $defs/result out.
 */
char *au_eval(const char *op, const char *input_json);

/* ---- the reader ------------------------------------------------------------------- */

/*
 * One profile's reader: the rules that decide when to read, whose numbers they are, how long
 * to wait after a busy answer. Opaque. The reader decides and the host performs: an event
 * goes in as JSON, the actions to perform come out as JSON (read the sign-in, look up the
 * account, fetch usage, ask `claude`, write the status file, ...), and the host does them
 * with au_claude_read(), au_claude_ask() and its own code. Calls on one reader are
 * serialised.
 */
typedef struct AuReader AuReader;

/*
 * Makes a reader. `config_json`: { "firstFetch": <when the first read is due, required>,
 * "pollSeconds": 300, "linked": { "account", "organization", "email" },
 * "endpointSource": "endpoint", "timing": { ... } }. "timing" is optional: an object with any of
 * the reader's intervals, named as in au_reader_view()'s "timing" (poll, signInRetry,
 * keptSignInRetry, expiresSoon, resetRereadFloor, backoffFloor, backoffCap, busyWaitCap,
 * lookupRetry, lookupCap, noPlanRecheck, noPlanRetry, planCheckFloor, newSignInWindow,
 * newSignInRetries, newSignInStep, renewSpacing, endpointSource), each optional and the library's
 * value when absent; an unknown name or a value of the wrong kind is refused. "pollSeconds" and
 * "endpointSource" remain; if "timing" gives "poll" or "endpointSource" too, "timing" wins.
 * Returns the reader, to be released with au_reader_free();
 * or NULL when the config is not usable, with the error object in *error_json (release it
 * with au_free(); pass NULL for error_json to not ask for it). *error_json is set to NULL on
 * success.
 */
AuReader *au_reader_new(const char *config_json, char **error_json);

/*
 * Makes a reader from au_reader_snapshot()'s text, exactly as it was (a read that was in
 * flight is still in flight). Returns and reports as au_reader_new().
 */
AuReader *au_reader_restore(const char *snapshot_json, char **error_json);

/*
 * Makes a reader from au_reader_snapshot()'s text AFTER A RESTART: what was under way when
 * the snapshot was taken (a read in flight, a renewal) is forgotten, the answers still to come
 * are dropped as the old generation's, and the next "tick" reads again, the sign-in first.
 * Use this, not au_reader_restore(), when the program that was performing the actions is gone:
 * a reader restored as it was waits for an answer nobody will give. The numbers, the state and
 * whose they are stay. Returns and reports as au_reader_new().
 */
AuReader *au_reader_resume(const char *snapshot_json, char **error_json);

/*
 * Gives the reader one event: {"event": "tick", "now": 1800000000, "statusLine": null,
 * "folderThere": true}, the variant's name in camelCase under "event" and its fields in
 * camelCase (docs/model.md). Returns { "actions": [ {"action": "fetchUsage", ...}, ... ],
 * "state": "ok", "failing": false, "inFlight": false }: what to do, in order. An event that
 * is not one is {"error", "kind": "badInput"} and the reader is unchanged.
 */
char *au_reader_handle(AuReader *reader, const char *event_json);

/*
 * What a host shows of the reader at `now` (seconds since 1970). A time that is not known is
 * null; so is any member that has nothing. "usage" and the "usage" in "held" are the readings
 * an event carries (fiveHour, fiveHourResets, weekly, weeklyResets, fetchedAt, source, scoped,
 * credits as exact decimal text, noFiveHour).
 *
 *   { "state": "failed(\"HTTP 500\")",  the state's word, as a Swift raw value (escaped)
 *     "stateKind": "failed",            the word without its reason: idle, ok, noLogin,
 *                                       expired, failed, offline, ...
 *     "failureReason": "HTTP 500",      the reason, unescaped; null unless stateKind is failed
 *     "usage": { ... } | null,          the numbers kept
 *     "held": { "usage": { ... }, "key": "..." } | null,   a reading not yet confirmed
 *     "unconfirmed": false,             the numbers' account could not be confirmed
 *     "creditsAt": 1800000000 | null,   when credits were last read
 *     "numbersOwner": "ann@example.com" | null,    whose the numbers are
 *     "numbersAccount": "..." | null, "numbersOrganization": "..." | null,
 *     "numbersKey": "..." | null,       the sign-in key they were read with
 *     "generation": 3,                  bumps when the folder or account changes
 *     "stopped": false, "renewing": false,
 *     "nextFetch": 1800000300,          when the next read is due
 *     "noPlanSince": 1800000000 | null,
 *     "plan": "Max 5x" | null, "renewNote": "..." | null,
 *     "failing": true,                  the last read failed
 *     "inFlight": false,                a read is under way
 *     "onOtherAccount": false,          the folder signed in to another account
 *     "watchesSignIn": false,           the folder's record should be watched for a sign-in
 *     "resetReadAt": 1800007202 | null, when to read again for a full limit's reset
 *
 *     the sign-in the reader keeps (never its token):
 *     "loginEmail": "ann@example.com" | null,  the address the account lookup gave for it
 *     "kept": { "kind": "token", "key": "74036f34", "expiresAt": 1800028800 | null,
 *               "plan": "max" | null } | null,  the sign-in as last read; kind is token,
 *                                       notFound, denied or unreadable, and key, expiresAt
 *                                       and plan are null unless it is a token; the key is
 *                                       the host's short identifier of the token (by default
 *                                       the first 8 hex characters of its SHA-256)
 *     "loginRejected": false,           the endpoint refused the kept sign-in
 *     "lastLoginRead": 1800000000 | null,  when it was last read (null: never)
 *     "rewriteDue": false,              the next save writes the record even if unchanged
 *
 *     "timing": { "poll": 300, "signInRetry": 60, "keptSignInRetry": 600, "expiresSoon": 60,
 *                 "resetRereadFloor": 60, "backoffFloor": 120, "backoffCap": 600,
 *                 "busyWaitCap": 600, "lookupRetry": 60, "lookupCap": 1800,
 *                 "noPlanRecheck": 3600, "noPlanRetry": 300, "planCheckFloor": 600,
 *                 "newSignInWindow": 300, "newSignInRetries": 4, "newSignInStep": 15,
 *                 "renewSpacing": 1800, "endpointSource": "endpoint" } }
 *                                       the intervals in effect, in seconds (the library's
 *                                       defaults unless au_reader_new was given others; the
 *                                       same names go in au_reader_new's "timing")
 */
char *au_reader_view(const AuReader *reader, double now);

/* The reader's whole state as JSON: keep the text, and give it to au_reader_restore(). */
char *au_reader_snapshot(const AuReader *reader);

/* Releases a reader. NULL is fine. Not while another thread is inside a call on it. */
void au_reader_free(AuReader *reader);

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
 *                   "timeoutSecs": 20, "userAgent": "usage-dock/0.1", "source": "endpoint",
 *                   "profile": false,              also look up the account and plan (not
 *                                                  after offline or a rejected sign-in)
 *                   "backoffSecs": 0,              your busy backoff so far
 *                   "cache": { "dir": "/path", "key": "acct/org",
 *                              "account": "acct", "organization": "org",   account required
 *                              "signInKey": "74036f34",
 *                              "maxAge": 60, "attemptGap": 5, "lockWaitSecs": 30,
 *                              "force": false } }
 * Result (JSON):  { "outcome": "ok" | "noSignIn" | "denied" | "unreadable" |
 *                   "busyElsewhere" | "otherSeat" | "seatUnconfirmed" | "signInRejected" |
 *                   "busy" | "http" | "offline" | "network" | "unexpectedReply",
 *                   "now", "signInKey", "usage", "failure", "profile", "fromCache",
 *                   "cacheProblem", "nextTry", "backoffSecs" }   absent parts are null.
 *
 * With a cache, the entry is looked at BEFORE the credential is read (a fresh entry costs the
 * host no keychain access). `key` names the seat the numbers are filed under and `account` (required with a
 * cache) and `organization` are that seat's; they must match the entry's. Numbers are only
 * ever filed under a seat the token is shown to belong to: either the token's key equals
 * "signInKey" (the key the host knows belongs to the seat: nothing more is asked), or the
 * profile is looked up with the token and must name that account and organization. A token of
 * another account is "otherSeat" (its "profile" says whose) and one whose account could not
 * be looked up is "seatUnconfirmed": in both nothing is fetched and nothing is written. The cache folder is
 * the cache's alone: give it a folder of its own. "busyElsewhere": another process is reading
 * that seat (the lock timed out); nothing was fetched. A lock that cannot be made at all
 * (a folder that is not writable) is not "busy": the read goes on unshared and
 * "cacheProblem" says why. "nextTry" and "backoffSecs": after "busy", when to ask again and
 * the backoff to pass next time.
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
 *            "exitStatus", "signaled",
 *            "lockedWindows": [ { "id": "weekly", "scope": "all", "reason": "..."|null } ],
 *                                                    limits Claude refuses to go past now
 *            "rateLimitsAvailable": true|false|null } false: the account has no limits at all
 * "configDir" may be a link to a folder of this user's that others cannot write to.
 */
char *au_claude_ask(const char *request_json);

/*
 * Reads a shared cache entry, no lock: { "dir", "key", "now" } -> { "entry": <JSON>|null,
 * "cacheProblem": <words>|null }. A folder that is not there is not made and has no entries.
 * A folder that is there must be a plain folder of this user's that others cannot write to
 * (as for au_claude_read()); otherwise "entry" is null and "cacheProblem" says why. Looking
 * at the folder removes the temporary files a dead writer left in it, nothing else.
 */
char *au_cache_read(const char *request_json);

/* cl_audit's file-only places for `claude`: { "home" } -> { "path": <text>|null }. */
char *au_find_claude(const char *request_json);

/* ---- the v2 exchange --------------------------------------------------------------- */

/*
 * Programs that share readings through files of their own (contract/v2/README.md): each writes
 * under its own root and may read its peers'. None of these calls takes a token or a callback,
 * and none reads a credential. Every request and answer is a JSON object, as above, and the rules
 * of the boundary hold. A provider this library was not built with is "kind": "unsupported".
 *
 * Paths in a request are absolute. "home" is always optional: without it the home folder comes
 * from the user database, never from $HOME.
 */

/* The providers in this library: { "providers": [ { "vendor": "anthropic", "product": "claude",
 * "source": "claude_code", "passive": false, "verifiedIdentity": true }, ... ] }. */
char *au_providers(void);

/*
 * What there is of those providers' products on this machine, from files alone. Starts nothing.
 * { "home" } -> { "sources": [ { ...as in au_providers(), "folder": "~/.claude-work",
 * "seatKey": "anthropic/s-..." | null } ] }. "folder" may be a private name: for this user's
 * eyes, never for a record.
 */
char *au_discover(const char *request_json);

/*
 * { "vendor", "accountId", "organizationId" }               a vendor's stable ids
 * { "kind": "local", "vendor", "product", "profile" }       this machine's profile, no ids known
 * { "kind": "named", "vendor", "slug" }                     a name the operator chose
 *   -> { "seatKey": "anthropic/s-9de432187002a1d3" }
 * A key says that two readings are of one seat. It proves nothing about who sent one.
 */
char *au_v2_seat_key(const char *request_json);

/*
 * What is known now. Files only: no lock, no vendor call, no folder made.
 * Request: { "now": 1800000000, "seatKey", "product",   required
 *            "maxAgeSecs": 300, "ownerRoot": "/path", "peerRoots": ["/path", ...] }
 * Result:  contract/v2/result.schema.json. "snapshot" is null when nothing can be shown.
 */
char *au_v2_peek(const char *request_json);

/*
 * Publishes a measurement the host already has. No vendor call.
 * Request: { "now", "ownerRoot", "record": <contract/v2/record.schema.json>,
 *            "identity": { "verifiedSeatKey": "..." }          the host verified it itself
 *                     or { "claudeConfigDir": "/path" | null } the folder must name the seat }
 * Result:  { "published": true } or { "published": false, "reason": "identity_changed" |
 *            "newer_format" | "invalid_record" | "store_unavailable" }
 * The identity is looked at again right before the new record takes the old one's place.
 */
char *au_v2_observe(const char *request_json);

/*
 * Asks one source, once among all of this user's programs that want the same seat: the others
 * wait for it and use what it found. A provider's busy deadline holds for "manual" too.
 * Request: { "now", "ownerRoot",                        required
 *            "peerRoots": [...], "maxAgeSecs": 300, "manual": false,
 *            "waitSecs": 30,                            for another program that is asking
 *            "timeoutSecs": 30,                         for the source itself
 *            "seatKey": "...",                          optional: refuse if the source is another's
 *            "source": { "kind": "claude_code", "claude": "/path", "configDir": "/path" | null }
 *                   or { "kind": "codex_sessions", "folder": "/path" }
 *                   or { "kind": "antigravity_cli", "agy": "/path" } }
 * Result:  as au_v2_peek(), with "refresh" saying what was done, "published", and "degraded" when
 *          callers could not be coordinated or the evidence not shared. Without a "source" (then
 *          "seatKey" and "product" are required) nothing is asked: "refresh": "no_source". When
 *          the account could not be verified "seatKey" is null and nothing was written: show the
 *          reading locally, and do not compare or share it.
 */
char *au_v2_refresh(const char *request_json);

/*
 * The seat a Claude Code folder is signed in to: { "configDir": "/path" | null } ->
 * { "seatKey": "..." | null, "problem": null | "no_record" | "missing_account_id" |
 *   "missing_organization_id" | "invalid_id" }. Neither the ids nor the address are in it.
 */
char *au_claude_folder_identity(const char *request_json);

#ifdef __cplusplus
}
#endif

#endif /* AGENT_USAGE_H */
