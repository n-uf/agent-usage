//! The v2 exchange over real files and locks in temporary folders, with counted fake sources.
//! No network, no `claude`, no real profile, and never the user's own lock folder.

mod common;

use agent_usage_collect::clock::Clock;
use agent_usage_collect::reader_v2::{
    observe_with, peek, refresh, Collected, Degraded, ObserveError, RefreshPolicy, Refreshed, Roots,
};
use agent_usage_collect::store_v2::{read_record, record_path, write_record, StoreError};
use agent_usage_model::decimal::Decimal;
use agent_usage_model::v2::{
    local_seat_key, Cadence, CheckOutcome, CheckV2, MeterState, Quantities, RecordV2,
    RefreshDisposition, SeatKey, ThrottleScope, TimeBasis, Timestamp, WindowV2,
};
use common::{FakeClock, TempDir, NOW};
use serde_json::{json, Value};
use std::fs;
use std::os::unix::fs::{symlink, MetadataExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Barrier};
use std::time::{Duration, Instant};

const SOURCE: &str = "claude_code";
const PRODUCT: &str = "claude";

fn seat() -> SeatKey {
    SeatKey::parse("anthropic/s-9de432187002a1d3").unwrap()
}

fn at(offset: f64) -> Timestamp {
    Timestamp::from_epoch(NOW + offset).unwrap()
}

fn weekly(used: &str, observed: Timestamp, source: &str) -> WindowV2 {
    WindowV2 {
        id: "weekly".into(),
        scope: "all".into(),
        cadence: Cadence::Rolling { seconds: 604_800 },
        state: MeterState::Active,
        unit: "percent".into(),
        currency: None,
        quantities: Quantities::of_limit(
            Decimal::parse(used).unwrap(),
            Decimal::parse("100").unwrap(),
        ),
        unlimited: false,
        refusal: None,
        resets_at: Some(at(86_400.0)),
        period_id: None,
        observed_at: observed,
        time_basis: TimeBasis::Capture,
        source: source.into(),
    }
}

fn record(windows: Vec<WindowV2>, checks: Vec<CheckV2>) -> RecordV2 {
    let mut r = RecordV2::new(seat(), PRODUCT);
    r.windows = windows;
    r.checks = checks;
    r
}

fn measured(clock: &dyn Clock, used: &str) -> Collected {
    let now = Timestamp::from_epoch(clock.now()).unwrap();
    Collected {
        seat_key: Some(seat()),
        windows: vec![weekly(used, now, SOURCE)],
        credits: Vec::new(),
        check: CheckV2::new(SOURCE, CheckOutcome::Ok, now),
        pool: None,
    }
}

/// One user's machine: two programs' roots and the locks they share.
struct Machine {
    dir: TempDir,
}

impl Machine {
    fn new(name: &str) -> Machine {
        let m = Machine {
            dir: TempDir::new(name),
        };
        fs::create_dir(m.locks()).unwrap();
        m
    }
    fn locks(&self) -> PathBuf {
        self.dir.path().join("locks")
    }
    fn own(&self) -> PathBuf {
        self.dir.path().join("own")
    }
    fn peer(&self) -> PathBuf {
        self.dir.path().join("peer")
    }
    fn policy(&self) -> RefreshPolicy {
        RefreshPolicy {
            lock_root: Some(self.locks()),
            wait: Duration::from_secs(20),
            ..RefreshPolicy::new(SOURCE)
        }
    }
    fn publish(&self, root: &Path, r: &RecordV2) {
        assert_eq!(write_record(root, r, &|| true), Ok(true));
    }
    fn refresh(
        &self,
        policy: &RefreshPolicy,
        clock: &dyn Clock,
        source: impl FnOnce() -> Collected,
    ) -> Refreshed {
        refresh(
            &self.own(),
            &[self.peer()],
            &seat(),
            PRODUCT,
            policy,
            clock,
            &|| true,
            source,
        )
        .unwrap()
    }
}

fn used(r: &agent_usage_model::v2::PeekResultV1) -> String {
    let w = &r.snapshot.as_ref().expect("a snapshot").windows[0];
    w.window.quantities.used.unwrap().to_string()
}

fn never() -> Collected {
    panic!("the source was asked")
}

// -- the store -------------------------------------------------------------------------------------

#[test]
fn a_record_is_filed_by_its_seat_owner_only_and_read_back() {
    let m = Machine::new("store");
    let r = record(vec![weekly("62", at(0.0), SOURCE)], vec![]);
    m.publish(&m.own(), &r);
    let path = record_path(&m.own(), &seat(), PRODUCT).unwrap();
    assert!(path.ends_with("own/readings/v2/claude/anthropic/s-9de432187002a1d3.json"));
    assert_eq!(fs::metadata(&path).unwrap().mode() & 0o777, 0o600);
    let mut dir = path.parent().unwrap().to_path_buf();
    while dir != *m.dir.path() {
        assert_eq!(fs::metadata(&dir).unwrap().mode() & 0o777, 0o700, "{dir:?}");
        dir.pop();
    }
    assert_eq!(read_record(&m.own(), &seat(), PRODUCT), Some(r));
    // another product or seat has no record there
    assert_eq!(read_record(&m.own(), &seat(), "other"), None);
    let left: Vec<_> = fs::read_dir(path.parent().unwrap()).unwrap().collect();
    assert_eq!(left.len(), 1, "a temporary file was left");
}

#[test]
fn a_peek_makes_nothing_and_asks_nobody() {
    let m = Machine::new("peek");
    let roots = Roots {
        owner: Some(m.own()),
        peers: vec![m.peer()],
    };
    let got = peek(&roots, &seat(), PRODUCT, at(0.0), 300);
    assert!(got.snapshot.is_none() && got.checks.is_empty());
    assert!(!m.own().exists() && !m.peer().exists());
    assert_eq!(fs::read_dir(m.locks()).unwrap().count(), 0);
}

#[test]
fn a_record_must_be_where_its_own_words_say() {
    let m = Machine::new("words");
    let r = record(vec![weekly("62", at(0.0), SOURCE)], vec![]);
    m.publish(&m.own(), &r);
    let from = record_path(&m.own(), &seat(), PRODUCT).unwrap();
    // the same bytes under another seat's name
    let other = SeatKey::parse("anthropic/s-0000000000000000").unwrap();
    fs::copy(&from, record_path(&m.own(), &other, PRODUCT).unwrap()).unwrap();
    assert_eq!(read_record(&m.own(), &other, PRODUCT), None);
    // and under another product's
    let to = record_path(&m.own(), &seat(), "other").unwrap();
    fs::create_dir_all(to.parent().unwrap()).unwrap();
    fs::copy(&from, &to).unwrap();
    assert_eq!(read_record(&m.own(), &seat(), "other"), None);
}

#[test]
fn links_and_open_folders_are_refused() {
    let m = Machine::new("links");
    let r = record(vec![weekly("62", at(0.0), SOURCE)], vec![]);
    m.publish(&m.peer(), &r);
    // a root that is a link
    let link = m.dir.path().join("link");
    symlink(m.peer(), &link).unwrap();
    assert_eq!(read_record(&link, &seat(), PRODUCT), None);
    assert!(write_record(&link, &r, &|| true).is_err());
    let slash = PathBuf::from(format!("{}/", link.display()));
    assert_eq!(read_record(&slash, &seat(), PRODUCT), None);
    // a folder on the way that is a link
    fs::create_dir(m.own()).unwrap();
    symlink(m.peer().join("readings"), m.own().join("readings")).unwrap();
    assert_eq!(read_record(&m.own(), &seat(), PRODUCT), None);
    assert!(write_record(&m.own(), &r, &|| true).is_err());
    // a record that is a link: not read, and a write replaces the link, not what it points at
    fs::remove_file(m.own().join("readings")).unwrap();
    let path = record_path(&m.own(), &seat(), PRODUCT).unwrap();
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    let target = record_path(&m.peer(), &seat(), PRODUCT).unwrap();
    symlink(&target, &path).unwrap();
    assert_eq!(read_record(&m.own(), &seat(), PRODUCT), None);
    let before = fs::read(&target).unwrap();
    let newer = record(vec![weekly("70", at(1.0), SOURCE)], vec![]);
    m.publish(&m.own(), &newer);
    assert_eq!(fs::read(&target).unwrap(), before);
    assert!(!fs::symlink_metadata(&path).unwrap().is_symlink());
    // a record, or a folder, that others can write to
    fs::set_permissions(&path, fs::Permissions::from_mode(0o666)).unwrap();
    assert_eq!(read_record(&m.own(), &seat(), PRODUCT), None);
    fs::set_permissions(&path, fs::Permissions::from_mode(0o600)).unwrap();
    assert!(read_record(&m.own(), &seat(), PRODUCT).is_some());
    fs::set_permissions(m.own(), fs::Permissions::from_mode(0o777)).unwrap();
    assert_eq!(read_record(&m.own(), &seat(), PRODUCT), None);
    assert!(write_record(&m.own(), &r, &|| true).is_err());
}

#[test]
fn a_path_never_comes_from_unchecked_text() {
    let m = Machine::new("segments");
    for product in ["..", "a/b", "", "A", "a\0b"] {
        assert!(record_path(&m.own(), &seat(), product).is_err());
        let policy = m.policy();
        let got = refresh(
            &m.own(),
            &[],
            &seat(),
            product,
            &policy,
            &NOW_CLOCK,
            &|| true,
            never,
        );
        assert!(got.is_err());
        let policy = RefreshPolicy {
            quota_domain: Some(product.into()),
            ..policy
        };
        let got = refresh(
            &m.own(),
            &[],
            &seat(),
            PRODUCT,
            &policy,
            &NOW_CLOCK,
            &|| true,
            never,
        );
        assert!(got.is_err());
    }
    let r = record(vec![], vec![]);
    assert!(write_record(Path::new("relative"), &r, &|| true).is_err());
    assert_eq!(fs::read_dir(m.dir.path()).unwrap().count(), 1); // the locks' folder
}

const NOW_CLOCK: agent_usage_collect::FixedClock = agent_usage_collect::FixedClock(NOW);

#[test]
fn a_newer_format_is_neither_read_nor_replaced() {
    let m = Machine::new("newer");
    let r = record(vec![weekly("62", at(0.0), SOURCE)], vec![]);
    m.publish(&m.own(), &r);
    let path = record_path(&m.own(), &seat(), PRODUCT).unwrap();
    let mut v = r.to_value();
    v["schemaVersion"] = json!(3);
    fs::write(&path, v.to_string()).unwrap();
    let there = fs::read(&path).unwrap();
    assert_eq!(read_record(&m.own(), &seat(), PRODUCT), None);
    assert_eq!(
        write_record(&m.own(), &r, &|| true),
        Err(StoreError::NewerFormat)
    );
    assert_eq!(fs::read(&path).unwrap(), there);
    // a refresh still answers its caller, and says that it could not share
    let got = m.refresh(&m.policy(), &NOW_CLOCK, || measured(&NOW_CLOCK, "71"));
    assert_eq!(used(&got.result), "71");
    assert_eq!(got.degraded, Some(Degraded::NewerFormat));
    assert!(!got.published);
    assert_eq!(fs::read(&path).unwrap(), there);
}

#[test]
fn what_is_no_record_is_no_evidence_and_no_obstacle() {
    let m = Machine::new("junk");
    let r = record(vec![weekly("62", at(0.0), SOURCE)], vec![]);
    m.publish(&m.own(), &r);
    let path = record_path(&m.own(), &seat(), PRODUCT).unwrap();
    let half = r.to_value().to_string();
    let huge = format!("{}{}", r.to_value(), " ".repeat(256 * 1024));
    for junk in [
        "",
        "{",
        &half[..half.len() / 2],
        "[]",
        "null",
        huge.as_str(),
    ] {
        fs::write(&path, junk).unwrap();
        assert_eq!(read_record(&m.own(), &seat(), PRODUCT), None);
        m.publish(&m.own(), &r);
        assert!(read_record(&m.own(), &seat(), PRODUCT).is_some());
    }
    // too large to write
    let mut big = r.clone();
    big.windows = (0..256)
        .map(|i| {
            let mut w = weekly("1", at(0.0), SOURCE);
            w.scope = format!("model:{i}-{}", "x".repeat(80));
            w.period_id = Some("p".repeat(64));
            w.source = "s".repeat(48);
            w.quantities.used = Decimal::parse(&format!("1.{}", "0".repeat(29)));
            w.quantities.remaining = Decimal::parse(&format!("99.{}", "0".repeat(29)));
            w.unit = "u".repeat(32);
            w.cadence = Cadence::CalendarMonth {
                months: 1,
                zone: "z".repeat(60),
            };
            w.id = "i".repeat(64);
            w
        })
        .collect();
    assert!(big.validate().is_ok());
    let size = big.to_value().to_string().len();
    let wrote = write_record(&m.own(), &big, &|| true);
    assert_eq!(wrote.is_ok(), size < 256 * 1024, "{size} bytes: {wrote:?}");
}

#[test]
fn a_writer_that_died_leaves_the_old_record_and_its_leftovers_go() {
    let m = Machine::new("crash");
    let r = record(vec![weekly("62", at(0.0), SOURCE)], vec![]);
    m.publish(&m.own(), &r);
    let path = record_path(&m.own(), &seat(), PRODUCT).unwrap();
    // half a new record, beside the old one
    let tmp = path.with_file_name(".tmp.99999.0");
    fs::write(&tmp, "{\"schemaVersion\": 2, \"win").unwrap();
    assert_eq!(read_record(&m.own(), &seat(), PRODUCT), Some(r.clone()));
    m.publish(&m.own(), &r);
    assert!(tmp.exists(), "it may be another process's, still writing");
    let old = std::time::SystemTime::now() - Duration::from_secs(3600);
    fs::File::options()
        .write(true)
        .open(&tmp)
        .unwrap()
        .set_modified(old)
        .unwrap();
    m.publish(&m.own(), &r);
    assert!(!tmp.exists());
}

#[test]
fn readers_see_whole_records_while_writers_replace_them() {
    let m = Machine::new("tearing");
    let root = m.own();
    let seed = record(vec![weekly("0", at(0.0), SOURCE)], vec![]);
    m.publish(&root, &seed);
    let done = Arc::new(AtomicU64::new(0));
    std::thread::scope(|s| {
        for t in 0..3u64 {
            let (root, done) = (&root, done.clone());
            s.spawn(move || {
                for i in 0..60u64 {
                    let used = (t * 30 + i % 30).to_string();
                    let r = record(vec![weekly(&used, at(0.0), SOURCE)], vec![]);
                    write_record(root, &r, &|| true).unwrap();
                }
                done.fetch_add(1, Ordering::SeqCst);
            });
        }
        while done.load(Ordering::SeqCst) < 3 {
            assert!(
                read_record(&root, &seat(), PRODUCT).is_some(),
                "a torn read"
            );
        }
    });
}

// -- observe ---------------------------------------------------------------------------------------

#[test]
fn an_observation_is_merged_and_never_moves_a_time() {
    let m = Machine::new("observe");
    let clock = FakeClock::new(NOW);
    let locks = m.locks();
    let see = |r: &RecordV2| observe_with(Some(&locks), &m.own(), r, &|| true, &*clock);
    let mut five = weekly("10", at(-100.0), SOURCE);
    five.id = "five_hour".into();
    five.resets_at = Some(at(50.0));
    see(&record(
        vec![five, weekly("54", at(-100.0), SOURCE)],
        vec![],
    ))
    .unwrap();
    // a new event that names only the week
    see(&record(vec![weekly("55", at(-10.0), SOURCE)], vec![])).unwrap();
    let r = read_record(&m.own(), &seat(), PRODUCT).unwrap();
    assert_eq!(r.windows.len(), 2);
    let of = |id: &str| r.windows.iter().find(|w| w.id == id).unwrap();
    assert_eq!(
        of("five_hour").observed_at,
        at(-100.0),
        "it keeps its own time"
    );
    assert_eq!(of("weekly").observed_at, at(-10.0));
    // an older one that comes late changes nothing
    see(&record(vec![weekly("54", at(-60.0), SOURCE)], vec![])).unwrap();
    let r = read_record(&m.own(), &seat(), PRODUCT).unwrap();
    assert!(r.windows.iter().any(|w| w.observed_at == at(-10.0)));
    assert_eq!(r.windows.len(), 2);
    // another source's figure is kept beside it, and a period that is over goes
    clock.set(NOW + 60.0);
    see(&record(vec![weekly("56", at(55.0), "status_line")], vec![])).unwrap();
    let r = read_record(&m.own(), &seat(), PRODUCT).unwrap();
    let mut left: Vec<_> = r.windows.iter().map(|w| w.source.as_str()).collect();
    left.sort_unstable();
    assert_eq!(left, [SOURCE, "status_line"]);
}

#[test]
fn an_account_that_changed_is_noticed_at_the_last_moment() {
    let m = Machine::new("switch");
    let r = record(vec![weekly("54", at(0.0), SOURCE)], vec![]);
    let asked = AtomicU64::new(0);
    // right when the call begins, and wrong once the new file is about to take its place
    let check = || asked.fetch_add(1, Ordering::SeqCst) == 0;
    let got = observe_with(Some(&m.locks()), &m.own(), &r, &check, &NOW_CLOCK);
    assert_eq!(got, Err(ObserveError::IdentityChanged));
    assert_eq!(asked.load(Ordering::SeqCst), 2);
    assert_eq!(read_record(&m.own(), &seat(), PRODUCT), None);
    let dir = record_path(&m.own(), &seat(), PRODUCT).unwrap();
    assert_eq!(fs::read_dir(dir.parent().unwrap()).unwrap().count(), 0);
}

#[test]
fn ones_own_trouble_with_access_is_not_told() {
    let m = Machine::new("access");
    let r = record(
        vec![],
        vec![CheckV2::new(SOURCE, CheckOutcome::NoSignIn, at(0.0))],
    );
    observe_with(Some(&m.locks()), &m.own(), &r, &|| true, &NOW_CLOCK).unwrap();
    let path = record_path(&m.own(), &seat(), PRODUCT).unwrap();
    let text = fs::read_to_string(path).unwrap();
    assert!(text.contains("\"unavailable\"") && !text.contains("no_sign_in"));
}

// -- refresh ---------------------------------------------------------------------------------------

#[test]
fn whoever_asks_at_once_makes_one_request() {
    for readers in [2, 8, 32] {
        let m = Machine::new("crowd");
        let asked = AtomicU64::new(0);
        let barrier = Barrier::new(readers);
        let (got, clock) = (
            std::sync::Mutex::new(Vec::new()),
            agent_usage_collect::SystemClock,
        );
        let now = Timestamp::from_epoch(clock.now()).unwrap();
        std::thread::scope(|s| {
            for i in 0..readers {
                let (m, asked, barrier, got) = (&m, &asked, &barrier, &got);
                s.spawn(move || {
                    // half of them are apps of their own, and half are asked for by a person
                    let owner = if i % 2 == 0 { m.own() } else { m.peer() };
                    let other = if i % 2 == 0 { m.peer() } else { m.own() };
                    let policy = RefreshPolicy {
                        manual: i % 4 < 2,
                        ..m.policy()
                    };
                    barrier.wait();
                    let r = refresh(
                        &owner,
                        &[other],
                        &seat(),
                        PRODUCT,
                        &policy,
                        &clock,
                        &|| true,
                        || {
                            asked.fetch_add(1, Ordering::SeqCst);
                            std::thread::sleep(Duration::from_millis(150));
                            let mut c = measured(&clock, "62");
                            c.windows[0].resets_at = Some(now.plus(86_400));
                            c
                        },
                    )
                    .unwrap();
                    got.lock().unwrap().push(r);
                });
            }
        });
        assert_eq!(asked.load(Ordering::SeqCst), 1, "{readers} readers");
        let got = got.into_inner().unwrap();
        assert!(got.iter().all(|r| used(&r.result) == "62"));
        let by = |d| got.iter().filter(|r| r.result.refresh == d).count();
        assert_eq!(by(RefreshDisposition::Refreshed), 1);
        assert_eq!(by(RefreshDisposition::Reused), readers - 1);
    }
}

#[test]
fn whoever_waits_too_long_gets_what_there_is_and_starts_nothing() {
    let m = Machine::new("impatient");
    m.publish(
        &m.own(),
        &record(vec![weekly("54", at(-900.0), SOURCE)], vec![]),
    );
    let name = "anthropic.s-9de432187002a1d3.claude.lock";
    let path = m.locks().join(name);
    let held = agent_usage_collect::lock::FileLock::acquire(&path, Duration::ZERO).unwrap();
    let policy = RefreshPolicy {
        wait: Duration::from_millis(200),
        manual: true,
        ..m.policy()
    };
    let started = Instant::now();
    let got = m.refresh(&policy, &NOW_CLOCK, never);
    assert!(started.elapsed() < Duration::from_secs(2));
    assert_eq!(got.result.refresh, RefreshDisposition::InProgress);
    assert_eq!(used(&got.result), "54");
    assert_eq!(got.result.snapshot.unwrap().windows[0].age_seconds, 900);
    // the holder died: the system let go, and the next one asks
    drop(held);
    let got = m.refresh(&policy, &NOW_CLOCK, || measured(&NOW_CLOCK, "60"));
    assert_eq!(got.result.refresh, RefreshDisposition::Refreshed);
}

#[test]
fn fresh_evidence_is_enough_until_a_person_asks() {
    let m = Machine::new("fresh");
    m.publish(
        &m.peer(),
        &record(vec![weekly("54", at(-120.0), SOURCE)], vec![]),
    );
    let got = m.refresh(&m.policy(), &NOW_CLOCK, never);
    assert_eq!(got.result.refresh, RefreshDisposition::Reused);
    assert!(!m.own().exists(), "a peer's value is not copied");
    let manual = RefreshPolicy {
        manual: true,
        ..m.policy()
    };
    let got = m.refresh(&manual, &NOW_CLOCK, || measured(&NOW_CLOCK, "55"));
    assert_eq!(got.result.refresh, RefreshDisposition::Refreshed);
    assert!(got.published);
    assert_eq!(used(&got.result), "55");
}

fn busy(checked: f64, until: f64) -> CheckV2 {
    CheckV2 {
        next_try_at: Some(at(until)),
        ..CheckV2::new(SOURCE, CheckOutcome::Busy, at(checked))
    }
}

#[test]
fn a_busy_provider_is_left_alone_even_when_a_person_asks() {
    let m = Machine::new("busy");
    let manual = RefreshPolicy {
        manual: true,
        ..m.policy()
    };
    let clock = FakeClock::new(NOW);
    m.publish(
        &m.own(),
        &record(vec![weekly("54", at(-400.0), SOURCE)], vec![]),
    );
    let got = m.refresh(&manual, &*clock, || Collected::failed(busy(0.0, 900.0)));
    assert_eq!(got.result.refresh, RefreshDisposition::Failed);
    assert_eq!(used(&got.result), "54", "the last good value stays");
    for (offset, waits) in [(6.0, true), (300.0, true), (899.0, true), (901.0, false)] {
        clock.set(NOW + offset);
        let asked = AtomicU64::new(0);
        let got = m.refresh(&manual, &*clock, || {
            asked.fetch_add(1, Ordering::SeqCst);
            measured(&*clock, "60")
        });
        assert_eq!(asked.load(Ordering::SeqCst) == 0, waits, "at {offset}");
        if waits {
            assert_eq!(got.result.refresh, RefreshDisposition::Deferred);
            assert_eq!(got.result.checks[0].next_try_at, Some(at(900.0)));
        }
    }
}

#[test]
fn a_peers_deadline_holds_for_ten_minutes_and_only_its_source() {
    let m = Machine::new("peer-busy");
    let manual = RefreshPolicy {
        manual: true,
        ..m.policy()
    };
    m.publish(&m.peer(), &record(vec![], vec![busy(-10.0, 86_400.0)]));
    let clock = FakeClock::new(NOW);
    let got = m.refresh(&manual, &*clock, never);
    assert_eq!(got.result.refresh, RefreshDisposition::Deferred);
    assert_eq!(got.result.checks[0].next_try_at, Some(at(590.0)));
    let other = RefreshPolicy {
        source: "status_line".into(),
        ..manual.clone()
    };
    let ask = || Collected::failed(CheckV2::new("status_line", CheckOutcome::Empty, at(0.0)));
    let got = m.refresh(&other, &*clock, ask);
    assert_eq!(got.result.refresh, RefreshDisposition::Failed);
    // the whole domain's deadline holds for every source
    let domain = CheckV2 {
        throttle_scope: ThrottleScope::QuotaDomain,
        ..busy(-10.0, 86_400.0)
    };
    m.publish(&m.peer(), &record(vec![], vec![domain]));
    clock.set(NOW + 60.0);
    let got = m.refresh(&other, &*clock, never);
    assert_eq!(got.result.refresh, RefreshDisposition::Deferred);
    clock.set(NOW + 591.0);
    let got = m.refresh(&manual, &*clock, || measured(&*clock, "60"));
    assert_eq!(got.result.refresh, RefreshDisposition::Refreshed);
}

#[test]
fn a_source_that_just_failed_is_not_asked_again_at_once() {
    let m = Machine::new("floor");
    let manual = RefreshPolicy {
        manual: true,
        ..m.policy()
    };
    m.publish(
        &m.own(),
        &record(vec![weekly("54", at(-900.0), SOURCE)], vec![]),
    );
    let clock = FakeClock::new(NOW);
    let empty = || Collected::failed(CheckV2::new(SOURCE, CheckOutcome::Empty, at(0.0)));
    let got = m.refresh(&manual, &*clock, empty);
    assert_eq!(got.result.refresh, RefreshDisposition::Failed);
    assert_eq!(used(&got.result), "54");
    assert_eq!(got.result.checks[0].outcome, CheckOutcome::Empty);
    clock.set(NOW + 4.0);
    let got = m.refresh(&manual, &*clock, never);
    assert_eq!(got.result.refresh, RefreshDisposition::Reused);
    clock.set(NOW + 5.0);
    let got = m.refresh(&manual, &*clock, || measured(&*clock, "60"));
    assert_eq!(got.result.refresh, RefreshDisposition::Refreshed);
}

#[test]
fn someone_elses_numbers_are_dropped_at_every_boundary() {
    let m = Machine::new("identity");
    let old = record(vec![weekly("54", at(-900.0), SOURCE)], vec![]);
    m.publish(&m.own(), &old);
    let ask = |policy: &RefreshPolicy, check: &dyn Fn() -> bool, got: Collected| {
        refresh(
            &m.own(),
            &[],
            &seat(),
            PRODUCT,
            policy,
            &NOW_CLOCK,
            check,
            || got,
        )
        .unwrap()
    };
    let other = SeatKey::parse("anthropic/s-0000000000000000").unwrap();
    let calls = AtomicU64::new(0);
    let changes_at = |n: u64| {
        calls.store(0, Ordering::SeqCst);
        let calls = &calls;
        move || calls.fetch_add(1, Ordering::SeqCst) < n
    };
    let mut named_other = measured(&NOW_CLOCK, "5");
    named_other.seat_key = Some(other.clone());
    let mut unnamed = measured(&NOW_CLOCK, "5");
    unnamed.seat_key = None;
    let cases: [(Box<dyn Fn() -> bool>, Collected); 4] = [
        (Box::new(|| true), named_other),
        (Box::new(|| true), unnamed),
        // it changed while the source answered, and while the record was written
        (Box::new(changes_at(0)), measured(&NOW_CLOCK, "5")),
        (Box::new(|| true), measured(&NOW_CLOCK, "5")),
    ];
    let last = cases.len() - 1;
    for (i, (check, got)) in cases.into_iter().enumerate() {
        m.publish(&m.own(), &old);
        let commit_check = changes_at(1);
        let check: &dyn Fn() -> bool = if i == last { &commit_check } else { &*check };
        let got = ask(&m.policy(), check, got);
        assert_eq!(got.result.refresh, RefreshDisposition::Failed, "case {i}");
        assert_eq!(got.degraded, Some(Degraded::IdentityChanged), "case {i}");
        assert_eq!(used(&got.result), "54", "case {i}");
        let check = &got.result.checks[0];
        assert_eq!(check.failure_stage.as_deref(), Some("identity"));
        let kept = read_record(&m.own(), &seat(), PRODUCT).unwrap();
        assert_eq!(kept.windows, old.windows, "case {i}");
        assert_eq!(read_record(&m.own(), &other, PRODUCT), None);
    }
}

#[test]
fn a_store_or_a_lock_that_cannot_be_used_costs_sharing_not_the_answer() {
    let m = Machine::new("degraded");
    fs::write(m.own(), "a file where the root should be").unwrap();
    let got = m.refresh(&m.policy(), &NOW_CLOCK, || measured(&NOW_CLOCK, "60"));
    assert_eq!(got.result.refresh, RefreshDisposition::Refreshed);
    assert_eq!(got.degraded, Some(Degraded::StoreUnavailable));
    assert_eq!(used(&got.result), "60");
    fs::remove_file(m.own()).unwrap();
    let policy = RefreshPolicy {
        lock_root: Some(m.dir.path().join("no-such-folder")),
        ..m.policy()
    };
    let got = m.refresh(&policy, &NOW_CLOCK, || measured(&NOW_CLOCK, "60"));
    assert_eq!(got.degraded, Some(Degraded::LockUnavailable));
    assert_eq!(used(&got.result), "60");
}

#[test]
fn an_entry_against_the_contract_spoils_its_attempt_only() {
    let m = Machine::new("invalid");
    m.publish(
        &m.own(),
        &record(vec![weekly("54", at(-900.0), SOURCE)], vec![]),
    );
    let got = m.refresh(&m.policy(), &NOW_CLOCK, || {
        let mut c = measured(&NOW_CLOCK, "60");
        c.windows[0].scope = "ann@example.com".into();
        c
    });
    assert_eq!(got.result.checks[0].outcome, CheckOutcome::InvalidResponse);
    assert_eq!(used(&got.result), "54");
    let path = record_path(&m.own(), &seat(), PRODUCT).unwrap();
    assert!(!fs::read_to_string(path).unwrap().contains("ann"));
}

#[test]
fn a_removed_program_is_not_brought_back() {
    let m = Machine::new("removed");
    m.publish(
        &m.peer(),
        &record(vec![weekly("54", at(-900.0), SOURCE)], vec![]),
    );
    m.refresh(&m.policy(), &NOW_CLOCK, || measured(&NOW_CLOCK, "60"));
    fs::remove_dir_all(m.peer()).unwrap();
    let clock = FakeClock::new(NOW + 600.0);
    let got = m.refresh(&m.policy(), &*clock, || measured(&*clock, "61"));
    assert_eq!(used(&got.result), "61");
    assert!(!m.peer().exists());
}

#[test]
fn a_local_identity_reads_no_peer() {
    let m = Machine::new("local");
    let key = local_seat_key("machine-example", "google", "antigravity", "default").unwrap();
    let mut r = RecordV2::new(key.clone(), "antigravity");
    r.windows = vec![weekly("54", at(-10.0), "antigravity_cli")];
    m.publish(&m.peer(), &r);
    let roots = |owner| Roots {
        owner,
        peers: vec![m.peer()],
    };
    let got = peek(&roots(Some(m.own())), &key, "antigravity", at(0.0), 300);
    assert!(got.snapshot.is_none());
    let got = peek(&roots(Some(m.peer())), &key, "antigravity", at(0.0), 300);
    assert!(got.snapshot.is_some() && got.withhold_automation);
}

#[test]
fn nothing_private_is_in_any_file() {
    let m = Machine::new("files");
    m.refresh(&m.policy(), &NOW_CLOCK, || measured(&NOW_CLOCK, "60"));
    let mut files = Vec::new();
    fn walk(dir: &Path, out: &mut Vec<PathBuf>) {
        for e in fs::read_dir(dir).unwrap().flatten() {
            if e.path().is_dir() {
                walk(&e.path(), out);
            } else {
                out.push(e.path());
            }
        }
    }
    walk(m.dir.path(), &mut files);
    let private = m.dir.path().display().to_string();
    let mut records = 0;
    for f in files {
        assert_eq!(fs::metadata(&f).unwrap().mode() & 0o777, 0o600, "{f:?}");
        let text = fs::read_to_string(&f).unwrap();
        assert!(!text.contains(&private) && !text.contains('@') && !text.contains("/Users"));
        if f.extension().is_some_and(|x| x == "lock") {
            assert!(text.is_empty(), "a lock holds no data");
        } else {
            let v: Value = serde_json::from_str(&text).unwrap();
            assert_eq!(v["seatKey"], seat().as_str());
            records += 1;
        }
    }
    assert_eq!(records, 1);
}
