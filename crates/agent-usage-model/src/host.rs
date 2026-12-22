//! The host surface: what a program that really reads limits calls, beside the contract's.
//!
//! One JSON dispatcher, [`eval`], so that the C ABI and the WASM build each need one entry,
//! and the typed calls under it. It differs from [`contract::eval`](crate::contract::eval) in
//! what production needs:
//!
//! - **the caller's clock and source, always.** A call that reads numbers or judges a time
//!   takes `now` (seconds since 1970) and, where numbers are read from a reply, `source`
//!   (`"endpoint"`, `"Claude Code"`, `"status line"` or the host's own word); without them the
//!   call is refused ([`Error::BadInput`]). The contract's default clock is never used.
//! - **what was read, with when and where from.** A reading carries `fetchedAt`, `source` and
//!   its two windows with their state.
//! - **the reader, as a handle.** `reader.new` makes one; `reader.handle` takes the reader's
//!   [snapshot](crate::claude::reader::ReaderMachine::snapshot) and one event, and returns the
//!   next snapshot and the actions to perform. A server keeps the snapshot text between calls.
//!
//! The operations are listed in [`OPS`] and described in `docs/model.md`.
//!
//! The typed side is [`ReaderHandle`] and the JSON forms of the reader's [`Event`]s,
//! [`Action`]s and of a [`Usage`] (their serde forms, camelCase, a time in seconds, an amount
//! as exact text).

use crate::claude::reader::{Action, Event, FetchState, ReaderMachine, SignInRead, Timing};
use crate::error::Error;
use crate::json::{self, num, Obj};
use crate::model::{Source, Usage};
use crate::ops::{self, Mode};
use crate::time::Epoch;
use serde_json::{json, Value};

/// Every operation `eval` answers.
pub const OPS: &[&str] = &[
    "usage.parse",
    "usage.claude_code",
    "profile.parse",
    "plan.size",
    "seat.key",
    "seat.compare",
    "seat.group",
    "reader.belongs",
    "reader.new",
    "reader.handle",
    "reader.resume",
    "reader.view",
    "reader.inspect",
    "reader.needs_sign_in_read",
    "reader.renews_in",
    "reader.may_renew_by_itself",
    "limit.current",
    "limit.full",
    "limit.blocker",
    "limit.has_five_hour",
    "age.thresholds",
    "record.decode",
    "record.shown",
    "credits.old",
    "pace.compute",
    "pace.holds",
    "claude_status.parse",
    "claude_status.backoff",
    "claude_status.service_side",
];

/// Run one host operation: `op` is its name (see [`OPS`]), `input` its input object.
pub fn eval(op: &str, input: &Value) -> Result<Value, Error> {
    let empty = Obj::new();
    let i = input.as_object().unwrap_or(&empty);
    match op {
        "reader.new" => reader_new(i),
        "reader.handle" => reader_handle(i),
        "reader.resume" => reader_resume(i),
        "reader.view" => reader_view(i),
        "reader.inspect" => reader_inspect(i),
        "reader.needs_sign_in_read" => reader_needs_sign_in_read(i),
        "reader.renews_in" => reader_renews_in(i),
        "reader.may_renew_by_itself" => reader_may_renew(i),
        other => ops::dispatch(other, input, Mode::Host)
            .unwrap_or_else(|| Err(Error::UnknownOp(other.into()))),
    }
}

fn bad(what: impl std::fmt::Display) -> Error {
    Error::BadInput(what.to_string())
}

// -- the reader as a handle ------------------------------------------------------------------

/// One profile's reader, with the JSON forms of what goes in and out of it.
#[derive(Clone, Debug)]
pub struct ReaderHandle {
    machine: ReaderMachine,
}

impl ReaderHandle {
    /// A handle over a reader.
    pub fn new(machine: ReaderMachine) -> ReaderHandle {
        ReaderHandle { machine }
    }

    /// The reader, to look at its state.
    pub fn machine(&self) -> &ReaderMachine {
        &self.machine
    }

    /// The reader's state as JSON, to keep between calls.
    pub fn snapshot(&self) -> Value {
        self.machine.snapshot()
    }

    /// A handle from a [`ReaderHandle::snapshot`].
    pub fn restore(snapshot: &Value) -> Result<ReaderHandle, Error> {
        ReaderMachine::restore(snapshot)
            .map(ReaderHandle::new)
            .map_err(|why| bad(format!("not a reader snapshot: {why}")))
    }

    /// A handle from a [`ReaderHandle::snapshot`] **after a restart**: what was under way (a
    /// read in flight, a renewal) is forgotten and the next tick reads again, the sign-in first.
    /// The way to restart a reader whose program went away mid-read; see
    /// [`ReaderMachine::resume`]. ([`ReaderHandle::restore`] keeps everything as it was.)
    pub fn resume(snapshot: &Value) -> Result<ReaderHandle, Error> {
        let mut h = ReaderHandle::restore(snapshot)?;
        h.machine.resume();
        Ok(h)
    }

    /// Handle an event given as JSON; the actions come back as a JSON array, in the order the
    /// host performs them.
    pub fn handle_json(&mut self, event: &Value) -> Result<Value, Error> {
        let event = event_from_json(event)?;
        Ok(actions_to_json(&self.machine.handle(event)))
    }

    /// What a host shows of the reader at `now`, as JSON (the shape is in `docs/model.md`).
    pub fn view(&self, now: Epoch) -> Value {
        view_of(&self.machine, now)
    }

    /// The reader's inner fields as JSON (the shape is on [`inspect_of`]). **For tests and
    /// diagnostics only**, not covered by the library's compatibility promises; a host's own
    /// logic reads [`ReaderHandle::view`].
    pub fn inspect(&self) -> Value {
        inspect_of(&self.machine)
    }
}

/// The reader's view: its state and numbers, whose they are, and what the host asks of it
/// (all of it through the getters; a time that is not known, such as "never", is `null`).
///
/// ```json
/// { "state": "failed(\"HTTP 500\")", "stateKind": "failed", "failureReason": "HTTP 500",
///   "usage": <reading>, "held": {"usage": <reading>, "key": "..."}, "unconfirmed": false,
///   "creditsAt": 1800000000, "numbersOwner": "ann@example.com", "numbersAccount": "acct-1",
///   "numbersOrganization": "org-1", "numbersKey": "74036f34", "generation": 3,
///   "stopped": false, "renewing": false, "nextFetch": 1800000300, "noPlanSince": null,
///   "plan": "Max 5x", "renewNote": null, "failing": true, "inFlight": false,
///   "onOtherAccount": false, "watchesSignIn": false, "resetReadAt": 1800007202,
///   "loginEmail": "ann@example.com",
///   "kept": {"kind": "token", "key": "74036f34", "expiresAt": 1800028800, "plan": "max"},
///   "loginRejected": false, "lastLoginRead": 1800000000, "rewriteDue": false,
///   "timing": {"poll": 300, "signInRetry": 60, ..., "endpointSource": "endpoint"} }
/// ```
///
/// `timing` is the reader's intervals in effect, in seconds: the library's defaults unless
/// `reader.new` was given others, so a host can read the defaults from a reader.
///
/// The last five say what the reader knows of the sign-in it keeps, never the token: the address
/// the account lookup gave for it (`loginEmail`), the sign-in as last read (`kept`: `kind` is
/// `token`, `notFound`, `denied` or `unreadable`, and `key`, `expiresAt` and `plan` are `null`
/// unless it is a token), whether the endpoint refused it (`loginRejected`), when it was last
/// read (`lastLoginRead`, `null` for never) and whether the next save writes the record even
/// when nothing changed (`rewriteDue`). A sign-in's `key` is the host's own short identifier of
/// the token (by default the first 8 hex characters of the token's SHA-256), never the token.
pub fn view_of(m: &ReaderMachine, now: Epoch) -> Value {
    let state = m.state();
    let reason = match state {
        FetchState::Failed(why) => Some(why.clone()),
        _ => None,
    };
    let reading = |u: Option<&Usage>| u.map_or(Value::Null, usage_to_json);
    json!({
        "state": state.word(),
        "stateKind": state.kind(),
        "failureReason": json::opt(reason),
        "usage": reading(m.usage()),
        "held": m.held().map_or(Value::Null, |h| json!({ "usage": usage_to_json(&h.usage), "key": h.key })),
        "unconfirmed": m.unconfirmed(),
        "creditsAt": json::epoch(m.credits_at()),
        "numbersOwner": json::opt(m.numbers_owner()),
        "numbersAccount": json::opt(m.numbers_account()),
        "numbersOrganization": json::opt(m.numbers_organization()),
        "numbersKey": json::opt(m.numbers_key()),
        "generation": m.generation(),
        "stopped": m.stopped(),
        "renewing": m.renewing(),
        "nextFetch": json::epoch(Some(m.next_fetch())),
        "noPlanSince": json::epoch(m.no_plan_since()),
        "plan": json::opt(m.plan()),
        "renewNote": json::opt(m.renew_note()),
        "failing": m.failing(),
        "inFlight": m.in_flight(),
        "onOtherAccount": m.on_other_account(),
        "watchesSignIn": m.watches_sign_in(),
        "resetReadAt": json::epoch(m.reset_read_at(now)),
        "loginEmail": json::opt(m.login_email()),
        "kept": sign_in_json(m.kept()),
        "loginRejected": m.login_rejected(),
        "lastLoginRead": json::epoch(Some(m.last_login_read())),
        "rewriteDue": m.rewrite_due(),
        "timing": timing_json(m.timing()),
    })
}

/// The reader's intervals as `reader.new`'s `timing` takes them (seconds; `newSignInRetries` a
/// count; `endpointSource` a word).
fn timing_json(t: &Timing) -> Value {
    // (plain numbers and a word: it always serialises)
    serde_json::to_value(t).unwrap_or(Value::Null)
}

/// The reader's inner fields, for tests and diagnostics: what a check program looks at beyond
/// the view (the schedule's inner workings, the keys' tables, the plan facts, the sign-in kept).
/// **Not covered by the library's compatibility promises**: a member may be added, changed or
/// dropped with any release, and a host's own logic reads [`view_of`] instead. A time that is
/// not known is `null`, as in the view; a seat, the plan facts and a failure are in their
/// snapshot forms.
///
/// ```json
/// { "timing": { ... }, "linked": {"provider": "claude", "account": "acct-1", ...} | null,
///   "seen": { ... } | null, "loginEmail": null, "loginAccount": null, "loginOrganization": null,
///   "profileFor": null, "heldReads": 0, "ownerByKey": {"k1": "ann@example.com"},
///   "accountByKey": {}, "organizationByKey": {}, "lookupFails": 0, "nextLookup": null,
///   "planFacts": { ... } | null, "planKey": null, "planCheckedAt": null,
///   "claudeNoLimitsKey": null, "nextPlanCheck": null, "kept": <as in the view>,
///   "lastLoginRead": null, "expiredLineAt": null, "loginRejected": false,
///   "forceLoginRead": false, "backoff": 0.0, "askedKey": null, "fallingBackFrom": null,
///   "lastAsked": null, "rewriteDue": false, "signInChangedAt": null, "signInRetries": 0 }
/// ```
pub fn inspect_of(m: &ReaderMachine) -> Value {
    // (plain data: it always serialises)
    fn plain<T: serde::Serialize>(v: Option<&T>) -> Value {
        v.map_or(Value::Null, |x| {
            serde_json::to_value(x).unwrap_or(Value::Null)
        })
    }
    let t = |e: Epoch| json::epoch(Some(e));
    json!({
        "timing": timing_json(m.timing()),
        "linked": plain(m.linked()),
        "seen": plain(m.seen()),
        "loginEmail": json::opt(m.login_email()),
        "loginAccount": json::opt(m.login_account()),
        "loginOrganization": json::opt(m.login_organization()),
        "profileFor": json::opt(m.profile_for()),
        "heldReads": m.held_reads(),
        "ownerByKey": m.owner_by_key(),
        "accountByKey": m.account_by_key(),
        "organizationByKey": m.organization_by_key(),
        "lookupFails": m.lookup_fails(),
        "nextLookup": t(m.next_lookup()),
        "planFacts": plain(m.plan_facts()),
        "planKey": json::opt(m.plan_key()),
        "planCheckedAt": t(m.plan_checked_at()),
        "claudeNoLimitsKey": json::opt(m.claude_no_limits_key()),
        "nextPlanCheck": t(m.next_plan_check()),
        "kept": sign_in_json(m.kept()),
        "lastLoginRead": t(m.last_login_read()),
        "expiredLineAt": t(m.expired_line_at()),
        "loginRejected": m.login_rejected(),
        "forceLoginRead": m.force_login_read(),
        "backoff": m.backoff(),
        "askedKey": json::opt(m.asked_key()),
        "fallingBackFrom": plain(m.falling_back_from()),
        "lastAsked": t(m.last_asked()),
        "rewriteDue": m.rewrite_due(),
        "signInChangedAt": json::epoch(m.sign_in_changed_at()),
        "signInRetries": m.sign_in_retries(),
    })
}

/// A sign-in as read, without its token: `{"kind", "key", "expiresAt", "plan"}`, or `null` for
/// none. `kind` is `token`, `notFound`, `denied` or `unreadable`; the other three members are
/// `null` unless it is a token (and `expiresAt` and `plan` when the sign-in does not say).
fn sign_in_json(read: Option<&SignInRead>) -> Value {
    let Some(read) = read else {
        return Value::Null;
    };
    match read {
        SignInRead::Token {
            key,
            expires_at,
            plan,
        } => json!({
            "kind": "token", "key": key, "expiresAt": json::epoch(*expires_at), "plan": json::opt(plan.as_deref()),
        }),
        SignInRead::NotFound {} => no_token("notFound"),
        SignInRead::Denied {} => no_token("denied"),
        SignInRead::Unreadable {} => no_token("unreadable"),
    }
}

fn no_token(kind: &str) -> Value {
    json!({ "kind": kind, "key": null, "expiresAt": null, "plan": null })
}

/// An event from its JSON form (`{"event": "tick", "now": ..., ...}`).
///
/// A field the event does not have is refused, with the words that name it (a misspelt member
/// is never silently ignored). A seat in an event (`linked`, `seen`) takes `provider` as
/// optional: `claude` when it is not given. A `usageFailed` event's `failure` may be the
/// failure object `au_claude_read` returns (`{"kind": "busy"}`, `{"kind": "http",
/// "httpStatus": 500}`, `{"kind": "network", "message": "..."}`, ...) as well as the event's
/// own form (`"rateLimited"`, `{"http": 500}`, `{"network": "..."}`).
pub fn event_from_json(v: &Value) -> Result<Event, Error> {
    let mut v = v.clone();
    if let Some(f) = v.get("failure").filter(|_| v["event"] == "usageFailed") {
        if let Some(own) = failure_from_read(f) {
            v["failure"] = own;
        }
    }
    serde_json::from_value(v).map_err(|why| bad(format!("not an event: {why}")))
}

/// A failure as `au_claude_read` words it (`kind`, `httpStatus`, `message`), in the form of
/// [`Failure`](crate::claude::reader::Failure). `None`: it is not that form.
fn failure_from_read(f: &Value) -> Option<Value> {
    let o = f.as_object()?;
    let kind = json::string(o.get("kind"))?;
    Some(match kind {
        "signInRejected" | "unexpectedReply" | "signInGone" | "noLimits" => Value::from(kind),
        "busy" => Value::from("rateLimited"),
        "offline" => json!({ "network": crate::claude::reader::OFFLINE }),
        "network" => {
            json!({ "network": json::string(o.get("message")).unwrap_or("network error") })
        }
        "http" => json!({ "http": num(o.get("httpStatus"))? as i64 }),
        _ => return None,
    })
}

/// The actions as a JSON array of `{"action": "fetchUsage", ...}` objects.
pub fn actions_to_json(actions: &[Action]) -> Value {
    // (plain data: it always serialises)
    serde_json::to_value(actions).unwrap_or(Value::Null)
}

/// A reading in its JSON form (what an event carries: `fiveHour`, `fetchedAt`, `source`...).
pub fn usage_to_json(u: &Usage) -> Value {
    serde_json::to_value(u).unwrap_or(Value::Null)
}

/// A reading from its JSON form.
pub fn usage_from_json(v: &Value) -> Result<Usage, Error> {
    serde_json::from_value(v.clone()).map_err(|why| bad(format!("not a reading: {why}")))
}

/// The reader's intervals of a `reader.new` config: the library's values, with `pollSeconds` and
/// `endpointSource` as shorthands for the two a host sets most, and the optional `timing` object
/// (members named as in the view's `timing`, each optional, `null` the same as absent) for any
/// of them. A member of `timing` wins over its shorthand when both are given. An unknown member
/// of `timing`, a value of the wrong kind and a negative interval are refused by name.
fn timing_of(i: &Obj) -> Result<Timing, Error> {
    let base = Timing::new(
        num(i.get("pollSeconds")).unwrap_or(300.0),
        json::string(i.get("endpointSource")).map_or(Source::Endpoint, Source::from_word),
    );
    let given = match i.get("timing") {
        None | Some(Value::Null) => return Ok(base),
        Some(Value::Object(o)) => o,
        Some(_) => return Err(bad("not a timing: \"timing\" must be an object")),
    };
    // the members are the ones the library's own timing has (so the two cannot drift apart)
    let mut all = match serde_json::to_value(&base) {
        Ok(Value::Object(o)) => o,
        _ => return Err(bad("the library's timing is not an object")),
    };
    for (name, value) in given {
        let Some(current) = all.get(name) else {
            let expected: Vec<&str> = all.keys().map(String::as_str).collect();
            return Err(bad(format!(
                "not a timing: unknown field \"{name}\", expected one of {}",
                expected.join(", ")
            )));
        };
        let ok = match (current, value) {
            (_, Value::Null) => continue,
            (Value::String(_), Value::String(_)) => true,
            (Value::Number(c), Value::Number(n)) if c.is_u64() => {
                n.as_u64().is_some_and(|n| n <= u32::MAX as u64)
            }
            (Value::Number(_), Value::Number(n)) => {
                n.as_f64().is_some_and(|n| n.is_finite() && n >= 0.0)
            }
            _ => false,
        };
        if !ok {
            return Err(bad(format!(
                "not a timing: \"{name}\" must be {}",
                match current {
                    Value::String(_) => "a text",
                    Value::Number(c) if c.is_u64() => "a whole number (0 or more)",
                    _ => "a number of seconds (0 or more)",
                }
            )));
        }
        all.insert(name.clone(), value.clone());
    }
    serde_json::from_value(Value::Object(all)).map_err(|why| bad(format!("not a timing: {why}")))
}

/// `reader.new`: `firstFetch` (when the first read is due, seconds since 1970; required),
/// `pollSeconds` (300), `linked` (`{account, organization, email}` of the account the profile
/// is linked to), `endpointSource` (the word readings from the endpoint carry; "endpoint") and
/// `timing` (the reader's intervals, see [`timing_of`]; each as the library has it by default).
fn reader_new(i: &Obj) -> Result<Value, Error> {
    let first = num(i.get("firstFetch"))
        .ok_or_else(|| bad("\"firstFetch\" (seconds since 1970) is required"))?;
    let timing = timing_of(i)?;
    let handle = ReaderHandle::new(ReaderMachine::new(
        timing,
        ops::seat_of(i.get("linked")),
        first,
    ));
    Ok(json!({ "reader": handle.snapshot(), "state": handle.machine().state().word() }))
}

/// The reader of an op's `reader` snapshot.
fn reader_of(i: &Obj) -> Result<ReaderHandle, Error> {
    ReaderHandle::restore(
        i.get("reader")
            .ok_or_else(|| bad("\"reader\" (a snapshot) is required"))?,
    )
}

/// `reader.resume`: `reader` (a snapshot) as it is after a restart (see
/// [`ReaderHandle::resume`]). Answers the next `reader` snapshot and the `state`.
fn reader_resume(i: &Obj) -> Result<Value, Error> {
    let handle = ReaderHandle::resume(
        i.get("reader")
            .ok_or_else(|| bad("\"reader\" (a snapshot) is required"))?,
    )?;
    Ok(json!({ "reader": handle.snapshot(), "state": handle.machine().state().word() }))
}

/// `reader.view`: `reader` (a snapshot) and `now`: [`view_of`].
fn reader_view(i: &Obj) -> Result<Value, Error> {
    let now = num(i.get("now")).ok_or_else(|| bad("\"now\" (seconds since 1970) is required"))?;
    Ok(reader_of(i)?.view(now))
}

/// `reader.inspect`: `reader` (a snapshot): [`inspect_of`]. For tests and diagnostics only.
fn reader_inspect(i: &Obj) -> Result<Value, Error> {
    Ok(reader_of(i)?.inspect())
}

/// `reader.needs_sign_in_read`: `reader` and `now`. Answers `{needsSignInRead}`: the kept sign-in
/// is to be read again at `now`, which is so when a read was forced (a refresh asked for), or when
/// the kept sign-in is not usable (none, rejected, or lapsing within `expiresSoon`) and the last
/// read was `signInRetry` ago (one not found or in an unknown form), `keptSignInRetry` ago (any
/// other) or, with none kept, at once. The rule the reader's tick applies itself; a host asks it
/// to schedule and in tests.
fn reader_needs_sign_in_read(i: &Obj) -> Result<Value, Error> {
    let now = num(i.get("now")).ok_or_else(|| bad("\"now\" (seconds since 1970) is required"))?;
    let h = reader_of(i)?;
    Ok(json!({ "needsSignInRead": h.machine().needs_sign_in_read(now) }))
}

/// `reader.renews_in`: `reader` and `folder` (the seat the folder is signed in to now:
/// `{account, organization, email}`, or none). Answers `{renewsIn}`: a renewal may run in the
/// folder as it is, which is so for a profile linked to no account or to the folder's own.
fn reader_renews_in(i: &Obj) -> Result<Value, Error> {
    let h = reader_of(i)?;
    let folder = ops::seat_of(i.get("folder"));
    Ok(json!({ "renewsIn": h.machine().renews_in(folder.as_ref()) }))
}

/// `reader.may_renew_by_itself`: `reader`, `autoRenew` (the setting), `folder` (as in
/// `reader.renews_in`), `lastAttempt` (when a renewal was last tried, or none) and `now`.
/// Answers `{mayRenewByItself}`: Renew is on, none is under way, the folder is not on another
/// account (as last seen nor now), and the last try was `renewSpacing` ago or more.
fn reader_may_renew(i: &Obj) -> Result<Value, Error> {
    let now = num(i.get("now")).ok_or_else(|| bad("\"now\" (seconds since 1970) is required"))?;
    let h = reader_of(i)?;
    let folder = ops::seat_of(i.get("folder"));
    let auto = json::flag(i.get("autoRenew")).unwrap_or(false);
    Ok(json!({
        "mayRenewByItself": h.machine().may_renew_by_itself(auto, folder.as_ref(), num(i.get("lastAttempt")), now)
    }))
}

/// `reader.handle`: `reader` (a snapshot) and `event`. Answers the next `reader` snapshot, the
/// `actions`, and a summary of the state (`state`: its word, `failing`, `inFlight`).
fn reader_handle(i: &Obj) -> Result<Value, Error> {
    let mut handle = ReaderHandle::restore(
        i.get("reader")
            .ok_or_else(|| bad("\"reader\" (a snapshot) is required"))?,
    )?;
    let actions =
        handle.handle_json(i.get("event").ok_or_else(|| bad("\"event\" is required"))?)?;
    let m = handle.machine();
    Ok(json!({
        "reader": handle.snapshot(),
        "actions": actions,
        "state": m.state().word(),
        "failing": m.failing(),
        "inFlight": m.in_flight(),
    }))
}
