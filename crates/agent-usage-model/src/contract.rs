//! The contract surface: `eval(op, input) -> output`, JSON in and JSON out, exactly the 22
//! operations of cl_audit's language-neutral contract (`contract/README.md`, "Operations").
//!
//! This is the surface the 181 cases drive (`tests/contract.rs`). It has the contract's
//! conveniences, which a production caller must not lean on: a call with no `now` is made at
//! 1800000000 (2027-01-15T08:00:00Z), numbers read from a reply carry the source "contract",
//! and `reader.script` runs a whole scripted story on a clock that starts there. A host uses
//! [`host::eval`](crate::host::eval) instead, which takes the caller's clock and source or
//! refuses the call.

use crate::error::Error;
use crate::ops::{self, Mode};
use serde_json::Value;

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
    "reader.script",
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

/// Run one operation of the contract.
///
/// `op` is the operation's name (see [`OPS`]); `input` its input object. Times are seconds
/// since 1970; where an operation needs a clock and the input names none, it is
/// 1800000000 (2027-01-15T08:00:00Z).
pub fn eval(op: &str, input: &Value) -> Result<Value, Error> {
    if op == "reader.script" {
        return ops::op_reader_script(input.as_object().unwrap_or(&serde_json::Map::new()));
    }
    ops::dispatch(op, input, Mode::Contract).unwrap_or_else(|| Err(Error::UnknownOp(op.into())))
}
