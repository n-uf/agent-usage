//! The default transport (cargo feature `http`, on by default): `ureq` over rustls with the
//! `ring` crypto provider and the bundled Mozilla roots.
//!
//! No native-tls, no Security.framework, no system trust store: the one trust decision is
//! the bundled root list, so a build never prompts and behaves the same on every Mac.
//! Proxies come from the environment (`HTTPS_PROXY`, `ALL_PROXY`, `NO_PROXY` as ureq reads
//! them). Redirects are not followed: the token goes to the one host it was built for.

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
            r = r.set("Authorization", &format!("Bearer {}", token.expose()));
        }
        match r.call() {
            Ok(resp) => Ok(read(resp)),
            Err(ureq::Error::Status(_, resp)) => Ok(read(resp)),
            Err(ureq::Error::Transport(t)) => Err(classify(&t)),
        }
    }
}

fn read(resp: ureq::Response) -> HttpResponse {
    let status = resp.status();
    let mut body = Vec::new();
    // a body that fails half way is a short body: the parser calls it an unexpected reply
    let _ = resp
        .into_reader()
        .take(MAX_BODY as u64)
        .read_to_end(&mut body);
    HttpResponse { status, body }
}

/// "No connection at all" is told from every other failure, as cl_audit tells
/// notConnectedToInternet, networkConnectionLost and dataNotAllowed from the rest.
fn classify(t: &ureq::Transport) -> TransportError {
    use ureq::ErrorKind;
    if t.kind() == ErrorKind::Dns {
        return TransportError::Offline;
    }
    let mut io_error: Option<&std::io::Error> = None;
    let mut cur: Option<&(dyn std::error::Error + 'static)> = t.source();
    while let Some(e) = cur {
        if let Some(io) = e.downcast_ref::<std::io::Error>() {
            io_error = Some(io);
            break;
        }
        cur = e.source();
    }
    if let Some(code) = io_error.and_then(|e| e.raw_os_error()) {
        if [libc::ENETDOWN, libc::ENETUNREACH, libc::EHOSTUNREACH].contains(&code) {
            return TransportError::Offline;
        }
    }
    if io_error.is_some_and(|e| {
        matches!(
            e.kind(),
            std::io::ErrorKind::TimedOut | std::io::ErrorKind::WouldBlock
        )
    }) {
        return TransportError::Other("timed out".to_string());
    }
    // short words, never the URL or a header
    TransportError::Other(
        match t.kind() {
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
