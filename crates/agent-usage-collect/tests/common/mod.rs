//! Fakes shared by the collector's tests: no real network, no real credentials, no real
//! `claude`. Sample data only (Work, Main, Side, Lab, Test; ann@example.com).
#![allow(dead_code)]

use agent_usage_collect::clock::Clock;
use agent_usage_collect::credentials::{Credentials, SignIn, TokenSignIn};
use agent_usage_collect::transport::{HttpRequest, HttpResponse, Transport, TransportError};
use std::collections::{HashMap, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

pub const NOW: f64 = 1_800_000_000.0;

pub const USAGE_BODY: &str = r#"{
  "five_hour": {"utilization": 41, "resets_at": "2027-01-15T10:00:00Z"},
  "seven_day": {"utilization": 12.5, "resets_at": "2027-01-20T00:00:00Z"}
}"#;

pub const PROFILE_BODY: &str = r#"{
  "account": {"uuid": "acct-1", "email_address": "ann@example.com", "has_claude_max": true},
  "organization": {"uuid": "org-1", "name": " Side Lab ", "organization_type": "claude_max",
                   "rate_limit_tier": "default_claude_max_5x"}
}"#;

/// A clock that moves only when told to.
pub struct FakeClock(Mutex<f64>);

impl FakeClock {
    pub fn new(at: f64) -> Arc<FakeClock> {
        Arc::new(FakeClock(Mutex::new(at)))
    }
    pub fn set(&self, at: f64) {
        *self.0.lock().unwrap() = at;
    }
    pub fn advance(&self, by: f64) {
        *self.0.lock().unwrap() += by;
    }
}

impl Clock for FakeClock {
    fn now(&self) -> f64 {
        *self.0.lock().unwrap()
    }
}

type Script = HashMap<String, VecDeque<Result<HttpResponse, TransportError>>>;

/// What a request looked like (without its token).
#[derive(Clone, Debug)]
pub struct Seen {
    pub url: String,
    pub headers: Vec<(String, String)>,
    pub bearer: Option<String>,
    pub timeout_secs: u64,
}

/// A transport that answers from a script, per URL path (`usage`, `profile`), and records what
/// it was asked. An empty script for a path answers 200 with the sample body.
#[derive(Clone, Default)]
pub struct FakeTransport {
    replies: Arc<Mutex<Script>>,
    pub seen: Arc<Mutex<Vec<Seen>>>,
}

impl FakeTransport {
    pub fn new() -> FakeTransport {
        FakeTransport::default()
    }

    pub fn reply(&self, path: &str, status: u16, body: &str) -> &FakeTransport {
        self.push(
            path,
            Ok(HttpResponse {
                status,
                body: body.as_bytes().to_vec(),
            }),
        )
    }

    pub fn fail(&self, path: &str, e: TransportError) -> &FakeTransport {
        self.push(path, Err(e))
    }

    fn push(&self, path: &str, r: Result<HttpResponse, TransportError>) -> &FakeTransport {
        self.replies
            .lock()
            .unwrap()
            .entry(path.to_string())
            .or_default()
            .push_back(r);
        self
    }

    /// How many requests for `path` were made.
    pub fn count(&self, path: &str) -> usize {
        self.seen
            .lock()
            .unwrap()
            .iter()
            .filter(|s| s.url.ends_with(&format!("/{path}")))
            .count()
    }
}

impl Transport for FakeTransport {
    fn get(&self, req: &HttpRequest) -> Result<HttpResponse, TransportError> {
        self.seen.lock().unwrap().push(Seen {
            url: req.url.clone(),
            headers: req.headers.clone(),
            bearer: req.bearer.as_ref().map(|b| b.expose().to_string()),
            timeout_secs: req.timeout.as_secs(),
        });
        let path = req.url.rsplit('/').next().unwrap_or("").to_string();
        let mut all = self.replies.lock().unwrap();
        match all.get_mut(&path).and_then(VecDeque::pop_front) {
            Some(r) => r,
            None => Ok(HttpResponse {
                status: 200,
                body: if path == "usage" {
                    USAGE_BODY.as_bytes().to_vec()
                } else {
                    PROFILE_BODY.as_bytes().to_vec()
                },
            }),
        }
    }
}

/// Credentials from a script: what to answer, how often it was asked.
pub struct FakeCredentials {
    pub answer: Mutex<Option<SignIn>>,
    pub token: String,
    pub reads: AtomicU64,
    pub expected: Option<String>,
    pub holds: Mutex<bool>,
}

impl FakeCredentials {
    pub fn token(token: &str) -> Arc<FakeCredentials> {
        Arc::new(FakeCredentials {
            answer: Mutex::new(None),
            token: token.to_string(),
            reads: AtomicU64::new(0),
            expected: Some("ann@example.com".into()),
            holds: Mutex::new(true),
        })
    }
    pub fn says(answer: SignIn) -> Arc<FakeCredentials> {
        let c = FakeCredentials::token("unused");
        *c.answer.lock().unwrap() = Some(answer);
        c
    }
}

/// The host's side of a `FakeCredentials` the test keeps a handle on.
pub struct Shared(pub Arc<FakeCredentials>);

impl FakeCredentials {
    pub fn boxed(self: &Arc<Self>) -> Box<dyn Credentials> {
        Box::new(Shared(self.clone()))
    }
}

impl Credentials for Shared {
    fn sign_in(&self) -> SignIn {
        let c = &self.0;
        c.reads.fetch_add(1, Ordering::SeqCst);
        match c.answer.lock().unwrap().take() {
            Some(a) => a,
            None => SignIn::Token(TokenSignIn::new(c.token.clone())),
        }
    }
    fn expected_email(&self) -> Option<String> {
        self.0.expected.clone()
    }
    fn kept_sign_in_holds(&self, _key: &str) -> bool {
        *self.0.holds.lock().unwrap()
    }
}

/// A folder under the system temporary folder, removed when dropped.
pub struct TempDir(pub PathBuf);

impl TempDir {
    pub fn new(name: &str) -> TempDir {
        static N: AtomicU64 = AtomicU64::new(0);
        let p = std::env::temp_dir().join(format!(
            "au-test-{name}-{}-{}",
            std::process::id(),
            N.fetch_add(1, Ordering::SeqCst)
        ));
        std::fs::create_dir_all(&p).unwrap();
        TempDir(p)
    }
    pub fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        // a test may have made a folder unreadable
        let _ =
            std::fs::set_permissions(&self.0, std::os::unix::fs::PermissionsExt::from_mode(0o700));
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// The fake `claude` script in `tests/fixtures`.
pub fn fake_claude() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/fake-claude.sh")
}
