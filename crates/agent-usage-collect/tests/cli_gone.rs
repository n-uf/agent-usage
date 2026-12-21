//! A leader that someone else reaped is "gone": its pid may be a stranger's now, so nothing is
//! signalled to it or its group. Here the host asks the system to reap children by itself
//! (SIGCHLD ignored), which makes every child "gone" at once. This changes the whole test
//! process, so it lives in a binary of its own. Fake `claude` only.
#![allow(unsafe_code)]

mod common;

use agent_usage_collect::cli::{ask, AskConfig, End};
use common::{fake_claude, FakeClock, TempDir, NOW};
use std::collections::BTreeMap;
use std::time::{Duration, Instant};

/// (`Command::status` cannot be used here: with SIGCHLD ignored its wait fails.)
fn alive(pid: &str) -> bool {
    let pid: libc::pid_t = pid.trim().parse().unwrap();
    unsafe { libc::kill(pid, 0) == 0 }
}

fn kill(pid: &str) {
    let pid: libc::pid_t = pid.trim().parse().unwrap();
    unsafe {
        libc::kill(pid, libc::SIGKILL);
    }
}

#[test]
fn a_leader_reaped_by_the_host_is_never_signalled_and_the_run_still_ends() {
    let dir = TempDir::new("gone");
    std::fs::write(dir.path().join("mode"), "background").unwrap();
    unsafe {
        libc::signal(libc::SIGCHLD, libc::SIG_IGN);
    }
    let mut c = AskConfig::new(fake_claude());
    c.config_dir = Some(dir.path().to_path_buf());
    c.timeout = Duration::from_secs(10);
    c.grace = Duration::from_millis(300);
    c.base_environment = Some(
        [("HOME", "/Users/ann"), ("PATH", "/usr/bin:/bin")]
            .iter()
            .map(|(k, v)| (k.to_string(), v.to_string()))
            .collect::<BTreeMap<_, _>>(),
    );
    let started = Instant::now();
    let got = ask(&c, &*FakeClock::new(NOW));
    assert!(started.elapsed() < Duration::from_secs(8), "the run hung");
    assert_eq!(got.end, End::Answered);
    assert!(got.usage.is_some());
    // no status is known for a child someone else reaped
    assert_eq!(got.exit_status, None);

    // the helper `claude` left in its group was not signalled (its group is not ours to signal)
    let bg = std::fs::read_to_string(dir.path().join("bg.txt")).unwrap();
    let still_there = alive(&bg);
    // tidy up whatever the test started, by pid
    kill(&bg);
    assert!(
        still_there,
        "a gone leader's group was signalled (the run: {got:?})"
    );
}
