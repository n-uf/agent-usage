//! The default transport (cargo feature `http`, on by default): `ureq` over rustls with the
//! `ring` crypto provider and the bundled Mozilla roots.
//!
//! No native-tls, no Security.framework, no system trust store: the one trust decision is
//! the bundled root list, so a build never prompts and behaves the same on every Mac.
//! Redirects are not followed: the token goes to the one host it was built for.
//!
//! **What this transport does not do** (a host that needs these supplies its own transport,
//! as a Swift app does through `AuHost.http`):
//!
//! - It does not read the system proxy settings, a PAC file or the user's own certificate
//!   authorities. Only the environment is read for a proxy (`HTTPS_PROXY`, `ALL_PROXY`), and
//!   `ureq` 2 does **not** honour `NO_PROXY`: with a proxy variable set, every request goes
//!   through that proxy.
//! - Looking up a name is a blocking system call that `ureq` cannot interrupt: the request's
//!   time limit does not cover it, so a resolver that hangs can hold a call for as long as the
//!   system's own resolver timeout.
//! - The bearer token is held in `ureq`'s request headers while the call runs, in a copy this
//!   crate cannot overwrite (the copy this crate made for the call is overwritten).

use crate::secret::wipe;
use crate::transport::{HttpRequest, HttpResponse, Transport, TransportError, MAX_BODY};
use std::error::Error as _;
use std::io::Read;

/// The `ureq` transport.
pub struct UreqTransport {
    agent: ureq::Agent,
}

impl UreqTransport {
    /// A transport with an agent of its own (its own connection pool).
    pub fn new() -> UreqTransport {
        let agent = ureq::AgentBuilder::new()
            .redirects(0)
            .try_proxy_from_env(true)
            .build();
        UreqTransport { agent }
    }
}

impl Default for UreqTransport {
    fn default() -> Self {
        UreqTransport::new()
    }
}

impl Transport for UreqTransport {
    fn get(&self, req: &HttpRequest) -> Result<HttpResponse, TransportError> {
        let mut r = self.agent.get(&req.url).timeout(req.timeout);
        for (k, v) in &req.headers {
            r = r.set(k, v);
        }
        if let Some(token) = &req.bearer {
            let mut value = format!("Bearer {}", token.expose());
            r = r.set("Authorization", &value);
            // our copy is overwritten at once (ureq keeps its own until the call ends)
            wipe(&mut value);
        }
        match r.call() {
            Ok(resp) => read(resp),
            Err(ureq::Error::Status(_, resp)) => read(resp),
            Err(ureq::Error::Transport(t)) => Err(classify(&t)),
        }
    }
}

/// The body is read up to [`MAX_BODY`]. A body that stops short (the connection dropped, or
/// the server sent fewer bytes than it announced) is a transport error, never a short reply
/// for the parser to guess at.
fn read(resp: ureq::Response) -> Result<HttpResponse, TransportError> {
    let status = resp.status();
    let mut body = Vec::new();
    resp.into_reader()
        .take(MAX_BODY as u64)
        .read_to_end(&mut body)
        .map_err(|e| {
            if e.kind() == std::io::ErrorKind::TimedOut {
                TransportError::Other("timed out".to_string())
            } else {
                TransportError::Other("reply cut short".to_string())
            }
        })?;
    Ok(HttpResponse { status, body })
}

/// What an I/O error from the socket means, as cl_audit tells notConnectedToInternet,
/// networkConnectionLost and dataNotAllowed (offline) from the rest:
///
/// - **offline**: no route or network (`ENETDOWN`, `ENETUNREACH`, `EHOSTUNREACH`) and a
///   connection that was lost (`ECONNRESET`, `ECONNABORTED`, `EPIPE`, `ENOTCONN`);
/// - **timed out**: the request's time limit;
/// - `None`: anything else.
///
/// A name that does not resolve is *not* offline: it is as likely a captive portal, a broken
/// resolver or a typo as no network, and cl_audit does not call it so.
fn classify_io(e: &std::io::Error) -> Option<TransportError> {
    if let Some(code) = e.raw_os_error() {
        if [
            libc::ENETDOWN,
            libc::ENETUNREACH,
            libc::EHOSTUNREACH,
            libc::ECONNRESET,
            libc::ECONNABORTED,
            libc::EPIPE,
            libc::ENOTCONN,
        ]
        .contains(&code)
        {
            return Some(TransportError::Offline);
        }
    }
    match e.kind() {
        std::io::ErrorKind::TimedOut | std::io::ErrorKind::WouldBlock => {
            Some(TransportError::Other("timed out".to_string()))
        }
        std::io::ErrorKind::ConnectionReset
        | std::io::ErrorKind::ConnectionAborted
        | std::io::ErrorKind::BrokenPipe
        | std::io::ErrorKind::NotConnected => Some(TransportError::Offline),
        _ => None,
    }
}

fn classify(t: &ureq::Transport) -> TransportError {
    use ureq::ErrorKind;
    let mut io_error: Option<&std::io::Error> = None;
    let mut cur: Option<&(dyn std::error::Error + 'static)> = t.source();
    while let Some(e) = cur {
        if let Some(io) = e.downcast_ref::<std::io::Error>() {
            io_error = Some(io);
            break;
        }
        cur = e.source();
    }
    if let Some(found) = io_error.and_then(classify_io) {
        return found;
    }
    // short words, never the URL or a header
    TransportError::Other(
        match t.kind() {
            ErrorKind::Dns => "name lookup failed",
            ErrorKind::ConnectionFailed => "connection failed",
            ErrorKind::Io => "network error",
            ErrorKind::BadStatus => "bad status line",
            ErrorKind::BadHeader => "bad header",
            ErrorKind::TooManyRedirects => "too many redirects",
            ErrorKind::ProxyConnect | ErrorKind::ProxyUnauthorized | ErrorKind::InvalidProxyUrl => {
                "proxy failed"
            }
            _ => "request failed",
        }
        .to_string(),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{Error, ErrorKind};

    #[test]
    fn no_route_and_a_lost_connection_are_offline() {
        for code in [
            libc::ENETDOWN,
            libc::ENETUNREACH,
            libc::EHOSTUNREACH,
            libc::ECONNRESET,
            libc::ECONNABORTED,
            libc::EPIPE,
        ] {
            assert_eq!(
                classify_io(&Error::from_raw_os_error(code)),
                Some(TransportError::Offline),
                "os error {code}"
            );
        }
        assert_eq!(
            classify_io(&Error::from(ErrorKind::ConnectionReset)),
            Some(TransportError::Offline)
        );
    }

    #[test]
    fn a_timeout_a_refusal_and_a_failed_lookup_are_not_offline() {
        assert_eq!(
            classify_io(&Error::from(ErrorKind::TimedOut)),
            Some(TransportError::Other("timed out".into()))
        );
        // a refused connection is a server that said no, not a missing network
        assert_eq!(
            classify_io(&Error::from_raw_os_error(libc::ECONNREFUSED)),
            None
        );
        // getaddrinfo's failure carries no os code: it falls through to the word
        assert_eq!(
            classify_io(&Error::new(
                ErrorKind::Other,
                "failed to lookup address information"
            )),
            None
        );
    }
}
