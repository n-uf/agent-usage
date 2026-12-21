//! The driver against fakes: the model's reader state machine fed events, its I/O actions
//! performed on a fake transport, a fake `claude` and a real cache folder.

mod common;

use agent_usage_collect::cache::Cache;
use agent_usage_collect::cli::AskConfig;
use agent_usage_collect::client::{ClaudeClient, ClientConfig};
use agent_usage_collect::credentials::SignIn;
use agent_usage_collect::transport::TransportError;
use agent_usage_collect::{CacheLink, Driver, DriverConfig};
use agent_usage_model::model::Seat;
use agent_usage_model::reader::{Action, Event, FetchState, ReaderMachine, Timing};
use common::{fake_claude, FakeClock, FakeCredentials, FakeTransport, TempDir, NOW, PROFILE_BODY};
use std::sync::atomic::Ordering;
use std::sync::Arc;

struct Rig {
    driver: Driver,
    transport: FakeTransport,
    creds: Arc<FakeCredentials>,
    clock: Arc<FakeClock>,
    profile_dir: TempDir,
}

fn seat() -> Seat {
    Seat::claude(
        "acct-1",
        Some("org-1".into()),
        Some("ann@example.com".into()),
    )
}

fn rig_with(
    transport: FakeTransport,
    clock: Arc<FakeClock>,
    cache: Option<CacheLink>,
    use_cli: Option<&str>,
) -> Rig {
    let profile_dir = TempDir::new("driver-profile");
    let creds = FakeCredentials::token("sk-sample-token-not-real");
    let client = ClaudeClient::new(Box::new(transport.clone()), ClientConfig::default())
        .with_clock(clock.clone());
    let cli = use_cli.map(|mode| {
        std::fs::write(profile_dir.path().join("mode"), mode).unwrap();
        let mut c = AskConfig::new(fake_claude());
        c.config_dir = Some(profile_dir.path().to_path_buf());
        c.timeout = std::time::Duration::from_secs(5);
        c.grace = std::time::Duration::from_millis(200);
        c.base_environment = Some(Default::default());
        c
    });
    let machine = ReaderMachine::new(Timing::new(300.0, "Anthropic"), Some(seat()), NOW);
    let driver = Driver::new(
        machine,
        client,
        creds.boxed(),
        DriverConfig {
            clock: clock.clone(),
            cli,
            cache,
        },
    );
    Rig {
        driver,
        transport,
        creds,
        clock,
        profile_dir,
    }
}

fn rig(transport: FakeTransport, use_cli: Option<&str>) -> Rig {
    rig_with(transport, FakeClock::new(NOW), None, use_cli)
}

fn runs(r: &Rig) -> usize {
    std::fs::read_to_string(r.profile_dir.path().join("runs.txt"))
        .map(|t| t.lines().count())
        .unwrap_or(0)
}

#[test]
fn a_first_tick_reads_the_sign_in_the_account_and_the_numbers() {
    let mut r = rig(FakeTransport::new(), None);
    let actions = r.driver.tick(None, true);
    let m = r.driver.machine();
    assert_eq!(m.state, FetchState::Ok);
    assert_eq!(m.usage.as_ref().unwrap().five_hour, Some(41.0));
    assert_eq!(m.numbers_owner.as_deref(), Some("ann@example.com"));
    assert_eq!(m.numbers_account.as_deref(), Some("acct-1"));
    assert_eq!(r.creds.reads.load(Ordering::SeqCst), 1);
    assert_eq!(r.transport.count("profile"), 1);
    assert_eq!(r.transport.count("usage"), 1);
    // the host gets what is its own, in order: the alerts for the numbers, the save
    assert!(actions
        .iter()
        .any(|a| matches!(a, Action::NumbersTaken { .. })));
    assert!(matches!(actions.last(), Some(Action::Save)));
    assert!(!actions.iter().any(|a| matches!(
        a,
        Action::ReadSignIn { .. } | Action::FetchUsage(_) | Action::LookUp(_) | Action::KeepSignIn
    )));
}

#[test]
fn the_kept_sign_in_is_read_once_and_the_next_tick_only_fetches() {
    let mut r = rig(FakeTransport::new(), None);
    r.driver.tick(None, true);
    r.clock.advance(301.0);
    r.driver.tick(None, true);
    assert_eq!(r.creds.reads.load(Ordering::SeqCst), 1);
    assert_eq!(r.transport.count("usage"), 2);
    assert_eq!(r.transport.count("profile"), 1); // the account is looked up once per token
                                                 // both requests carried the token as the bearer
    let seen = r.transport.seen.lock().unwrap();
    assert!(seen
        .iter()
        .all(|s| s.bearer.as_deref() == Some("sk-sample-token-not-real")));
}

#[test]
fn the_token_is_nowhere_in_what_the_machine_or_the_actions_show() {
    let mut r = rig(FakeTransport::new(), None);
    let actions = r.driver.tick(None, true);
    let shown = format!("{actions:?} {:?}", r.driver.machine());
    assert!(!shown.contains("sk-sample"));
}

#[test]
fn a_busy_answer_backs_off_as_the_machine_says() {
    let t = FakeTransport::new();
    t.reply("usage", 429, "{}");
    let mut r = rig(t, None);
    r.driver.tick(None, true);
    let m = r.driver.machine();
    assert_eq!(m.state, FetchState::RateLimited);
    assert_eq!(m.backoff, 120.0);
    assert_eq!(m.next_fetch, NOW + 300.0 + 120.0);
}

#[test]
fn a_busy_answer_asks_claude_code_at_once_and_its_numbers_stand() {
    let t = FakeTransport::new();
    t.reply("usage", 429, "{}");
    let mut r = rig(t, Some("ok"));
    r.driver.tick(None, true);
    let m = r.driver.machine();
    assert_eq!(m.state, FetchState::Ok);
    let u = m.usage.as_ref().unwrap();
    assert_eq!(u.source, "Claude Code");
    assert_eq!(u.five_hour, Some(33.0));
    assert_eq!(m.backoff, 0.0);
    assert_eq!(runs(&r), 1);
}

#[test]
fn when_claude_code_gives_nothing_either_the_direct_failure_stands() {
    let t = FakeTransport::new();
    t.reply("usage", 429, "{}");
    let mut r = rig(t, Some("error"));
    r.driver.tick(None, true);
    assert_eq!(r.driver.machine().state, FetchState::RateLimited);
    assert_eq!(runs(&r), 1); // asked once, never again for the failure of the ask
}

#[test]
fn a_server_error_without_a_fallback_is_an_http_failure() {
    let t = FakeTransport::new();
    t.reply("usage", 503, "");
    let mut r = rig(t, None);
    r.driver.tick(None, true);
    assert_eq!(
        r.driver.machine().state,
        FetchState::Failed("HTTP 503".into())
    );
}

#[test]
fn a_rejected_sign_in_is_expired_and_never_asks_claude_code() {
    for code in [401, 403] {
        let t = FakeTransport::new();
        t.reply("usage", code, "{}");
        let mut r = rig(t, Some("ok"));
        let actions = r.driver.tick(None, true);
        assert_eq!(r.driver.machine().state, FetchState::Expired);
        assert!(r.driver.machine().login_rejected);
        assert!(actions.iter().any(|a| matches!(a, Action::ConsiderRenew)));
        assert_eq!(runs(&r), 0, "{code}");
    }
}

#[test]
fn offline_is_failed_offline_and_never_asks_claude_code() {
    let t = FakeTransport::new();
    t.fail("usage", TransportError::Offline);
    let mut r = rig(t, Some("ok"));
    r.driver.tick(None, true);
    assert_eq!(
        r.driver.machine().state,
        FetchState::Failed("offline".into())
    );
    assert_eq!(runs(&r), 0);
}

#[test]
fn a_garbage_200_asks_claude_code_and_with_none_is_an_unexpected_reply() {
    let t = FakeTransport::new();
    t.reply("usage", 200, "<html>");
    let mut r = rig(t, None);
    r.driver.tick(None, true);
    assert_eq!(
        r.driver.machine().state,
        FetchState::Failed("unexpected reply".into())
    );
}

#[test]
fn no_sign_in_and_a_refused_one_are_told_apart_and_nothing_is_asked() {
    for (answer, state) in [
        (SignIn::NotFound, FetchState::NoLogin),
        (SignIn::Denied, FetchState::Denied),
        (SignIn::Unreadable, FetchState::Unreadable),
    ] {
        let mut r = rig(FakeTransport::new(), None);
        *r.creds.answer.lock().unwrap() = Some(answer);
        r.driver.tick(None, true);
        assert_eq!(r.driver.machine().state, state);
        assert_eq!(r.transport.count("usage"), 0);
    }
}

#[test]
fn another_accounts_profile_reply_is_not_the_folders() {
    let t = FakeTransport::new();
    t.reply(
        "profile",
        200,
        &PROFILE_BODY.replace("ann@example.com", "main@example.com"),
    );
    let mut r = rig(t, None);
    r.driver.tick(None, true);
    // the numbers are read for the token's own account (the machine tells it from the linked seat)
    assert_eq!(
        r.driver.machine().numbers_owner.as_deref(),
        Some("main@example.com")
    );
    // and its plan facts were not used as the folder's
    assert!(r.driver.machine().plan_facts.is_none());
}

#[test]
fn a_failed_account_lookup_holds_the_first_reading() {
    let t = FakeTransport::new();
    t.reply("profile", 500, "");
    let mut r = rig(t, None);
    r.driver.tick(None, true);
    let m = r.driver.machine();
    assert!(
        m.held.is_some(),
        "a reading whose account is unknown is held"
    );
    assert!(m.usage.is_none());
}

#[test]
fn a_stale_answer_after_the_folder_moved_is_dropped() {
    let mut r = rig(FakeTransport::new(), None);
    r.driver.tick(None, true);
    let before = r.driver.machine().generation;
    let acts = r.driver.handle(Event::FolderMoved { now: NOW + 1.0 });
    assert_eq!(r.driver.machine().generation, before + 1);
    assert!(acts
        .iter()
        .all(|a| !matches!(a, Action::NumbersTaken { .. })));
    // the kept token went with ForgetSignIn: the next tick reads the sign-in again
    r.clock.advance(1.0);
    r.driver.tick(None, true);
    assert_eq!(r.creds.reads.load(Ordering::SeqCst), 2);
}

// -- the shared cache --------------------------------------------------------------------------

fn pair(use_cli: Option<&str>) -> (Rig, Rig, Cache, TempDir) {
    let dir = TempDir::new("driver-cache");
    let cache = Cache::open(dir.path()).unwrap();
    let clock = FakeClock::new(NOW);
    let link = || CacheLink::new(cache.clone());
    let a = rig_with(FakeTransport::new(), clock.clone(), Some(link()), use_cli);
    let b = rig_with(FakeTransport::new(), clock, Some(link()), use_cli);
    (a, b, cache, dir)
}

#[test]
fn two_readers_of_one_seat_ask_the_endpoint_once() {
    let (mut a, mut b, cache, _d) = pair(None);
    a.driver.tick(None, true);
    b.driver.tick(None, true);
    assert_eq!(a.transport.count("usage"), 1);
    assert_eq!(b.transport.count("usage"), 0);
    // b has the numbers, read for its own token's account
    let m = b.driver.machine();
    assert_eq!(m.usage.as_ref().unwrap().five_hour, Some(41.0));
    assert_eq!(m.state, FetchState::Ok);
    assert_eq!(m.numbers_owner.as_deref(), Some("ann@example.com"));
    // and the file holds the seat's numbers, no token
    let e = cache.read("acct-1/org-1", NOW).unwrap();
    assert_eq!(e.record.numbers_account.as_deref(), Some("acct-1"));
    let text = std::fs::read_to_string(cache.path("acct-1/org-1").unwrap()).unwrap();
    assert!(!text.contains("sk-sample"));
}

#[test]
fn an_old_entry_is_read_again_and_a_refresh_asked_for_skips_a_young_one() {
    let (mut a, mut b, _c, _d) = pair(None);
    a.driver.tick(None, true);
    a.clock.advance(10.0);
    b.driver.handle(Event::RefreshRequested);
    b.driver.tick(None, true);
    assert_eq!(
        b.transport.count("usage"),
        1,
        "a refresh asked for reads at once"
    );
    a.clock.advance(300.0); // (one clock for both) far past a minute and past the interval
    a.driver.tick(None, true);
    assert_eq!(a.transport.count("usage"), 2);
}

#[test]
fn the_process_that_falls_back_shares_claude_codes_numbers() {
    let (mut a, mut b, cache, _d) = pair(Some("ok"));
    a.transport.reply("usage", 429, "{}");
    a.driver.tick(None, true);
    assert_eq!(
        a.driver.machine().usage.as_ref().unwrap().source,
        "Claude Code"
    );
    let e = cache.read("acct-1/org-1", NOW).unwrap();
    assert!(e.is_ok());
    assert_eq!(e.usage().unwrap().five_hour, Some(33.0));
    b.driver.tick(None, true);
    assert_eq!(b.transport.count("usage"), 0);
    assert_eq!(runs(&b), 0);
    assert_eq!(
        b.driver.machine().usage.as_ref().unwrap().five_hour,
        Some(33.0)
    );
}

#[test]
fn a_failure_is_shared_and_the_others_do_not_ask_claude_code_again() {
    let (mut a, mut b, cache, _d) = pair(Some("error"));
    a.transport.reply("usage", 500, "");
    a.driver.tick(None, true);
    assert_eq!(
        a.driver.machine().state,
        FetchState::Failed("HTTP 500".into())
    );
    assert_eq!(runs(&a), 1);
    let e = cache.read("acct-1/org-1", NOW).unwrap();
    assert_eq!(e.record.state, "failed(\"HTTP 500\")");
    b.driver.tick(None, true);
    assert_eq!(b.transport.count("usage"), 0);
    assert_eq!(
        runs(&b),
        0,
        "the one that wrote the failure already asked Claude Code"
    );
    assert_eq!(
        b.driver.machine().state,
        FetchState::Failed("HTTP 500".into())
    );
}

#[test]
fn a_busy_answer_is_shared_with_its_backoff() {
    let (mut a, mut b, cache, _d) = pair(None);
    a.transport.reply("usage", 429, "{}");
    a.driver.tick(None, true);
    let e = cache.read("acct-1/org-1", NOW).unwrap();
    assert_eq!(e.record.state, "rateLimited");
    assert_eq!(e.record.next_try, Some(NOW + 420.0));
    // b, a minute later, honours it instead of asking
    b.clock.advance(60.0);
    b.driver.tick(None, true);
    assert_eq!(b.transport.count("usage"), 0);
    assert_eq!(b.driver.machine().state, FetchState::RateLimited);
}

#[test]
fn a_rejected_sign_in_is_one_readers_own_and_never_shared() {
    let (mut a, mut b, cache, _d) = pair(None);
    a.transport.reply("usage", 401, "{}");
    a.driver.tick(None, true);
    assert!(cache.read("acct-1/org-1", NOW).is_none());
    b.driver.tick(None, true);
    assert_eq!(b.driver.machine().state, FetchState::Ok);
}

// -- the cache is the seat's, never the profile's ------------------------------------------------

fn acct2_profile() -> String {
    PROFILE_BODY
        .replace("acct-1", "acct-2")
        .replace("org-1", "org-2")
        .replace("ann@example.com", "main@example.com")
}

const USAGE_77: &str = r#"{"five_hour": {"utilization": 77, "resets_at": "2027-01-15T10:00:00Z"}}"#;

fn entries(cache: &Cache) -> Vec<String> {
    let mut names: Vec<String> = std::fs::read_dir(cache.dir())
        .unwrap()
        .map(|e| e.unwrap().file_name().into_string().unwrap())
        .filter(|n| n.ends_with(".json"))
        .collect();
    names.sort();
    names
}

#[test]
fn another_account_never_gets_the_numbers_of_the_one_before_it() {
    let dir = TempDir::new("driver-seats");
    let cache = Cache::open(dir.path()).unwrap();
    let clock = FakeClock::new(NOW);
    let link = || Some(CacheLink::new(cache.clone()));
    let mut a = rig_with(FakeTransport::new(), clock.clone(), link(), None);
    a.driver.tick(None, true);
    assert_eq!(entries(&cache), vec!["acct-1%2forg-1.json".to_string()]);

    // another process, its profile signed in to another account, at the same moment
    let t = FakeTransport::new();
    t.reply("profile", 200, &acct2_profile());
    t.reply("usage", 200, USAGE_77);
    let mut b = rig_with(t, clock.clone(), link(), None);
    b.driver.tick(None, true);
    assert_eq!(
        b.transport.count("usage"),
        1,
        "its own request, not a shared one"
    );
    assert_eq!(
        b.driver.machine().usage.as_ref().unwrap().five_hour,
        Some(77.0)
    );
    assert_eq!(
        entries(&cache),
        vec![
            "acct-1%2forg-1.json".to_string(),
            "acct-2%2forg-2.json".to_string()
        ]
    );
    let e = cache.read("acct-2/org-2", NOW).unwrap();
    assert_eq!(e.record.numbers_account.as_deref(), Some("acct-2"));
    assert_eq!(e.record.numbers_organization.as_deref(), Some("org-2"));
    assert_eq!(e.usage().unwrap().five_hour, Some(77.0));
    // the first seat's entry is untouched
    assert_eq!(
        cache
            .read("acct-1/org-1", NOW)
            .unwrap()
            .usage()
            .unwrap()
            .five_hour,
        Some(41.0)
    );
}

#[test]
fn one_profile_that_switches_account_is_not_shown_the_old_accounts_numbers() {
    let dir = TempDir::new("driver-switch");
    let cache = Cache::open(dir.path()).unwrap();
    let mut a = rig_with(
        FakeTransport::new(),
        FakeClock::new(NOW),
        Some(CacheLink::new(cache.clone())),
        None,
    );
    a.driver.tick(None, true);
    assert_eq!(
        a.driver.machine().usage.as_ref().unwrap().five_hour,
        Some(41.0)
    );

    // the folder signs in to another account: a new token, another profile, other numbers
    a.driver.handle(Event::FolderMoved { now: NOW + 1.0 });
    *a.creds.answer.lock().unwrap() = Some(SignIn::Token(agent_usage_collect::TokenSignIn::new(
        "sk-other-sample-not-real",
    )));
    a.transport.reply("profile", 200, &acct2_profile());
    a.transport.reply("usage", 200, USAGE_77);
    a.clock.advance(2.0); // (the old entry is two seconds old: young enough to be served)
    a.driver.tick(None, true);
    assert_eq!(a.transport.count("usage"), 2, "asked for the new account");
    let m = a.driver.machine();
    assert_eq!(m.usage.as_ref().unwrap().five_hour, Some(77.0));
    assert_eq!(m.numbers_account.as_deref(), Some("acct-2"));
    assert_eq!(
        cache
            .read("acct-2/org-2", NOW + 3.0)
            .unwrap()
            .usage()
            .unwrap()
            .five_hour,
        Some(77.0)
    );
}

#[test]
fn an_entry_filed_under_the_seat_but_naming_another_account_is_not_served() {
    let dir = TempDir::new("driver-misfiled");
    let cache = Cache::open(dir.path()).unwrap();
    // a young, good entry in acct-2's place that says it is acct-1's
    let mut u = agent_usage_model::model::Usage::empty(NOW, "Anthropic");
    u.five_hour = Some(41.0);
    let mut e = agent_usage_collect::file::Entry::new("acct-2/org-2", "ok", Some(&u), NOW);
    e.record.numbers_account = Some("acct-1".into());
    e.record.numbers_organization = Some("org-1".into());
    cache.write(&e).unwrap();
    let t = FakeTransport::new();
    t.reply("profile", 200, &acct2_profile());
    t.reply("usage", 200, USAGE_77);
    let mut b = rig_with(
        t,
        FakeClock::new(NOW),
        Some(CacheLink::new(cache.clone())),
        None,
    );
    b.driver.tick(None, true);
    assert_eq!(b.transport.count("usage"), 1);
    assert_eq!(
        b.driver.machine().usage.as_ref().unwrap().five_hour,
        Some(77.0)
    );
}

#[test]
fn no_seat_known_means_no_cache_and_a_held_reading_is_never_written() {
    let dir = TempDir::new("driver-held");
    let cache = Cache::open(dir.path()).unwrap();
    let t = FakeTransport::new();
    t.reply("profile", 500, "");
    let mut r = rig_with(
        t,
        FakeClock::new(NOW),
        Some(CacheLink::new(cache.clone())),
        None,
    );
    r.driver.tick(None, true);
    assert!(
        r.driver.machine().held.is_some(),
        "held until its account is known"
    );
    assert_eq!(r.transport.count("usage"), 1, "the numbers are still read");
    assert!(
        entries(&cache).is_empty(),
        "nothing was written: {:?}",
        entries(&cache)
    );
}

#[test]
fn the_account_is_looked_up_before_the_usage_is_read() {
    let mut r = rig(FakeTransport::new(), None);
    r.driver.tick(None, true);
    let order: Vec<String> = r
        .transport
        .seen
        .lock()
        .unwrap()
        .iter()
        .map(|s| s.url.rsplit('/').next().unwrap().to_string())
        .collect();
    assert_eq!(order, vec!["profile", "usage"]);
}

#[test]
fn a_seat_whose_lock_is_held_elsewhere_is_waited_for_not_asked_twice() {
    let dir = TempDir::new("driver-busy");
    let cache = Cache::open(dir.path()).unwrap();
    // another process is reading this seat for the whole wait
    let _held = cache
        .lock("acct-1/org-1", std::time::Duration::from_secs(1))
        .unwrap();
    let mut link = CacheLink::new(cache.clone());
    link.policy.lock_wait = std::time::Duration::from_millis(100);
    let mut r = rig_with(
        FakeTransport::new(),
        FakeClock::new(NOW),
        Some(link),
        Some("ok"),
    );
    r.driver.tick(None, true);
    assert_eq!(r.transport.count("usage"), 0, "no request of its own");
    assert_eq!(runs(&r), 0, "and Claude Code is not asked either");
    assert_eq!(
        r.driver.machine().state,
        FetchState::Failed(agent_usage_collect::driver::BUSY_ELSEWHERE.into())
    );
    assert!(entries(&cache).is_empty());
}

#[test]
fn an_entry_older_than_the_readers_own_numbers_is_not_served() {
    let dir = TempDir::new("driver-older");
    let cache = Cache::open(dir.path()).unwrap();
    let mut link = CacheLink::new(cache.clone());
    link.policy.max_age = 100_000.0; // age alone would serve anything
    link.policy.attempt_gap = 0.0;
    let mut a = rig_with(FakeTransport::new(), FakeClock::new(NOW), Some(link), None);
    a.driver.tick(None, true); // its own numbers, read at NOW (and written at NOW)
    let entry_at = |at: f64, five: f64| {
        let mut u = agent_usage_model::model::Usage::empty(at, "Anthropic");
        u.five_hour = Some(five);
        let mut e = agent_usage_collect::file::Entry::new("acct-1/org-1", "ok", Some(&u), at);
        e.record.numbers_account = Some("acct-1".into());
        e.record.numbers_organization = Some("org-1".into());
        e
    };
    // another process wrote numbers older than ours (a slower one, a clock behind): not taken back
    cache.write(&entry_at(NOW - 30.0, 5.0)).unwrap();
    a.clock.advance(301.0);
    a.driver.tick(None, true);
    assert_eq!(
        a.transport.count("usage"),
        2,
        "read again, not served the older numbers"
    );
    assert_eq!(
        a.driver.machine().usage.as_ref().unwrap().five_hour,
        Some(41.0)
    );
    // numbers newer than ours are served
    cache.write(&entry_at(NOW + 400.0, 9.0)).unwrap();
    a.clock.advance(301.0);
    a.driver.tick(None, true);
    assert_eq!(a.transport.count("usage"), 2);
    assert_eq!(
        a.driver.machine().usage.as_ref().unwrap().five_hour,
        Some(9.0)
    );
}

#[test]
fn a_busy_or_failed_read_keeps_the_numbers_and_the_time_of_the_entry_before_it() {
    let (mut a, _b, cache, _d) = pair(None);
    a.driver.tick(None, true);
    a.clock.advance(70.0);
    a.transport.reply("usage", 500, "");
    a.driver.handle(Event::RefreshRequested);
    a.driver.tick(None, true);
    let e = cache.read("acct-1/org-1", NOW + 70.0).unwrap();
    assert_eq!(e.record.state, "failed(\"HTTP 500\")");
    assert_eq!(
        e.record.five_hour,
        Some(41.0),
        "the last good numbers stay in the file"
    );
    assert_eq!(e.record.updated_at, Some(NOW), "with when they were read");
    assert_eq!(e.written_at, NOW + 70.0);
}
