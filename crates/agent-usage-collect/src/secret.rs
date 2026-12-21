//! A text that must never be printed, logged or stored: a bearer token.
//!
//! `Secret` has no `Display`, no `Clone`, a `Debug` that shows nothing, and overwrites its
//! bytes when it is dropped. It is how a token travels from the host's credential callback to
//! the transport and nowhere else: the collector never writes one to a file, a log line, an
//! error message or the cache.

use std::fmt;
use std::hint::black_box;

/// A secret text (a token).
pub struct Secret(String);

impl Secret {
    /// Wraps `text`.
    pub fn new(text: impl Into<String>) -> Secret {
        Secret(text.into())
    }

    /// The text, for the one place that needs it (a header, a hash).
    pub fn expose(&self) -> &str {
        &self.0
    }

    /// An independent copy (a second owner must be asked for on purpose).
    pub fn duplicate(&self) -> Secret {
        Secret(self.0.clone())
    }
}

impl fmt::Debug for Secret {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Secret(***)")
    }
}

impl PartialEq for Secret {
    fn eq(&self, other: &Secret) -> bool {
        self.0 == other.0
    }
}

impl Drop for Secret {
    fn drop(&mut self) {
        wipe(&mut self.0);
    }
}

/// Overwrites the text's bytes with zeros and empties it (the buffer is rewritten in place,
/// so no `unsafe` is needed: the text is cleared and refilled with NULs to its old length).
pub fn wipe(s: &mut String) {
    let n = s.len();
    s.clear();
    s.extend(std::iter::repeat('\0').take(n));
    // keeps the compiler from dropping the overwrite as dead
    black_box(&*s);
    s.clear();
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn debug_shows_nothing() {
        let s = Secret::new("sk-ant-oat01-sample");
        assert_eq!(format!("{s:?}"), "Secret(***)");
        assert_eq!(format!("{:?}", Some(&s)), "Some(Secret(***))");
    }
}
