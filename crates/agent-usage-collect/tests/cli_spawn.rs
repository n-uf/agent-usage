//! How `claude` is started (posix_spawn, as cl_kit's `Run/Group.swift` does): the host's
//! descriptors do not leak in, and SIGTERM still ends it when the host ignores or blocks the
//! signal. These change this test process's own signal dispositions, so they live in a binary
//! of their own. Fake `claude` only.
#![allow(unsafe_code)]

mod common;

#[cfg(target_os = "macos")]
use agent_usage_collect::cli::Stop;
use agent_usage_collect::cli::{ask, AskConfig, End};
use common::{fake_claude, FakeClock, TempDir, NOW};
use std::collections::BTreeMap;
#[cfg(target_os = "macos")]
use std::os::unix::io::AsRawFd;
use std::time::Duration;

fn config(dir: &TempDir, mode: &str) -> AskConfig {
    std::fs::write(dir.path().join("mode"), mode).unwrap();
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
    c
}

#[cfg(target_os = "macos")]
#[test]
fn a_descriptor_of_the_host_does_not_leak_into_claude() {
    let dir = TempDir::new("spawn-fds");
    // a host's own file, made inheritable on purpose (the worst case: no close-on-exec)
    let opened = std::fs::File::open("/dev/null").unwrap();
    // F_DUPFD (not ..._CLOEXEC): a copy at 20 or above that a plain fork+exec would pass on
    let fd = unsafe { libc::fcntl(opened.as_raw_fd(), libc::F_DUPFD, 20) };
    assert!(fd >= 20);

    let got = ask(&config(&dir, "ok"), &*FakeClock::new(NOW));
    assert_eq!(got.end, End::Answered);

    // `ls /dev/fd` in the child lists what it holds: 0, 1, 2 and a few handles of `ls` and the
    // shell itself, all low; the host's copy at 20 or above must not be among them
    let seen = std::fs::read_to_string(dir.path().join("fds.txt")).unwrap();
    let open: Vec<i32> = seen
        .split_whitespace()
        .filter_map(|n| n.parse().ok())
        .collect();
    assert!(
        !open.is_empty() && open.iter().all(|n| *n < 10),
        "claude held descriptors the host had open: {open:?} (the host's was {fd})"
    );
    unsafe {
        libc::close(fd);
    }
}

#[test]
fn sigterm_still_ends_claude_when_the_host_ignores_and_blocks_it() {
    let dir = TempDir::new("spawn-term");
    unsafe {
        libc::signal(libc::SIGTERM, libc::SIG_IGN);
        let mut set: libc::sigset_t = std::mem::zeroed();
        libc::sigemptyset(&mut set);
        libc::sigaddset(&mut set, libc::SIGTERM);
        libc::pthread_sigmask(libc::SIG_BLOCK, &set, std::ptr::null_mut());
    }
    let mut c = config(&dir, "hang");
    c.timeout = Duration::from_millis(500);
    let got = ask(&c, &*FakeClock::new(NOW));
    assert_eq!(got.end, End::TimedOut);
    // a child that inherited the host's ignored signal would only die of the kill
    #[cfg(target_os = "macos")]
    assert_eq!(got.stop, Some(Stop::Terminated));
    #[cfg(not(target_os = "macos"))]
    assert!(got.stop.is_some());
    assert!(got.signaled);
}
