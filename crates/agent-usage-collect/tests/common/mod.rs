//! Fakes shared by the collector's tests: no real network, no real credentials, no real
//! `claude`. Sample data only (Work, Main, Side, Lab, Test; ann@example.com).
#![allow(dead_code)]

use agent_usage_collect::clock::Clock;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

#[cfg(feature = "direct-read")]
mod direct;
#[cfg(feature = "direct-read")]
#[allow(unused_imports)]
pub use direct::*;

pub const NOW: f64 = 1_800_000_000.0;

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
