//! The JSON calls the C ABI exposes, in safe Rust: a request object in, a result object out,
//! `now` always given by the caller (no call here reads a clock of its own).
//!
//! The FFI crate only moves strings across the boundary and catches panics; what each call
//! does lives here, where it is tested without a C compiler.
//!
//! All results are objects. A failure of the *call* (a request that is not what it takes) is
//! `{"error": "<words>", "kind": "badInput" | ...}`; a failure of the *read* is a result with
//! an `outcome` that says so.

use crate::cache::{Cache, Policy, Served};
use crate::cli::{self, AskConfig, Asked, End, Stop};
use crate::client::{ClaudeClient, ClientConfig, Profile};
use crate::clock::{Clock, ElapsedClock};
use crate::credentials::{Credentials, SignIn};
use crate::driver::{failure_of_state, state_of_failure};
use crate::file::{self, Entry};
use crate::locate;
use crate::secret::Secret;
use crate::transport::Transport;
use agent_usage_model::claude::reader::{Failure, Timing, OFFLINE};
use agent_usage_model::host;
use agent_usage_model::identity;
use agent_usage_model::{Source, Usage};
use serde_json::{json, Map, Value};
use std::cell::RefCell;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

/// A call that could not be made.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WireError {
    /// `badInput`, `noTransport`, `internal`.
    pub kind: &'static str,
    pub message: String,
}

impl WireError {
    pub fn bad_input(message: impl Into<String>) -> WireError {
        WireError {
            kind: "badInput",
            message: message.into(),
        }
    }

    /// `{"error": "<message>", "kind": "<kind>"}`.
    pub fn to_json(&self) -> Value {
        json!({ "error": self.message, "kind": self.kind })
    }
}

// -- reading a request -------------------------------------------------------------------------

pub(crate) fn object(req: &Value) -> Result<&Map<String, Value>, WireError> {
    req.as_object()
        .ok_or_else(|| WireError::bad_input("the request is not a JSON object"))
}

pub(crate) fn number(m: &Map<String, Value>, key: &str) -> Result<Option<f64>, WireError> {
    match m.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(v) => v
            .as_f64()
            .filter(|x| x.is_finite())
            .map(Some)
            .ok_or_else(|| WireError::bad_input(format!("\"{key}\" is not a number"))),
    }
}

pub(crate) fn required_number(m: &Map<String, Value>, key: &str) -> Result<f64, WireError> {
    number(m, key)?.ok_or_else(|| WireError::bad_input(format!("\"{key}\" is required")))
}

pub(crate) fn text<'a>(m: &'a Map<String, Value>, key: &str) -> Result<Option<&'a str>, WireError> {
    match m.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(s)) => Ok(Some(s.as_str())),
        Some(_) => Err(WireError::bad_input(format!("\"{key}\" is not text"))),
    }
}

pub(crate) fn required_text<'a>(
    m: &'a Map<String, Value>,
    key: &str,
) -> Result<&'a str, WireError> {
    text(m, key)?.ok_or_else(|| WireError::bad_input(format!("\"{key}\" is required")))
}

pub(crate) fn flag(m: &Map<String, Value>, key: &str, default: bool) -> Result<bool, WireError> {
    match m.get(key) {
        None | Some(Value::Null) => Ok(default),
        Some(Value::Bool(b)) => Ok(*b),
        Some(_) => Err(WireError::bad_input(format!(
            "\"{key}\" is not true or false"
        ))),
    }
}

pub(crate) fn seconds(
    m: &Map<String, Value>,
    key: &str,
    default: f64,
) -> Result<Duration, WireError> {
    let s = number(m, key)?.unwrap_or(default);
    if !(0.0..=3600.0).contains(&s) {
        return Err(WireError::bad_input(format!("\"{key}\" must be 0 to 3600")));
    }
    Ok(Duration::from_secs_f64(s))
}

// -- writing results ---------------------------------------------------------------------------

fn opt<T: Into<Value>>(v: Option<T>) -> Value {
    v.map_or(Value::Null, Into::into)
}

fn epoch(v: Option<f64>) -> Value {
    opt(v.filter(|x| x.is_finite()))
}

/// A reading as the model writes it (`host::usage_to_json`: `fiveHour`, `fiveHourResets`,
/// `weekly`, `weeklyResets`, `fetchedAt`, `source`, `scoped`, `credits` with exact decimals as
/// text, `noFiveHour`): the one form a reading has, in a result, an event and a snapshot.
pub fn usage_value(u: &Usage) -> Value {
    host::usage_to_json(u)
}

/// How a read failed: `kind` is one of `signInRejected` (401/403), `busy` (429), `http`
/// (`httpStatus`), `offline`, `network` (`message`), `unexpectedReply`, `signInGone`,
/// `noLimits`.
pub fn failure_value(f: &Failure) -> Value {
    match f {
        Failure::SignInRejected => json!({"kind": "signInRejected"}),
        Failure::RateLimited => json!({"kind": "busy"}),
        Failure::Http(code) => json!({"kind": "http", "httpStatus": code}),
        Failure::Network(w) if w == OFFLINE => json!({"kind": "offline"}),
        Failure::Network(w) => json!({"kind": "network", "message": w}),
        Failure::UnexpectedReply => json!({"kind": "unexpectedReply"}),
        Failure::SignInGone => json!({"kind": "signInGone"}),
        Failure::NoLimits => json!({"kind": "noLimits"}),
        #[allow(unreachable_patterns)]
        _ => json!({"kind": "network", "message": "unknown failure"}),
    }
}

fn profile_value(p: &Profile) -> Value {
    json!({
        "email": opt(p.email.clone()),
        "accountId": opt(p.account_id.clone()),
        "organizationId": opt(p.organization_id.clone()),
        "organizationName": opt(p.organization_name.clone()),
        "plan": p.plan.as_ref().map_or(Value::Null, |f| json!({
            "orgType": opt(f.org_type.clone()),
            "tier": opt(f.tier.clone()),
            "billing": opt(f.billing.clone()),
            "status": opt(f.status.clone()),
            "subscriptionCreatedAt": epoch(f.subscription_created_at),
            "hasMax": opt(f.has_max),
            "hasPro": opt(f.has_pro),
            "verdict": f.verdict().as_str(),
        })),
    })
}

// -- au_claude_read ------------------------------------------------------------------------------

/// The default transport (feature `http`), or the error that there is none.
pub fn default_transport() -> Result<Box<dyn Transport>, WireError> {
    #[cfg(feature = "http")]
    {
        Ok(Box::new(crate::http::UreqTransport::new()))
    }
    #[cfg(not(feature = "http"))]
    {
        Err(WireError {
            kind: "noTransport",
            message: "built without the `http` feature".into(),
        })
    }
}

/// The backoff after one more busy answer (cl_audit's `backoff`): doubled, from the floor to the
/// cap. `previous` is the caller's backoff so far (`0` for none).
pub fn next_backoff(previous: f64) -> f64 {
    let t = Timing::new(0.0, Source::Endpoint);
    (previous * 2.0).max(t.backoff_floor).min(t.backoff_cap)
}

/// One direct read of a profile's usage with the token the host's `creds` supplies:
///
/// ```json
/// { "now": 1800000000,            // required: seconds since 1970, when the call is made
///   "timeoutSecs": 20, "userAgent": "usage-dock/0.1", "source": "endpoint",
///   "profile": false,             // also look up the account and plan (default false)
///   "backoffSecs": 0,             // the caller's busy backoff so far (0: none)
///   "cache": { "dir": "/path", "key": "acct/org", "account": "acct", "organization": "org",
///              "signInKey": "74036f34",
///              "maxAge": 60, "attemptGap": 5, "lockWaitSecs": 30, "force": false } }
/// ```
///
/// `now` is when the call starts: the call's own time moves on from it by this process's
/// monotonic clock, so a call that waited for a lock or the network still stamps what it
/// writes with the time it really is.
///
/// **The cache** is looked at *before* the credential is read, so a fresh entry costs the host
/// no keychain access: `key` must name the seat the credential belongs to (the host knows it;
/// a profile that switches accounts must switch its key). `account` is **required** with a
/// cache, and `organization` must be given whenever the account has one (an absent one means
/// none): they must equal the entry's `numbersAccount` and `numbersOrganization` for it to be
/// served, and are written to the entry. An entry that says another account is read as no
/// entry. The cache folder is the cache's own (see [`crate::cache`]).
///
/// **A token is believed to belong to the seat only when that is shown**, before anything is
/// fetched or written with it: `cache.signInKey` equal to the token's key (the host vouches for
/// it), else the profile the token answers with must name `account` and `organization`.
/// Otherwise nothing is fetched and nothing is written: the outcome is `otherSeat` (the profile
/// says another account or organisation, and is returned so the host can see whose token it
/// is) or `seatUnconfirmed` (the profile could not be had).
///
/// Result: `{"outcome": "ok" | "noSignIn" | "denied" | "unreadable" | "busyElsewhere" |
/// "otherSeat" | "seatUnconfirmed" | <a failure kind>, "now", "signInKey", "usage", "failure",
/// "profile", "fromCache", "cacheProblem", "nextTry", "backoffSecs"}`; absent parts are
/// `null`.
///
/// - `nextTry` is the earliest time to ask again after a busy answer (`null` otherwise) and
///   `backoffSecs` the backoff to pass next time: doubled from 120 s to 600 s after a busy
///   answer, `0` after numbers, otherwise as given.
/// - `busyElsewhere`: another process held the cache lock for the whole wait; nothing was
///   fetched and the credential was not read.
/// - The profile is looked up only when asked for (`"profile": true`) and only when the usage
///   read got an answer from the server (not offline, not a rejected sign-in).
///
/// The token is used for the requests and dropped; it is in no result.
pub fn claude_read(
    req: &Value,
    creds: &dyn Credentials,
    transport: Option<Box<dyn Transport>>,
) -> Result<Value, WireError> {
    claude_read_with(req, creds, transport.map_or_else(default_transport, Ok))
}

/// [`claude_read`] with the transport's availability decided by the caller: `Err` is returned
/// as the call's error, **after** the request has been checked (a bad request is `badInput`
/// whatever the transport) and before any credential is read.
pub fn claude_read_with(
    req: &Value,
    creds: &dyn Credentials,
    transport: Result<Box<dyn Transport>, WireError>,
) -> Result<Value, WireError> {
    let m = object(req)?;
    let started = required_number(m, "now")?;
    let mut cfg = ClientConfig {
        timeout: seconds(m, "timeoutSecs", 20.0)?,
        ..ClientConfig::default()
    };
    if let Some(ua) = text(m, "userAgent")? {
        cfg.user_agent = ua.to_string();
    }
    if let Some(s) = text(m, "source")? {
        cfg.endpoint_source = Source::from_word(s);
    }
    let want_profile = flag(m, "profile", false)?;
    let backoff = number(m, "backoffSecs")?.unwrap_or(0.0).clamp(0.0, 3600.0);
    let cache_req = match m.get("cache") {
        None | Some(Value::Null) => None,
        Some(Value::Object(c)) => Some(c),
        Some(_) => return Err(WireError::bad_input("\"cache\" is not an object")),
    };
    let policy_of = |c: &Map<String, Value>| -> Result<Policy, WireError> {
        let d = Policy::default();
        let force = flag(c, "force", false)?;
        let base = if force { Policy::forced() } else { d };
        Ok(Policy {
            max_age: number(c, "maxAge")?.unwrap_or(base.max_age),
            attempt_gap: number(c, "attemptGap")?.unwrap_or(base.attempt_gap),
            lock_wait: seconds(c, "lockWaitSecs", base.lock_wait.as_secs_f64())?,
            ..base
        })
    };
    // everything asked of the request is checked before the credential is read
    let cache_args = match cache_req {
        Some(c) => Some(CacheArgs {
            dir: PathBuf::from(required_text(c, "dir")?),
            key: required_text(c, "key")?.to_string(),
            account: required_text(c, "account")?.to_string(),
            organization: text(c, "organization")?.map(str::to_string),
            sign_in_key: text(c, "signInKey")?.map(str::to_string),
            policy: policy_of(c)?,
        }),
        None => None,
    };
    let transport = transport?;
    let clock = Arc::new(ElapsedClock::starting_at(started));
    let client = ClaudeClient::new(transport, cfg).with_clock(clock.clone());

    // the shared cache first: a good entry means no credential is read at all
    let mut cache_problem: Option<String> = None;
    let cache = cache_args.as_ref().and_then(|a| match Cache::open(&a.dir) {
        Ok(c) => Some(c),
        Err(e) => {
            cache_problem = Some(format!("cache folder: {e}"));
            None
        }
    });
    let link = cache.as_ref().zip(cache_args.as_ref());
    if let Some((cache, a)) = link {
        if let Some(e) = cache.read(&a.key, clock.now()) {
            if a.accepts(&e) && a.policy.serves(&e, clock.now()) {
                if let Some(r) = served(&e) {
                    return Ok(result_value(
                        &clock,
                        None,
                        &r,
                        None,
                        true,
                        cache_problem,
                        backoff,
                        e.record.next_try,
                    ));
                }
            }
        }
    }

    // The credential is read only when a fetch is really going to be made: never for an entry
    // that is served, and, with a cache, only once the seat's lock is held (a process that
    // finds the lock taken for the whole wait is `busyElsewhere` without asking the keychain).
    let credential = || match creds.sign_in() {
        SignIn::Token(t) => Ok((t.key(), t.token)),
        SignIn::NotFound => Err("noSignIn"),
        SignIn::Denied => Err("denied"),
        SignIn::Unreadable => Err("unreadable"),
    };
    let no_sign_in = |word: &str| json!({"outcome": word, "now": clock.now()});

    let mut from_cache = false;
    let mut next_try = None;
    // the profile the seat check already looked up (no second request for it)
    let mut profile_known: Option<Profile> = None;
    // the token and the sign-in's key, kept for the profile look, then dropped
    let kept: Option<(String, Secret)>;
    let result: Result<Usage, Failure> = match link {
        None => {
            let (key, token) = match credential() {
                Ok(c) => c,
                Err(word) => return Ok(no_sign_in(word)),
            };
            let r = client.fetch_usage(&token);
            kept = Some((key, token));
            r
        }
        Some((cache, a)) => {
            let slot: RefCell<Option<Result<Usage, Failure>>> = RefCell::new(None);
            let token_slot: RefCell<Option<(String, Secret)>> = RefCell::new(None);
            let missing: RefCell<Option<&'static str>> = RefCell::new(None);
            // a token that is not the seat's: nothing is fetched with it or written for it
            let refused: RefCell<Option<(&'static str, String, Option<Profile>)>> =
                RefCell::new(None);
            let looked_up: RefCell<Option<Profile>> = RefCell::new(None);
            let refreshed = cache.refresh_if(
                &a.key,
                &a.policy,
                &*clock,
                |e| a.accepts(e) && served(e).is_some(),
                |previous| match credential() {
                    Ok((key, token)) => match a.seat_of(&client, &key, &token) {
                        TokenSeat::Confirmed(profile) => {
                            *looked_up.borrow_mut() = profile;
                            let r = client.fetch_usage(&token);
                            let made = entry_of(&r, previous, &a.key, clock.now(), backoff, a);
                            *slot.borrow_mut() = Some(r);
                            *token_slot.borrow_mut() = Some((key, token));
                            made
                        }
                        other => {
                            *refused.borrow_mut() = Some(match other {
                                TokenSeat::Other(p) => ("otherSeat", key, Some(p)),
                                _ => ("seatUnconfirmed", key, None),
                            });
                            (Entry::new(&a.key, "expired", None, clock.now()), false)
                        }
                    },
                    Err(word) => {
                        // no sign-in is one process's own: nothing is written
                        *missing.borrow_mut() = Some(word);
                        (Entry::new(&a.key, "expired", None, clock.now()), false)
                    }
                },
            );
            if let Some(word) = missing.into_inner() {
                return Ok(no_sign_in(word));
            }
            if let Some((outcome, key, profile)) = refused.into_inner() {
                return Ok(json!({
                    "outcome": outcome,
                    "now": clock.now(),
                    "signInKey": key,
                    "usage": Value::Null,
                    "failure": Value::Null,
                    "profile": profile.as_ref().map_or(Value::Null, profile_value),
                    "fromCache": false,
                    "cacheProblem": opt(refreshed.problem),
                    "nextTry": Value::Null,
                    "backoffSecs": backoff,
                }));
            }
            profile_known = looked_up.into_inner();
            kept = token_slot.into_inner();
            cache_problem = refreshed.problem.clone();
            if refreshed.served == Served::Busy {
                return Ok(json!({
                    "outcome": "busyElsewhere",
                    "now": clock.now(),
                    "signInKey": Value::Null,
                    "usage": Value::Null,
                    "failure": Value::Null,
                    "profile": Value::Null,
                    "fromCache": false,
                    "cacheProblem": opt(cache_problem),
                    "nextTry": Value::Null,
                    "backoffSecs": backoff,
                }));
            }
            from_cache = refreshed.served == Served::Cache;
            next_try = refreshed.entry.as_ref().and_then(|e| e.record.next_try);
            match slot.into_inner() {
                Some(r) => r,
                // served: only entries `served` can read are accepted, so this is the read
                None => refreshed
                    .entry
                    .as_ref()
                    .and_then(served)
                    .unwrap_or(Err(Failure::UnexpectedReply)),
            }
        }
    };
    // the profile: only when asked for, only with a token of ours, and not when the server was
    // never reached or said no
    let reached = !matches!(&result, Err(Failure::SignInRejected))
        && !matches!(&result, Err(Failure::Network(w)) if w == OFFLINE);
    let profile = kept
        .as_ref()
        .filter(|_| want_profile && reached)
        .and_then(|(_, token)| profile_known.or_else(|| client.look_up_profile(token)));
    let key = kept.as_ref().map(|(k, _)| k.clone());
    drop(kept);

    Ok(result_value(
        &clock,
        key.as_deref(),
        &result,
        profile.as_ref(),
        from_cache,
        cache_problem,
        backoff,
        next_try,
    ))
}

struct CacheArgs {
    dir: PathBuf,
    key: String,
    account: String,
    organization: Option<String>,
    /// The sign-in key (`signInKey`) the host says belongs to the seat: a token with this key
    /// needs no profile look to be believed.
    sign_in_key: Option<String>,
    policy: Policy,
}

impl CacheArgs {
    /// The entry is for the account and organisation the request names.
    fn accepts(&self, e: &Entry) -> bool {
        identity::same_account_id(Some(&self.account), e.record.numbers_account.as_deref())
            && identity::same_organization(
                self.organization.as_deref(),
                e.record.numbers_organization.as_deref(),
            )
    }

    /// Whose the token is, before anything is read with it or written for it: the host's own
    /// word (`signInKey` equal to the token's key), else the profile the token answers with.
    fn seat_of(&self, client: &ClaudeClient, key: &str, token: &Secret) -> TokenSeat {
        if self.sign_in_key.as_deref() == Some(key) {
            return TokenSeat::Confirmed(None);
        }
        match client.look_up_profile(token) {
            None => TokenSeat::Unconfirmed,
            Some(p) => {
                let same = identity::same_account_id(Some(&self.account), p.account_id.as_deref())
                    && identity::same_organization(
                        self.organization.as_deref(),
                        p.organization_id.as_deref(),
                    );
                if same {
                    TokenSeat::Confirmed(Some(p))
                } else {
                    TokenSeat::Other(p)
                }
            }
        }
    }
}

/// Whose a token is, as far as the request can tell.
enum TokenSeat {
    /// The seat the cache names (with the profile that said so, when one was looked up).
    Confirmed(Option<Profile>),
    /// Another account or organisation.
    Other(Profile),
    /// The profile could not be had (offline, rejected, no reply): not known.
    Unconfirmed,
}

#[allow(clippy::too_many_arguments)]
fn result_value(
    clock: &ElapsedClock,
    sign_in_key: Option<&str>,
    result: &Result<Usage, Failure>,
    profile: Option<&Profile>,
    from_cache: bool,
    cache_problem: Option<String>,
    backoff: f64,
    shared_next_try: Option<f64>,
) -> Value {
    let now = clock.now();
    let (outcome, usage, failure) = match result {
        Ok(u) => ("ok".to_string(), usage_value(u), Value::Null),
        Err(f) => {
            let v = failure_value(f);
            (
                v["kind"].as_str().unwrap_or("network").to_string(),
                Value::Null,
                v,
            )
        }
    };
    let busy = matches!(result, Err(Failure::RateLimited));
    // after a busy answer the caller's backoff doubles, unless the answer was a shared one
    // (another process already counted it)
    let (next_backoff, next_try) = match (busy, from_cache) {
        (true, false) => {
            let b = next_backoff(backoff);
            (b, Some(shared_next_try.unwrap_or(now + b)))
        }
        (true, true) => (backoff, shared_next_try),
        (false, _) if result.is_ok() => (0.0, None),
        (false, _) => (backoff, None),
    };
    json!({
        "outcome": outcome,
        "now": now,
        "signInKey": opt(sign_in_key),
        "usage": usage,
        "failure": failure,
        "profile": profile.map_or(Value::Null, profile_value),
        "fromCache": from_cache,
        "cacheProblem": opt(cache_problem),
        "nextTry": epoch(next_try),
        "backoffSecs": next_backoff,
    })
}

/// The entry a read ends in for the others, and whether it is the seat's to share (a rejected
/// sign-in is one process's own). A busy or failed read keeps what the entry before it had:
/// its numbers and when they were read, so the others still have something to show.
fn entry_of(
    r: &Result<Usage, Failure>,
    previous: Option<&Entry>,
    key: &str,
    now: f64,
    backoff: f64,
    seat: &CacheArgs,
) -> (Entry, bool) {
    let stamp = |mut e: Entry| {
        e.record.numbers_account = Some(seat.account.clone());
        e.record.numbers_organization = seat.organization.clone();
        e
    };
    match r {
        Ok(u) => (stamp(Entry::new(key, "ok", Some(u), now)), true),
        Err(f) => match state_of_failure(f) {
            Some(state) => {
                let carried = previous.filter(|p| seat.accepts(p)).and_then(Entry::usage);
                let mut e = stamp(Entry::new(key, state, carried.as_ref(), now));
                if *f == Failure::RateLimited {
                    e.record.next_try = Some(now + next_backoff(backoff));
                }
                (e, true)
            }
            None => (Entry::new(key, "expired", None, now), false),
        },
    }
}

/// What a shared entry says as a read.
fn served(e: &Entry) -> Option<Result<Usage, Failure>> {
    if e.is_ok() {
        return e.usage().map(Ok);
    }
    failure_of_state(&e.record.state).map(Err)
}

// -- au_claude_ask ---------------------------------------------------------------------------------

fn end_word(e: End) -> &'static str {
    match e {
        End::Answered => "answered",
        End::TimedOut => "timedOut",
        End::Exited => "exited",
        End::CouldNotStart => "couldNotStart",
    }
}

fn stop_word(s: Stop) -> &'static str {
    match s {
        Stop::ByItself => "byItself",
        Stop::InputClosed => "inputClosed",
        Stop::Terminated => "terminated",
        Stop::Killed => "killed",
    }
}

fn asked_value(a: &Asked) -> Value {
    json!({
        "outcome": end_word(a.end),
        "usage": a.usage.as_ref().map_or(Value::Null, usage_value),
        "noLimits": a.no_limits,
        "lockedWindows": a.locked_windows.iter().map(|l| json!({
            "id": l.id, "scope": l.scope, "reason": opt(l.reason.clone()),
        })).collect::<Vec<_>>(),
        "rateLimitsAvailable": opt(a.rate_limits_available),
        "account": a.account.as_ref().map_or(Value::Null, |c| json!({
            "email": opt(c.email.clone()),
            "organization": opt(c.organization.clone()),
        })),
        "stop": opt(a.stop.map(stop_word)),
        "exitStatus": opt(a.exit_status),
        "signaled": a.signaled,
    })
}

/// The `claude` fallback, one short ask:
///
/// ```json
/// { "now": 1800000000,                  // required
///   "claude": "/Users/ann/.local/bin/claude",   // required: an absolute path, the host's
///   "configDir": "/Users/ann/.claude-work",     // null: Claude Code's default folder
///   "timeoutSecs": 30, "graceSecs": 1.5, "source": "Claude Code",
///   "environment": { "HOME": "...", ... } }     // optional: the base the allow-list takes from
/// ```
///
/// Result: `{"outcome": "answered" | "timedOut" | "exited" | "couldNotStart", "usage",
/// "noLimits", "lockedWindows": [{"id","scope","reason"}], "rateLimitsAvailable", "account":
/// {"email","organization"}, "stop", "exitStatus", "signaled"}`.
/// Blocks up to the timeout plus the steps of stopping `claude`.
pub fn claude_ask(req: &Value) -> Result<Value, WireError> {
    let m = object(req)?;
    let now = required_number(m, "now")?;
    let mut cfg = AskConfig::new(required_text(m, "claude")?);
    cfg.config_dir = text(m, "configDir")?.map(PathBuf::from);
    cfg.timeout = seconds(m, "timeoutSecs", 30.0)?;
    cfg.grace = seconds(m, "graceSecs", 1.5)?;
    if let Some(s) = text(m, "source")? {
        cfg.source = Source::from_word(s);
    }
    match m.get("environment") {
        None | Some(Value::Null) => {}
        Some(Value::Object(env)) => {
            let mut base = std::collections::BTreeMap::new();
            for (k, v) in env {
                let v = v
                    .as_str()
                    .ok_or_else(|| WireError::bad_input("\"environment\" values are text"))?;
                base.insert(k.clone(), v.to_string());
            }
            cfg.base_environment = Some(base);
        }
        Some(_) => return Err(WireError::bad_input("\"environment\" is not an object")),
    }
    // `now` is when the call starts; the numbers are stamped when they are read
    let clock: &dyn Clock = &ElapsedClock::starting_at(now);
    Ok(asked_value(&cli::ask(&cfg, clock)))
}

// -- au_cache_read and au_find_claude --------------------------------------------------------------

/// A shared entry, read without a lock: `{"dir", "key", "now"}` in, `{"entry": <the file's
/// JSON> | null, "cacheProblem": <words> | null}` out.
///
/// A folder that is not there has no entries and is not made by a read. A folder that is
/// there is looked at the way a read-and-write call looks at it (a plain folder of this user's
/// that others cannot write to), and one that fails that is not read: `entry` is `null` and
/// `cacheProblem` says why. Opening it also removes the temporary files a dead writer left
/// behind (the only thing a read changes).
pub fn cache_read(req: &Value) -> Result<Value, WireError> {
    let m = object(req)?;
    let now = required_number(m, "now")?;
    let dir = PathBuf::from(required_text(m, "dir")?);
    let key = required_text(m, "key")?;
    // (`symlink_metadata`, so that a link is not "not there" by looking through it)
    if std::fs::symlink_metadata(&dir).is_err() {
        return Ok(json!({ "entry": null, "cacheProblem": null }));
    }
    let cache = match Cache::open(&dir) {
        Ok(c) => c,
        Err(e) => {
            return Ok(json!({ "entry": null, "cacheProblem": format!("cache folder: {e}") }))
        }
    };
    Ok(json!({
        "entry": cache.read(key, now).map_or(Value::Null, |e| file::encode(&e)),
        "cacheProblem": null,
    }))
}

/// The first `claude` of cl_audit's file-only places: `{"home"}` in, `{"path": text | null}`
/// out. (The login shell, npm and the Claude app's own copy are not looked at.)
pub fn find_claude(req: &Value) -> Result<Value, WireError> {
    let m = object(req)?;
    let home = PathBuf::from(required_text(m, "home")?);
    Ok(json!({ "path": locate::find(&home).map(|p| p.to_string_lossy().into_owned()) }))
}
