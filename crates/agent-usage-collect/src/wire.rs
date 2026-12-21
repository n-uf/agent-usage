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
use crate::clock::{Clock, FixedClock};
use crate::credentials::{Credentials, SignIn};
use crate::driver::{failure_of_state, state_of_failure};
use crate::file::{self, Entry};
use crate::locate;
use crate::transport::Transport;
use agent_usage_model::model::{Credits, ScopedLimit, Usage};
use agent_usage_model::reader::{Failure, Timing, OFFLINE};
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

fn object(req: &Value) -> Result<&Map<String, Value>, WireError> {
    req.as_object()
        .ok_or_else(|| WireError::bad_input("the request is not a JSON object"))
}

fn number(m: &Map<String, Value>, key: &str) -> Result<Option<f64>, WireError> {
    match m.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(v) => v
            .as_f64()
            .filter(|x| x.is_finite())
            .map(Some)
            .ok_or_else(|| WireError::bad_input(format!("\"{key}\" is not a number"))),
    }
}

fn required_number(m: &Map<String, Value>, key: &str) -> Result<f64, WireError> {
    number(m, key)?.ok_or_else(|| WireError::bad_input(format!("\"{key}\" is required")))
}

fn text<'a>(m: &'a Map<String, Value>, key: &str) -> Result<Option<&'a str>, WireError> {
    match m.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(s)) => Ok(Some(s.as_str())),
        Some(_) => Err(WireError::bad_input(format!("\"{key}\" is not text"))),
    }
}

fn required_text<'a>(m: &'a Map<String, Value>, key: &str) -> Result<&'a str, WireError> {
    text(m, key)?.ok_or_else(|| WireError::bad_input(format!("\"{key}\" is required")))
}

fn flag(m: &Map<String, Value>, key: &str, default: bool) -> Result<bool, WireError> {
    match m.get(key) {
        None | Some(Value::Null) => Ok(default),
        Some(Value::Bool(b)) => Ok(*b),
        Some(_) => Err(WireError::bad_input(format!(
            "\"{key}\" is not true or false"
        ))),
    }
}

fn seconds(m: &Map<String, Value>, key: &str, default: f64) -> Result<Duration, WireError> {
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

fn scoped_value(l: &ScopedLimit) -> Value {
    json!({ "name": l.name, "percent": epoch(l.percent), "resetsAt": epoch(l.resets_at) })
}

fn credits_value(c: &Credits) -> Value {
    json!({
        "enabled": c.enabled,
        "used": opt(c.used.map(|d| d.to_f64())),
        "cap": opt(c.cap.map(|d| d.to_f64())),
        "usedDecimal": opt(c.used.map(|d| d.to_string())),
        "capDecimal": opt(c.cap.map(|d| d.to_string())),
        "currency": opt(c.currency.clone()),
        "out": c.out,
        "spentAt": epoch(c.spent_at),
    })
}

/// A reading in the contract's `usage.parse` shape, plus when it was read and where it came
/// from.
pub fn usage_value(u: &Usage) -> Value {
    json!({
        "fiveHour": epoch(u.five_hour),
        "fiveHourResetsAt": epoch(u.five_hour_resets),
        "weekly": epoch(u.weekly),
        "weeklyResetsAt": epoch(u.weekly_resets),
        "noFiveHour": u.no_five_hour,
        "scoped": u.scoped.iter().map(scoped_value).collect::<Vec<_>>(),
        "credits": u.credits.as_ref().map_or(Value::Null, credits_value),
        "fetchedAt": u.fetched_at,
        "source": u.source,
    })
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

/// One direct read of a profile's usage with the token the host's `creds` supplies:
///
/// ```json
/// { "now": 1800000000,            // required: seconds since 1970
///   "timeoutSecs": 20, "userAgent": "usage-dock/0.1", "source": "Anthropic",
///   "profile": true,              // also look up the account and plan (default true)
///   "cache": { "dir": "/path", "key": "acct/org", "maxAge": 60, "attemptGap": 5,
///              "lockWaitSecs": 30, "force": false } }
/// ```
///
/// Result: `{"outcome": "ok" | "noSignIn" | "denied" | "unreadable" | <a failure kind>,
/// "now", "signInKey", "usage", "failure", "profile", "fromCache", "cacheProblem"}`; absent
/// parts are `null`. The token is used for the requests and dropped; it is in no result.
pub fn claude_read(
    req: &Value,
    creds: &dyn Credentials,
    transport: Option<Box<dyn Transport>>,
) -> Result<Value, WireError> {
    let m = object(req)?;
    let now = required_number(m, "now")?;
    let mut cfg = ClientConfig {
        timeout: seconds(m, "timeoutSecs", 20.0)?,
        ..ClientConfig::default()
    };
    if let Some(ua) = text(m, "userAgent")? {
        cfg.user_agent = ua.to_string();
    }
    if let Some(s) = text(m, "source")? {
        cfg.endpoint_source = s.to_string();
    }
    let want_profile = flag(m, "profile", true)?;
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
        Some(c) => Some((
            PathBuf::from(required_text(c, "dir")?),
            required_text(c, "key")?.to_string(),
            policy_of(c)?,
        )),
        None => None,
    };
    let transport = match transport {
        Some(t) => t,
        None => default_transport()?,
    };
    let clock = Arc::new(FixedClock(now));
    let client = ClaudeClient::new(transport, cfg).with_clock(clock.clone());

    let sign_in = creds.sign_in();
    let t = match sign_in {
        SignIn::Token(t) => t,
        SignIn::NotFound => return Ok(json!({"outcome": "noSignIn", "now": now})),
        SignIn::Denied => return Ok(json!({"outcome": "denied", "now": now})),
        SignIn::Unreadable => return Ok(json!({"outcome": "unreadable", "now": now})),
    };
    let key = t.key();
    let token = t.token;

    let mut cache_problem: Option<String> = None;
    let mut from_cache = false;
    let result: Result<Usage, Failure> = match cache_args {
        None => client.fetch_usage(&token),
        Some((dir, cache_key, policy)) => match Cache::open(&dir) {
            Err(e) => {
                cache_problem = Some(format!("cache folder: {e}"));
                client.fetch_usage(&token)
            }
            Ok(cache) => {
                let slot: RefCell<Option<Result<Usage, Failure>>> = RefCell::new(None);
                let refreshed = cache.refresh_with(&cache_key, &policy, &*clock, || {
                    let r = client.fetch_usage(&token);
                    let made = entry_of(&r, &cache_key, now);
                    *slot.borrow_mut() = Some(r);
                    made
                });
                cache_problem = refreshed.problem.clone();
                from_cache = refreshed.served == Served::Cache;
                match slot.into_inner() {
                    Some(r) => r,
                    None => served(&refreshed.entry).unwrap_or_else(|| client.fetch_usage(&token)),
                }
            }
        },
    };
    let profile = want_profile
        .then(|| client.look_up_profile(&token))
        .flatten();
    drop(token);

    let (outcome, usage, failure) = match &result {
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
    Ok(json!({
        "outcome": outcome,
        "now": now,
        "signInKey": key,
        "usage": usage,
        "failure": failure,
        "profile": profile.as_ref().map_or(Value::Null, profile_value),
        "fromCache": from_cache,
        "cacheProblem": opt(cache_problem),
    }))
}

/// The entry a read ends in for the others, and whether it is the seat's to share (a rejected
/// sign-in is one process's own).
fn entry_of(r: &Result<Usage, Failure>, key: &str, now: f64) -> (Entry, bool) {
    match r {
        Ok(u) => (Entry::new(key, "ok", Some(u), now), true),
        Err(f) => match state_of_failure(f) {
            Some(state) => {
                let mut e = Entry::new(key, state, None, now);
                if *f == Failure::RateLimited {
                    e.record.next_try = Some(now + Timing::new(0.0, "").backoff_floor);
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
/// "noLimits", "account": {"email","organization"}, "stop", "exitStatus", "signaled"}`.
/// Blocks up to the timeout plus the steps of stopping `claude`.
pub fn claude_ask(req: &Value) -> Result<Value, WireError> {
    let m = object(req)?;
    let now = required_number(m, "now")?;
    let mut cfg = AskConfig::new(required_text(m, "claude")?);
    cfg.config_dir = text(m, "configDir")?.map(PathBuf::from);
    cfg.timeout = seconds(m, "timeoutSecs", 30.0)?;
    cfg.grace = seconds(m, "graceSecs", 1.5)?;
    if let Some(s) = text(m, "source")? {
        cfg.source = s.to_string();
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
    let clock: &dyn Clock = &FixedClock(now);
    Ok(asked_value(&cli::ask(&cfg, clock)))
}

// -- au_cache_read and au_find_claude --------------------------------------------------------------

/// A shared entry, read without a lock: `{"dir", "key", "now"}` in, `{"entry": <the file's
/// JSON> | null}` out.
pub fn cache_read(req: &Value) -> Result<Value, WireError> {
    let m = object(req)?;
    let now = required_number(m, "now")?;
    let dir = PathBuf::from(required_text(m, "dir")?);
    let key = required_text(m, "key")?;
    // a folder that is not there has no entries; it is not made by a read
    if !dir.is_dir() {
        return Ok(json!({ "entry": null }));
    }
    let cache =
        Cache::open(&dir).map_err(|e| WireError::bad_input(format!("cache folder: {e}")))?;
    Ok(json!({ "entry": cache.read(key, now).map_or(Value::Null, |e| file::encode(&e)) }))
}

/// The first `claude` of cl_audit's file-only places: `{"home"}` in, `{"path": text | null}`
/// out. (The login shell, npm and the Claude app's own copy are not looked at.)
pub fn find_claude(req: &Value) -> Result<Value, WireError> {
    let m = object(req)?;
    let home = PathBuf::from(required_text(m, "home")?);
    Ok(json!({ "path": locate::find(&home).map(|p| p.to_string_lossy().into_owned()) }))
}
