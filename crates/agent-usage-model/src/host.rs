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

use crate::claude::reader::{Action, Event, ReaderMachine, Timing};
use crate::error::Error;
use crate::json::{self, num, Obj};
use crate::model::{Source, Usage};
use crate::ops::{self, Mode};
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

    /// Handle an event given as JSON; the actions come back as a JSON array, in the order the
    /// host performs them.
    pub fn handle_json(&mut self, event: &Value) -> Result<Value, Error> {
        let event = event_from_json(event)?;
        Ok(actions_to_json(&self.machine.handle(event)))
    }
}

/// An event from its JSON form (`{"event": "tick", "now": ..., ...}`).
pub fn event_from_json(v: &Value) -> Result<Event, Error> {
    serde_json::from_value(v.clone()).map_err(|why| bad(format!("not an event: {why}")))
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

/// `reader.new`: `firstFetch` (when the first read is due, seconds since 1970; required),
/// `pollSeconds` (300), `linked` (`{account, organization, email}` of the account the profile
/// is linked to), `endpointSource` (the word readings from the endpoint carry; "endpoint").
fn reader_new(i: &Obj) -> Result<Value, Error> {
    let first = num(i.get("firstFetch"))
        .ok_or_else(|| bad("\"firstFetch\" (seconds since 1970) is required"))?;
    let timing = Timing::new(
        num(i.get("pollSeconds")).unwrap_or(300.0),
        json::string(i.get("endpointSource")).map_or(Source::Endpoint, Source::from_word),
    );
    let handle = ReaderHandle::new(ReaderMachine::new(
        timing,
        ops::seat_of(i.get("linked")),
        first,
    ));
    Ok(json!({ "reader": handle.snapshot(), "state": handle.machine().state().word() }))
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
