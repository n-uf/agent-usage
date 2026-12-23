//! `initialize`'s answer is waited for once the numbers are there, and not for long. In a binary
//! of its own, as one test: a process runs one `claude` at a time, and these runs are timed.

mod common;

use agent_usage_collect::cli::{ask, AskConfig, Asked, End};
use common::{fake_claude, FakeClock, TempDir, NOW};
use std::collections::BTreeMap;
use std::time::{Duration, Instant};

fn timed(mode: &str, timeout: Duration) -> (Asked, Duration) {
    let dir = TempDir::new("cli-initialize");
    std::fs::write(dir.path().join("mode"), mode).unwrap();
    let mut c = AskConfig::new(fake_claude());
    c.config_dir = Some(dir.path().to_path_buf());
    c.timeout = timeout;
    c.grace = Duration::from_millis(300);
    c.base_environment = Some(BTreeMap::from([("PATH".into(), "/usr/bin:/bin".into())]));
    let started = Instant::now();
    let got = ask(&c, &*FakeClock::new(NOW));
    (got, started.elapsed())
}

#[test]
fn who_it_is_is_waited_for_after_the_numbers_for_two_seconds_at_most() {
    // it comes a moment later
    let (got, took) = timed("late_init", Duration::from_secs(10));
    assert_eq!(got.end, End::Answered);
    assert_eq!(got.usage.unwrap().five_hour, Some(33.0));
    let email = got.account.and_then(|a| a.email);
    assert_eq!(email.as_deref(), Some("ann@example.com"));
    assert!(took < Duration::from_millis(1900), "{took:?}");

    // it never comes: the numbers stand, and it is no timeout
    let (got, took) = timed("never_init", Duration::from_secs(10));
    assert_eq!(got.end, End::Answered);
    assert!(got.usage.is_some() && got.account.is_none());
    assert!(took >= Duration::from_millis(1950), "{took:?}");
    assert!(took < Duration::from_secs(5), "{took:?}");

    // the run's own time is less than that
    let (got, took) = timed("never_init", Duration::from_millis(500));
    assert_eq!(got.end, End::Answered);
    assert!(took < Duration::from_millis(1800), "{took:?}");
}
