/*
 * agent_usage.h: the C ABI of agent-usage (libagent_usage.a), the part every library has: the
 * library itself and the v2 exchange. Nothing here takes a token, makes a request or calls back
 * into the host. (What a host that reads with its own credential needs is in a header of its own,
 * which ships with the consumer library alone.)
 *
 * Hand-written; kept in step with crates/agent-usage-ffi/src/lib.rs (scripts/smoke.sh
 * checks that the functions a library's headers declare are the ones it has).
 *
 * THE RULES OF THE BOUNDARY
 *
 *  - Every function returning `char *` returns a newly allocated, NUL-terminated UTF-8
 *    JSON object and NEVER NULL. Release it with au_free(). A call that cannot be made
 *    (a NULL or non-UTF-8 argument, a request that is not what the call takes, a panic
 *    caught inside) returns {"error": "<words>", "kind": "<kind>"} instead of a result,
 *    kind being one of "badInput", "unsupported", "internal".
 *    "unsupported": this library was built without that provider.
 *  - au_version() returns a static string: never NULL, never freed.
 *  - Time is an argument ("now", seconds since 1970): nothing here reads a clock.
 *  - The library never reads a credential.
 *  - Panics never cross the boundary.
 *  - Calls may block (network, `claude`, a file lock): call them off the UI thread. They
 *    may be called from any thread.
 */
#ifndef AGENT_USAGE_H
#define AGENT_USAGE_H

#ifdef __cplusplus
extern "C" {
#endif

/* The library's version, "major.minor.patch". Static; never NULL; never freed. */
const char *au_version(void);

/* Releases a string returned by this library. NULL is fine. */
void au_free(char *s);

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
 * The key of a product's profile on this machine, for a product whose account has no stable id:
 * what au_v2_seat_key() answers for "kind": "local", as a call of its own. The same machine and
 * names give the same key in every program, so no host hashes one itself.
 * Request: { "vendor": "openai", "product": "codex", "profile": "default",   required
 *            "machineId": "..." }                       optional: without it, this machine's own
 * Result:  { "seatKey": "openai/local-db307b400c4cdc9c" }
 * The three names are [a-z0-9][a-z0-9-]{0,31}. The profile "default" is the product's usual folder
 * in the user's own home, and gives the key that au_discover() and au_v2_refresh() have for it;
 * for any other folder take theirs. The machine's id is hashed and is in no answer. A key made
 * here means nothing on another machine: never compare or export it.
 */
char *au_v2_local_seat_key(const char *request_json);

/*
 * What is known now. Files only: no lock, no vendor call, no folder made.
 * Request: { "now": 1800000000, "seatKey", "product",   required
 *            "maxAgeSecs": 300, "ownerRoot": "/path", "peerRoots": ["/path", ...] }
 * Result:  contract/v2/result.schema.json. "snapshot" is null when nothing can be shown.
 *          What the numbers mean is worked out in it, so that no host does it again:
 *            windows[]."level"  "none" | "green" | "amber" | "red" | "crimson"
 *            windows[]."pace"   { "elapsed": 0..100, "verdict": "ahead" | "on_pace" | "spare" },
 *                               the verdict only where there is one; absent for a stale value and
 *                               where the period has no known end or fixed length
 *            "blocker"          null, or the main limit that stops the seat now: { "window":
 *                               "five_hour" | "weekly", "reason": "full" | "refused", "refusal",
 *                               "resetsAt", "also", "freshness" }, unknown members absent
 *          "verifiedIdentity" is how the writers of what is shown knew whose it is: "bracketed" (the
 *          account's ids were the same before and after the measurement) or "claimed". Absent when
 *          one of them did not say.
 */
char *au_v2_peek(const char *request_json);

/*
 * The verified seats that other programs have readings of. Files only, as au_v2_peek(): no
 * program is started, no sign-in is looked at.
 * Request: { "now", "peerRoots": ["/path", ...],        required
 *            "ownerRoot": "/path",                      optional: left out if among the peers
 *            "maxAgeSecs": 300 }
 * Result:  { "asOf": "2026-12-23T09:03:00Z",
 *            "seats": [ { "vendor": "anthropic", "product": "claude",
 *                         "seatKey": "anthropic/s-9de432187002a1d3",
 *                         "ageSeconds": 180 | null, "freshness": "fresh" | "stale" | null } ] }
 * One entry per seat and product, by product and then key. "ageSeconds" is that of the peers'
 * newest reading; null (and so "freshness") when they only know that asking gave none. A key made
 * on one machine ("local-") or chosen by a person ("named-") proves no seat and is not listed.
 * What is known of a seat is au_v2_peek()'s to say.
 */
char *au_v2_list_peer_seats(const char *request_json);

/*
 * The file that au_v2_refresh() holds an exclusive flock() on while it asks about a seat: for a
 * program that must keep a refresh out with a lock of its own.
 * Request: { "seatKey", "product",                      required
 *            "quotaDomain": "..." }                     only if the refresh is given one
 * Result:  { "path": "/var/folders/.../T/n-uf-au/v2/locks/anthropic.s-....claude.lock",
 *            "directory": "/var/folders/.../T/n-uf-au/v2/locks" }
 * Every process of this user gets the same path: it comes from confstr(_CS_DARWIN_USER_TEMP_DIR)
 * on macOS and $XDG_RUNTIME_DIR (else a private folder in /tmp) on Linux, never from $TMPDIR or
 * $HOME. Never build it yourself. The folder is made when absent, owner-only; the file is not:
 * open it with O_CREAT | O_NOFOLLOW | O_CLOEXEC and mode 0600, and never delete it. Hold the lock
 * for no longer than needed, and not while calling au_v2_refresh() for the same seat, which would
 * wait for it.
 */
char *au_v2_lock_path(const char *request_json);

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
 *            "quotaDomain": "...",                      optional: an allowance several products share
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
