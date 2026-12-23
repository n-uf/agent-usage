//! What the JSON calls share, in safe Rust: a request object in, a result object out, `now`
//! always given by the caller (no call reads a clock of its own).
//!
//! The FFI crate only moves strings across the boundary and catches panics; what each call
//! does lives here, where it is tested without a C compiler: the v2 exchange in
//! [`crate::wire_v2`], and with the feature `direct-read` the older calls (`claude_read`,
//! `claude_ask`, `cache_read`, `find_claude`) in this module.
//!
//! All results are objects. A failure of the *call* (a request that is not what it takes) is
//! `{"error": "<words>", "kind": "badInput" | ...}`; a failure of the *read* is a result with
//! an `outcome` that says so.

use serde_json::{json, Map, Value};
use std::time::Duration;

#[cfg(feature = "direct-read")]
mod direct;
#[cfg(feature = "direct-read")]
pub use direct::*;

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
