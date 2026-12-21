//! Small helpers for reading `serde_json::Value`s the way the contract reads them.
//!
//! The rules (taken from how cl_audit's Swift code reads replies): a number is a JSON number
//! and never a boolean; a string is a string; an object or array of the wrong kind is simply
//! "not there". Nothing here panics on odd input.

use serde_json::{Map, Value};

/// A JSON object.
pub type Obj = Map<String, Value>;

/// The value as a number (never a boolean).
pub fn num(v: Option<&Value>) -> Option<f64> {
    match v {
        Some(Value::Number(n)) => n.as_f64(),
        _ => None,
    }
}

/// The value as a string.
pub fn string(v: Option<&Value>) -> Option<&str> {
    match v {
        Some(Value::String(s)) => Some(s.as_str()),
        _ => None,
    }
}

/// The value as a real boolean (a number is not one).
pub fn flag(v: Option<&Value>) -> Option<bool> {
    match v {
        Some(Value::Bool(b)) => Some(*b),
        _ => None,
    }
}

/// The value as an object.
pub fn obj(v: Option<&Value>) -> Option<&Obj> {
    match v {
        Some(Value::Object(m)) => Some(m),
        _ => None,
    }
}

/// An array whose elements are all objects; an array with any other element is not one.
pub fn objects(v: Option<&Value>) -> Option<Vec<&Obj>> {
    match v {
        Some(Value::Array(a)) => a
            .iter()
            .map(|x| match x {
                Value::Object(m) => Some(m),
                _ => None,
            })
            .collect(),
        _ => None,
    }
}

/// `null` for none, else the value.
pub fn opt<T: Into<Value>>(v: Option<T>) -> Value {
    v.map_or(Value::Null, Into::into)
}

/// An epoch time for the result, `null` when none (or not finite).
pub fn epoch(t: Option<f64>) -> Value {
    match t {
        Some(x) if x.is_finite() => Value::from(x),
        _ => Value::Null,
    }
}

/// Swift's `CharacterSet.whitespaces`: a tab and the Unicode space separators (a no-break space
/// too), but no line break.
fn is_blank(c: char) -> bool {
    c == '\t'
        || (c.is_whitespace()
            && !matches!(
                c,
                '\n' | '\r' | '\u{b}' | '\u{c}' | '\u{85}' | '\u{2028}' | '\u{2029}'
            ))
}

/// `s` without blanks (see [`is_blank`]) at either end.
pub fn trim_blanks(s: &str) -> &str {
    s.trim_matches(is_blank)
}

// -- strict reading (a status file's keys): present with the wrong type is an error -----------

/// An error for a key of the wrong type.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct WrongType;

/// A key that may be absent or `null`, and otherwise must be a number.
pub fn strict_num(m: &Obj, key: &str) -> Result<Option<f64>, WrongType> {
    match m.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::Number(n)) => n.as_f64().map(Some).ok_or(WrongType),
        Some(_) => Err(WrongType),
    }
}

/// A key that may be absent or `null`, and otherwise must be a string.
pub fn strict_str(m: &Obj, key: &str) -> Result<Option<String>, WrongType> {
    match m.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(s)) => Ok(Some(s.clone())),
        Some(_) => Err(WrongType),
    }
}

/// A key that may be absent or `null`, and otherwise must be a boolean.
pub fn strict_flag(m: &Obj, key: &str) -> Result<Option<bool>, WrongType> {
    match m.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::Bool(b)) => Ok(Some(*b)),
        Some(_) => Err(WrongType),
    }
}

/// A key that must be present and a boolean.
pub fn required_flag(m: &Obj, key: &str) -> Result<bool, WrongType> {
    match m.get(key) {
        Some(Value::Bool(b)) => Ok(*b),
        _ => Err(WrongType),
    }
}

/// A key that must be present and a number.
pub fn required_num(m: &Obj, key: &str) -> Result<f64, WrongType> {
    match m.get(key) {
        Some(Value::Number(n)) => n.as_f64().ok_or(WrongType),
        _ => Err(WrongType),
    }
}

/// A key that must be present and a string.
pub fn required_str(m: &Obj, key: &str) -> Result<String, WrongType> {
    match m.get(key) {
        Some(Value::String(s)) => Ok(s.clone()),
        _ => Err(WrongType),
    }
}
