//! Why a JSON call could not be answered.

use std::fmt;

/// Why a call of [`contract::eval`](crate::contract::eval) or [`host::eval`](crate::host::eval)
/// could not be answered.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub enum Error {
    /// No such operation.
    UnknownOp(String),
    /// The input is not what the operation takes: a word it does not know, a clock or source
    /// that is missing, an event that is not one, a script step that goes back in time. Never
    /// silently defaulted.
    BadInput(String),
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Error::UnknownOp(op) => write!(f, "unknown operation \"{op}\""),
            Error::BadInput(why) => write!(f, "bad input: {why}"),
        }
    }
}

impl std::error::Error for Error {}
