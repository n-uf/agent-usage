//! A process that is told to stop files nothing more. In a file (and so a process) of its own: the
//! signal is noted for the whole process and for good.

mod common;

use agent_usage_collect::reader_v2::{refresh, Collected, RefreshPolicy};
use agent_usage_collect::{stop_with_signals, stopped_by, FixedClock};
use agent_usage_model::v2::{CheckOutcome, CheckV2, RefreshDisposition, SeatKey, Timestamp};
use common::{TempDir, NOW};
use std::cell::Cell;
use std::fs;
use std::process::Command;

#[test]
fn a_signal_while_the_record_is_prepared_leaves_no_record() {
    let dir = TempDir::new("stopped");
    let (root, locks) = (dir.path().join("root"), dir.path().join("locks"));
    fs::create_dir(&locks).unwrap();
    let seat = SeatKey::parse("anthropic/s-9de432187002a1d3").unwrap();
    let policy = RefreshPolicy {
        lock_root: Some(locks),
        ..RefreshPolicy::new("claude_code")
    };
    stop_with_signals();
    // the source has answered, and the signal comes as the account is looked at for the commit
    let looked = Cell::new(0);
    let identity_check = || {
        looked.set(looked.get() + 1);
        if looked.get() == 1 {
            let pid = std::process::id().to_string();
            let told = Command::new("kill").args(["-s", "TERM", &pid]).status();
            assert!(told.unwrap().success());
            while stopped_by().is_none() {
                std::thread::yield_now();
            }
        }
        true
    };
    let now = Timestamp::from_epoch(NOW).unwrap();
    let ask = || {
        refresh(
            &root,
            &[],
            &seat,
            "claude",
            &policy,
            &FixedClock(NOW),
            &identity_check,
            || Collected {
                seat_key: Some(seat.clone()),
                ..Collected::failed(CheckV2::new("claude_code", CheckOutcome::Ok, now))
            },
        )
        .unwrap()
    };
    // then once more, now that it is noted before anything is asked
    for _ in 0..2 {
        let got = ask();
        assert!(!got.published && got.degraded.is_none());
        assert_eq!(got.result.refresh, RefreshDisposition::Failed);
        let readings = root.join("readings/v2/claude/anthropic");
        let left = fs::read_dir(readings).map_or(0, |d| d.count());
        assert_eq!(left, 0);
    }
    assert_eq!(looked.get(), 1);
}
