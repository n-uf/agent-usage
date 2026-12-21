//! The transport: one GET, as the host or the default `ureq` transport does it.
//!
//! The collector builds the request (URL, headers, the bearer token) and classifies the
//! answer; the transport only moves bytes. A host with its own network stack (URLSession,
//! a test fake) implements [`Transport`].

use crate::secret::Secret;
use std::fmt;
use std::time::Duration;

/// A GET request. The token is separate from the other headers so no debug print or log of
/// a request can show it.
pub struct HttpRequest {
    pub url: String,
    /// Sent as `Authorization: Bearer <token>`.
    pub bearer: Option<Secret>,
    /// The other headers, none of them secret.
    pub headers: Vec<(String, String)>,
    /// The whole request's time limit.
    pub timeout: Duration,
}

impl fmt::Debug for HttpRequest {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("HttpRequest")
            .field("url", &self.url)
            .field("bearer", &self.bearer.as_ref().map(|_| "***"))
            .field("headers", &self.headers)
            .field("timeout", &self.timeout)
            .finish()
    }
}

impl HttpRequest {
    /// The header's value, by name (any case).
    pub fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case(name))
            .map(|(_, v)| v.as_str())
    }
}

/// An answer: any HTTP status is an answer; only a failure to get one is a [`TransportError`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HttpResponse {
    pub status: u16,
    pub body: Vec<u8>,
}

/// Why there is no answer.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum TransportError {
    /// No connection at all (no network or route, a connection that was lost): the reader says
    /// "offline" and does not ask Claude Code instead. A refused connection and a name that
    /// does not resolve are not this: they are [`TransportError::Other`].
    Offline,
    /// Any other failure, in short words without a URL, a header or a token.
    Other(String),
}

/// One GET.
pub trait Transport: Send {
    /// Performs `req`. A 4xx or 5xx is `Ok` with its status. The body is read up to a cap
    /// ([`MAX_BODY`]); a longer one is cut.
    fn get(&self, req: &HttpRequest) -> Result<HttpResponse, TransportError>;
}

/// The most of a body that is read (bytes). Usage and profile replies are a few kilobytes.
pub const MAX_BODY: usize = 1 << 20;
