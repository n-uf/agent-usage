//! The reader state machine and the plan facts: a port of the reader checks of cl_audit
//! (`Checks/reader/main.swift`, sections 9 "the reader as a state machine" and "no plan"), as far
//! as they are about `ReaderMachine` and the parsers. Each `check!` is one Swift `check(...)`,
//! with the same sample data (zero-pattern ids, example.com addresses) and the same words.
//!
//! What was not ported, and why, is listed in `docs/model.md` ("The reader port").

// (`== []` reads as the Swift checks do: "these actions, none")
#![allow(clippy::comparison_to_empty)]

use agent_usage_model::claude::plan::{PlanFacts, PlanVerdict};
use agent_usage_model::claude::reader::{
    carry_credits, Action, Belongs, Clue, Event, Failure, FetchState, ReaderMachine, Request,
    SignInRead, Timing,
};
use agent_usage_model::claude::usage::claude_code_output_said_no_limits;
use agent_usage_model::model::{Credits, ScopedLimit, Seat, Source, Usage};
use agent_usage_model::time::{parse_iso, Epoch, DISTANT_PAST};
use serde_json::{json, Value};

macro_rules! check {
    ($cond:expr, $what:expr) => {
        assert!($cond, "{}", $what)
    };
}

const T0: Epoch = 1_800_000_000.0;

fn at(seconds: f64) -> Epoch {
    T0 + seconds
}

fn uuid(n: u32) -> String {
    format!("00000000-0000-4000-8000-{n:012}")
}

fn mo() -> Seat {
    Seat::claude(uuid(61), Some(uuid(71)), Some("mo@example.com".into()))
}

fn pat() -> Seat {
    Seat::claude(uuid(62), Some(uuid(71)), Some("pat@example.com".into()))
}

fn machine_for(linked: Option<Seat>) -> ReaderMachine {
    ReaderMachine::new(Timing::new(300.0, Source::Endpoint), linked, T0)
}

fn machine() -> ReaderMachine {
    machine_for(Some(mo()))
}

/// A reading: the five-hour limit resets an hour after it was read, the week a day after.
fn reading(
    five: Option<f64>,
    week: Option<f64>,
    read_at: Epoch,
    resets: Option<Epoch>,
    source: Source,
) -> Usage {
    let mut u = Usage::empty(read_at, source);
    u.five_hour = five;
    u.five_hour_resets = five.map(|_| resets.unwrap_or(read_at + 3600.0));
    u.weekly = week;
    u.weekly_resets = week.map(|_| resets.unwrap_or(read_at + 86400.0));
    u
}

/// The endpoint's reading with only the week.
fn wk(week: f64, read_at: Epoch) -> Usage {
    reading(None, Some(week), read_at, None, Source::Endpoint)
}

fn wk_from(week: f64, read_at: Epoch, source: Source) -> Usage {
    reading(None, Some(week), read_at, None, source)
}

fn line(week: f64, read_at: Epoch) -> Usage {
    wk_from(week, read_at, Source::Other("line".into()))
}

fn credits(used: i128, scale: u32, cap: i128) -> Credits {
    Credits {
        enabled: true,
        used: agent_usage_model::decimal::Decimal::new(used, scale),
        cap: agent_usage_model::decimal::Decimal::new(cap, 0),
        currency: Some("USD".into()),
        out: false,
        spent_at: None,
    }
}

fn tick(m: &mut ReaderMachine, now: Epoch) -> Vec<Action> {
    tick_line(m, now, None)
}

fn tick_line(m: &mut ReaderMachine, now: Epoch, status_line: Option<Usage>) -> Vec<Action> {
    m.handle(Event::Tick {
        now,
        status_line,
        folder_there: true,
    })
}

fn req(key: &str, generation: u32, asked: Epoch) -> Request {
    Request {
        key: key.into(),
        generation,
        asked,
    }
}

fn token() -> SignInRead {
    SignInRead::Token {
        key: "k1".into(),
        expires_at: Some(at(8.0 * 3600.0)),
        plan: Some("max".into()),
    }
}

fn token_key(key: &str, expires_at: Option<Epoch>) -> SignInRead {
    SignInRead::Token {
        key: key.into(),
        expires_at,
        plan: None,
    }
}

fn sign_in(m: &mut ReaderMachine, read: SignInRead, generation: u32, now: Epoch) -> Vec<Action> {
    m.handle(Event::SignInRead {
        read,
        generation,
        now,
    })
}

fn answer(
    m: &mut ReaderMachine,
    usage: Option<Usage>,
    key: Option<&str>,
    asked: Epoch,
    generation: u32,
    now: Epoch,
) -> Vec<Action> {
    m.handle(Event::UsageAnswer {
        usage,
        key: key.map(str::to_string),
        asked,
        generation,
        now,
    })
}

fn failed_with(
    m: &mut ReaderMachine,
    failure: Failure,
    asked: Epoch,
    generation: u32,
    now: Epoch,
    key: Option<&str>,
) -> Vec<Action> {
    m.handle(Event::UsageFailed {
        failure,
        asked,
        generation,
        now,
        key: key.map(str::to_string),
    })
}

fn failed(
    m: &mut ReaderMachine,
    failure: Failure,
    asked: Epoch,
    generation: u32,
    now: Epoch,
) -> Vec<Action> {
    failed_with(m, failure, asked, generation, now, None)
}

#[allow(clippy::too_many_arguments)]
fn lookup(
    m: &mut ReaderMachine,
    email: Option<&str>,
    key: &str,
    asked: Epoch,
    generation: u32,
    expected: Option<&str>,
    now: Epoch,
) -> Vec<Action> {
    m.handle(Event::LookupAnswer {
        email: email.map(str::to_string),
        key: key.into(),
        asked,
        generation,
        expected: expected.map(str::to_string),
        now,
        account: None,
        organization: None,
    })
}

fn found(
    m: &mut ReaderMachine,
    email: &str,
    key: &str,
    expected: Option<&str>,
    now: Epoch,
    account: Option<&str>,
    organization: Option<&str>,
) -> Vec<Action> {
    m.handle(Event::AccountFound {
        email: email.into(),
        key: key.into(),
        expected: expected.map(str::to_string),
        now,
        account: account.map(str::to_string),
        organization: organization.map(str::to_string),
    })
}

fn folder_looked(
    m: &mut ReaderMachine,
    changed: bool,
    seen: Option<Seat>,
    now: Epoch,
) -> Vec<Action> {
    m.handle(Event::FolderLooked { changed, seen, now })
}

fn is_numbers_taken(a: &Action) -> bool {
    matches!(a, Action::NumbersTaken { .. })
}

fn is_fetch(a: &Action) -> bool {
    matches!(a, Action::FetchUsage(_))
}

fn is_read_sign_in(a: &Action) -> bool {
    matches!(a, Action::ReadSignIn { .. })
}

fn is_look_up_plan(a: &Action) -> bool {
    matches!(a, Action::LookUpPlan(_))
}

fn is_look_up(a: &Action) -> bool {
    matches!(a, Action::LookUp(_))
}

fn is_began(a: &Action) -> bool {
    matches!(a, Action::NoPlanBegan { .. })
}

fn has(actions: &[Action], f: fn(&Action) -> bool) -> bool {
    actions.iter().any(f)
}

fn read_sign_in(generation: u32) -> Action {
    Action::ReadSignIn { generation }
}

fn asks_claude(actions: &[Action]) -> bool {
    actions
        .iter()
        .any(|a| matches!(a, Action::AskThroughClaude(_)))
}

/// A direct read's failure, and, when the machine asks Claude Code about it, that ask failing
/// too: the failure as it applies when the second channel has nothing either.
fn fail_both(m: &mut ReaderMachine, f: Failure, asked: Epoch, now: Epoch) {
    let generation = m.generation();
    if asks_claude(&failed(m, f, asked, generation, now)) {
        let generation = m.generation();
        failed(
            m,
            Failure::Network("Claude Code gave no numbers".into()),
            asked,
            generation,
            now,
        );
    }
}

fn week_of(m: &ReaderMachine) -> Option<f64> {
    m.usage().and_then(|u| u.weekly)
}

// -- the first read, held readings, the credits' time -----------------------------------------

#[test]
fn fetch_state_words_are_the_records() {
    check!(
        FetchState::Failed("HTTP 500".into()).word() == r#"failed("HTTP 500")"#
            && FetchState::RateLimited.word() == "rateLimited"
            && FetchState::NoLogin.word() == "noLogin"
            && FetchState::Ok.word() == "ok",
        "FetchState's descriptions are the record's words, unchanged"
    );
    check!(
        FetchState::NoPlan.word() == "noPlan",
        "FetchState.noPlan is written as noPlan"
    );
}

#[test]
fn a_first_read_holds_the_reading_until_its_account_is_known() {
    let mut m = machine();
    check!(
        tick(&mut m, T0) == [read_sign_in(0), Action::Save]
            && m.in_flight()
            && m.next_fetch() == at(300.0),
        "the first tick reads the sign-in; the next read in one interval"
    );
    check!(
        sign_in(&mut m, token(), 0, T0)
            == [
                Action::KeepSignIn,
                Action::LookUp(req("k1", 0, T0)),
                Action::FetchUsage(req("k1", 0, T0))
            ]
            && m.plan() == Some("max")
            && m.kept() == Some(&token()),
        "a token: kept (by its key), its account looked up, the usage asked"
    );
    check!(
        tick(&mut m, at(10.0)) == [Action::Save],
        "while a read is under way, a tick only saves"
    );
    // its answer comes back before its account: held, nothing shown
    check!(
        answer(&mut m, Some(wk(30.0, T0)), Some("k1"), T0, 0, T0) == [Action::Save]
            && m.held().map(|h| h.key.as_str()) == Some("k1")
            && m.usage().is_none()
            && *m.state() == FetchState::Ok
            && m.rewrite_due(),
        "a reading whose account isn't known yet is held, saved as a read"
    );
    let out = lookup(
        &mut m,
        Some("mo@example.com"),
        "k1",
        T0,
        0,
        Some("mo@example.com"),
        T0,
    );
    check!(
        m.held().is_none()
            && week_of(&m) == Some(30.0)
            && m.numbers_owner() == Some("mo@example.com")
            && matches!(out.first(), Some(Action::NumbersTaken { .. }))
            && out.last() == Some(&Action::Save),
        "its account back: the held reading taken (the app's alerts), then saved"
    );
    // the next read: the token is kept, no Keychain read, no second lookup
    let out = tick(&mut m, at(301.0));
    check!(
        out == [Action::FetchUsage(req("k1", 0, at(301.0))), Action::Save],
        format!("the next read asks with the kept sign-in, no lookup again: {out:?}")
    );
    m.handle(Event::Written {});
    check!(!m.rewrite_due(), "written: no rewrite due");
}

#[test]
fn the_credits_read_time_follows_the_reading_that_gave_them() {
    let mut cm = machine();
    tick(&mut cm, T0);
    sign_in(&mut cm, token(), 0, T0);
    let mut paid = wk(30.0, T0);
    paid.credits = Some(credits(64, 1, 10));
    answer(&mut cm, Some(paid), Some("k1"), T0, 0, T0);
    lookup(&mut cm, Some("mo@example.com"), "k1", T0, 0, None, T0);
    check!(
        cm.usage()
            .and_then(|u| u.credits.as_ref())
            .and_then(|c| c.used)
            == agent_usage_model::decimal::Decimal::new(64, 1)
            && cm.credits_at() == Some(T0),
        "an endpoint reading with credits: their time is the reading's"
    );
    let t1 = at(60.0);
    tick_line(&mut cm, t1, Some(wk_from(35.0, t1, Source::StatusLine)));
    check!(
        week_of(&cm) == Some(35.0)
            && cm
                .usage()
                .and_then(|u| u.credits.as_ref())
                .and_then(|c| c.used)
                == agent_usage_model::decimal::Decimal::new(64, 1)
            && cm.credits_at() == Some(T0),
        "a status line (fresh numbers): the credits carried on with their own, older time"
    );
    let t2 = at(301.0);
    tick(&mut cm, t2);
    answer(&mut cm, Some(wk(36.0, t2)), Some("k1"), t2, 0, t2);
    check!(
        week_of(&cm) == Some(36.0)
            && cm.usage().is_some_and(|u| u.credits.is_none())
            && cm.credits_at().is_none(),
        "an endpoint reading without credits: none, and no time"
    );
}

#[test]
fn no_sign_in_and_a_refused_read() {
    let mut none = machine();
    tick(&mut none, T0);
    check!(
        sign_in(&mut none, SignInRead::NotFound {}, 0, T0) == [Action::KeepSignIn, Action::Save]
            && *none.state() == FetchState::NoLogin
            && none.next_fetch() == at(60.0)
            && none.watches_sign_in(),
        "no sign-in: noLogin, again in a minute, the record watched"
    );
    let changed = |m: &mut ReaderMachine, s: f64| {
        m.handle(Event::SignInRecordChanged {
            now: at(s),
            floor: 30.0,
        })
    };
    check!(
        changed(&mut none, 10.0) == []
            && changed(&mut none, 31.0) == [Action::RecordChanged, Action::Tick]
            && none.force_login_read()
            && none.needs_sign_in_read(at(31.0)),
        "the record changed: read now, not more often than the floor"
    );
    let mut denied = machine();
    tick(&mut denied, T0);
    sign_in(&mut denied, SignInRead::Denied {}, 0, T0);
    check!(
        *denied.state() == FetchState::Denied
            && denied.next_fetch() == at(300.0)
            && !denied.watches_sign_in()
            && !denied.needs_sign_in_read(at(9.0 * 60.0))
            && denied.needs_sign_in_read(at(10.0 * 60.0)),
        "a refused read: denied, read again only every 10 minutes"
    );
}

// -- an expired sign-in, and Claude Code renewing its own ---------------------------------------

#[test]
fn an_expired_sign_in_is_read_again_after_ten_minutes_or_when_claude_code_renewed() {
    let mut exp = machine();
    tick(&mut exp, T0);
    check!(
        sign_in(&mut exp, token_key("k9", Some(at(-1.0))), 0, T0)
            == [Action::KeepSignIn, Action::Save, Action::ConsiderRenew]
            && *exp.state() == FetchState::Expired
            && !exp.in_flight(),
        "an expired token: expired, saved, a renewal considered"
    );
    check!(
        tick(&mut exp, at(301.0)) == [Action::Save, Action::ConsiderRenew, Action::Save]
            && *exp.state() == FetchState::Expired,
        "within 10 minutes: no Keychain read, still expired"
    );
    check!(
        tick(&mut exp, at(601.0)) == [read_sign_in(0), Action::Save],
        "10 minutes on: the sign-in read again"
    );

    // Claude Code renews its own sign-in: its status line written after the expired one was read
    // says it works, so the sign-in is read again at once (at most once a minute)
    let mut renewed = machine();
    tick(&mut renewed, T0);
    sign_in(&mut renewed, token_key("k9", Some(at(-1.0))), 0, T0);
    let early = tick_line(&mut renewed, at(30.0), Some(line(20.0, at(20.0))));
    check!(
        !early.contains(&read_sign_in(0)) && *renewed.state() == FetchState::Expired,
        "a status line within a minute of the read: not read again yet"
    );
    let later = tick_line(&mut renewed, at(90.0), Some(line(21.0, at(80.0))));
    check!(
        later.contains(&read_sign_in(0)),
        format!("a newer status line a minute on, the sign-in expired: read again now ({later:?})")
    );
    sign_in(
        &mut renewed,
        token_key("k10", Some(at(8.0 * 3600.0))),
        0,
        at(90.0),
    );
    check!(
        answer(
            &mut renewed,
            Some(wk(22.0, at(91.0))),
            Some("k10"),
            at(90.0),
            0,
            at(91.0)
        )
        .contains(&Action::Save)
            && *renewed.state() == FetchState::Ok,
        "the renewed sign-in reads: ok again"
    );

    // a line taken within that minute and no newer one after it: read again once the minute is up
    let mut lone = machine();
    tick(&mut lone, T0);
    sign_in(&mut lone, token_key("k9", Some(at(-1.0))), 0, T0);
    let lone_line = line(20.0, at(20.0));
    let lone_early = tick_line(&mut lone, at(30.0), Some(lone_line.clone()));
    let lone_on = tick_line(&mut lone, at(61.0), Some(lone_line.clone()));
    check!(
        !lone_early.contains(&read_sign_in(0)) && lone_on.contains(&read_sign_in(0)),
        format!("a status line within a minute of the read, none newer: read again once the minute is up ({lone_on:?})")
    );
    sign_in(&mut lone, token_key("k9", Some(at(-1.0))), 0, at(61.0));
    check!(
        !tick_line(&mut lone, at(200.0), Some(lone_line)).contains(&read_sign_in(0)),
        "read once: still expired with no newer line, not read again before 10 minutes"
    );

    let mut ok_line = machine();
    tick(&mut ok_line, T0);
    sign_in(&mut ok_line, token(), 0, T0);
    let taken = line(20.0, at(20.0));
    tick_line(&mut ok_line, at(30.0), Some(taken.clone()));
    failed(&mut ok_line, Failure::SignInRejected, T0, 0, at(40.0));
    check!(
        *ok_line.state() == FetchState::Expired
            && !tick_line(&mut ok_line, at(120.0), Some(taken)).contains(&read_sign_in(0)),
        "a status line taken before the sign-in was rejected: no renewal to read"
    );

    let mut old_line = machine();
    tick(&mut old_line, T0);
    sign_in(&mut old_line, token_key("k9", Some(at(-1.0))), 0, at(100.0));
    check!(
        !tick_line(&mut old_line, at(200.0), Some(line(20.0, at(50.0)))).contains(&read_sign_in(0)),
        "a status line written before the expired sign-in was read: no read again"
    );

    // rejected by the endpoint (401/403): expired too, the same 10 minutes
    let mut rej = machine();
    tick(&mut rej, T0);
    sign_in(&mut rej, token(), 0, T0);
    check!(
        failed(&mut rej, Failure::SignInRejected, T0, 0, T0)
            == [Action::ConsiderRenew, Action::Save]
            && *rej.state() == FetchState::Expired
            && rej.login_rejected()
            && !rej.needs_sign_in_read(at(599.0))
            && rej.needs_sign_in_read(at(600.0)),
        "a rejected sign-in: expired, renewal considered, read again after 10 minutes"
    );
}

// -- busy: the backoff -------------------------------------------------------------------------

#[test]
fn busy_backs_off_from_two_minutes_to_ten() {
    let mut busy = machine();
    tick(&mut busy, T0);
    sign_in(&mut busy, token(), 0, T0);
    lookup(&mut busy, Some("mo@example.com"), "k1", T0, 0, None, T0);
    let mut backoffs = vec![];
    let mut waits = vec![];
    for _ in 0..6 {
        fail_both(&mut busy, Failure::RateLimited, T0, T0);
        backoffs.push(busy.backoff());
        waits.push(busy.next_fetch() - T0);
    }
    check!(
        backoffs == [120.0, 240.0, 480.0, 600.0, 600.0, 600.0]
            && waits == [420.0, 540.0, 600.0, 600.0, 600.0, 600.0]
            && *busy.state() == FetchState::RateLimited
            && busy.failing(),
        format!("429: backoff 2, 4, 8, then 10 minutes; the wait stops at 10: {waits:?}")
    );
    // the next try asked while still busy is planned with the same cap
    tick(&mut busy, at(600.0));
    check!(
        busy.next_fetch() == at(1200.0),
        "a try while busy: the next one 10 minutes on, not 15"
    );
    // a profile's own interval longer than the cap is kept
    let mut slow = ReaderMachine::new(Timing::new(15.0 * 60.0, Source::Endpoint), Some(mo()), T0);
    tick(&mut slow, T0);
    sign_in(&mut slow, token(), 0, T0);
    fail_both(&mut slow, Failure::RateLimited, T0, T0);
    check!(
        slow.next_fetch() == at(15.0 * 60.0),
        "busy with a 15-minute interval: tried again at the interval, no backoff added"
    );
    answer(&mut busy, Some(wk(10.0, T0)), Some("k1"), T0, 0, T0);
    check!(
        busy.backoff() == 0.0 && *busy.state() == FetchState::Ok && !busy.failing(),
        "a good answer: no backoff, ok"
    );
    for (f, s) in [
        (Failure::Http(500), FetchState::Failed("HTTP 500".into())),
        (
            Failure::Network("offline".into()),
            FetchState::Failed("offline".into()),
        ),
        (
            Failure::UnexpectedReply,
            FetchState::Failed("unexpected reply".into()),
        ),
    ] {
        fail_both(&mut busy, f.clone(), T0, T0);
        check!(
            *busy.state() == s && busy.failing() && week_of(&busy) == Some(10.0),
            format!("{f:?}: {s:?}, the numbers kept")
        );
    }
}

// -- the second channel: Claude Code asked when a direct read fails -----------------------------

fn claude_ask() -> ReaderMachine {
    let mut x = machine();
    tick(&mut x, T0);
    sign_in(&mut x, token(), 0, T0);
    lookup(&mut x, Some("mo@example.com"), "k1", T0, 0, None, T0);
    x
}

#[test]
fn a_failed_direct_read_asks_claude_code_for_the_same_numbers() {
    let t1 = at(2.0);
    let mut fb = claude_ask();
    check!(
        failed(&mut fb, Failure::RateLimited, T0, 0, t1) == [Action::AskThroughClaude(req("k1", 0, T0))]
            && fb.in_flight()
            && *fb.state() == FetchState::Idle
            && fb.backoff() == 0.0
            && fb.falling_back_from() == Some(&Failure::RateLimited),
        "429: Claude Code is asked at once, for the same request; the read is still under way, no backoff yet"
    );
    check!(
        tick(&mut fb, at(30.0)) == [Action::Save],
        "and a tick meanwhile starts no second read"
    );
    check!(
        answer(&mut fb, Some(wk_from(40.0, t1, Source::ClaudeCode)), Some("k1"), T0, 0, t1)
            .contains(&Action::Save)
            && *fb.state() == FetchState::Ok
            && fb.backoff() == 0.0
            && !fb.in_flight()
            && fb.falling_back_from().is_none()
            && week_of(&fb) == Some(40.0)
            && fb.usage().map(|u| u.source.clone()) == Some(Source::ClaudeCode)
            && fb.numbers_owner() == Some("mo@example.com")
            && !fb.failing(),
        "Claude Code's answer: ok, no backoff, the reading is the account's of the key asked with, its source named"
    );

    // its failure: the direct failure's backoff, as it was, and no second ask
    let mut fail = claude_ask();
    failed(&mut fail, Failure::RateLimited, T0, 0, t1);
    let end = failed(
        &mut fail,
        Failure::Network("Claude Code gave no numbers".into()),
        T0,
        0,
        t1,
    );
    check!(
        end == [Action::Save]
            && *fail.state() == FetchState::RateLimited
            && fail.backoff() == 120.0
            && fail.failing()
            && !fail.in_flight()
            && fail.next_fetch() == t1 + 420.0
            && fail.falling_back_from().is_none()
            && !asks_claude(&end),
        "its failure too: busy, the 2-minute backoff and the wait as before, no second ask"
    );
    let mut seq = claude_ask();
    let mut backs = vec![];
    let mut waits = vec![];
    for _ in 0..6 {
        fail_both(&mut seq, Failure::RateLimited, T0, T0);
        backs.push(seq.backoff());
        waits.push(seq.next_fetch() - T0);
    }
    check!(
        backs == [120.0, 240.0, 480.0, 600.0, 600.0, 600.0]
            && waits == [420.0, 540.0, 600.0, 600.0, 600.0, 600.0],
        format!(
            "the backoff after a failed second try: 2, 4, 8, then 10 minutes: {backs:?} {waits:?}"
        )
    );
    // a failure of the ask that names a rejected sign-in is still only a failure of the ask
    let mut odd = claude_ask();
    failed(&mut odd, Failure::RateLimited, T0, 0, t1);
    let odd_end = failed(&mut odd, Failure::SignInRejected, T0, 0, t1);
    check!(
        odd_end == [Action::Save]
            && *odd.state() == FetchState::RateLimited
            && !odd.login_rejected()
            && odd.backoff() == 120.0,
        "Claude Code's ask failing as a rejection: the 429 stands, no expiry, no renewal"
    );
    // an answer of Claude Code that holds no numbers: the direct failure stands
    let mut empty = claude_ask();
    failed(&mut empty, Failure::RateLimited, T0, 0, t1);
    answer(&mut empty, None, Some("k1"), T0, 0, t1);
    check!(
        *empty.state() == FetchState::RateLimited && empty.backoff() == 120.0 && !empty.in_flight(),
        "no numbers from Claude Code: the 429 stands"
    );
    // which failures ask: busy, another HTTP code, an odd reply, a network error; never offline or a rejected sign-in
    for f in [
        Failure::RateLimited,
        Failure::Http(500),
        Failure::Http(404),
        Failure::UnexpectedReply,
        Failure::Network("The request timed out.".into()),
    ] {
        let mut x = claude_ask();
        check!(
            failed(&mut x, f.clone(), T0, 0, t1) == [Action::AskThroughClaude(req("k1", 0, T0))],
            format!("{f:?}: Claude Code is asked")
        );
    }
    let mut off = claude_ask();
    check!(
        failed(
            &mut off,
            Failure::Network(agent_usage_model::claude::reader::OFFLINE.into()),
            T0,
            0,
            t1
        ) == [Action::Save]
            && *off.state() == FetchState::Failed("offline".into())
            && !off.in_flight(),
        "offline: Claude Code isn't asked"
    );
    let mut in401 = claude_ask();
    check!(
        failed(&mut in401, Failure::SignInRejected, T0, 0, t1)
            == [Action::ConsiderRenew, Action::Save]
            && *in401.state() == FetchState::Expired
            && in401.login_rejected(),
        "a rejected sign-in (401/403): Claude Code isn't asked, expired as before"
    );
}

#[test]
fn the_second_channel_answers_for_a_moved_account_or_folder_are_dropped() {
    let t1 = at(2.0);
    // another account or folder meanwhile: the second channel's answer is the old one's, dropped
    let mut gone = claude_ask();
    failed(&mut gone, Failure::RateLimited, T0, 0, t1);
    folder_looked(&mut gone, true, Some(pat()), t1);
    check!(
        answer(
            &mut gone,
            Some(wk_from(99.0, t1, Source::ClaudeCode)),
            Some("k1"),
            T0,
            0,
            t1
        ) == [Action::Tick]
            && gone.usage().is_none()
            && !gone.in_flight()
            && gone.falling_back_from().is_none()
            && gone.generation() == 1,
        "a second-channel answer for a generation that moved on: dropped, read again now"
    );
    let mut gone_fail = claude_ask();
    failed(&mut gone_fail, Failure::RateLimited, T0, 0, t1);
    folder_looked(&mut gone_fail, true, Some(pat()), t1);
    check!(
        failed(&mut gone_fail, Failure::Network("x".into()), T0, 0, t1) == [Action::Tick]
            && gone_fail.backoff() == 0.0
            && *gone_fail.state() == FetchState::Idle,
        "and its failure too: no backoff of the old account's"
    );
    let mut gone_direct = claude_ask();
    folder_looked(&mut gone_direct, true, Some(pat()), t1);
    check!(
        failed(&mut gone_direct, Failure::RateLimited, T0, 0, t1) == [Action::Tick]
            && !gone_direct.in_flight(),
        "a direct failure for a generation that moved on: dropped, Claude Code isn't asked for the old account"
    );
    // asked before the sign-in changed (same generation, an older ask): dropped as ever, no ask
    let mut older = claude_ask();
    folder_looked(&mut older, true, Some(pat()), t1);
    let generation = older.generation();
    check!(
        failed(&mut older, Failure::RateLimited, T0, generation, t1) == [] && !older.in_flight(),
        "an ask made before the sign-in changed: its failure is dropped, no second channel"
    );
    // a stopped reader asks nobody
    let mut stopped = claude_ask();
    stopped.handle(Event::Stop {});
    check!(
        failed(&mut stopped, Failure::RateLimited, T0, 0, t1) == [] && !stopped.in_flight(),
        "stopped: nothing asked"
    );
}

#[test]
fn claude_codes_credits_replace_or_carry_on() {
    let t1 = at(2.0);
    let mut cr = claude_ask();
    let mut with_credits = wk(10.0, T0);
    with_credits.credits = Some(credits(3, 0, 50));
    answer(&mut cr, Some(with_credits), Some("k1"), T0, 0, T0);
    failed(&mut cr, Failure::RateLimited, t1, 0, t1);
    answer(
        &mut cr,
        Some(wk_from(11.0, t1, Source::ClaudeCode)),
        Some("k1"),
        t1,
        0,
        t1,
    );
    check!(
        cr.usage().and_then(|u| u.credits.clone()) == Some(credits(3, 0, 50))
            && week_of(&cr) == Some(11.0)
            && cr.credits_at() == Some(T0),
        "Claude Code's answer with no credits: the last ones carry on, still dated from when they were read"
    );
    let mut newer = wk_from(12.0, t1 + 60.0, Source::ClaudeCode);
    newer.credits = Some(credits(4, 0, 50));
    failed(&mut cr, Failure::RateLimited, t1, 0, t1);
    answer(&mut cr, Some(newer), Some("k1"), t1, 0, t1 + 60.0);
    check!(
        cr.usage()
            .and_then(|u| u.credits.as_ref())
            .and_then(|c| c.used)
            == agent_usage_model::decimal::Decimal::new(4, 0)
            && cr.credits_at() == Some(t1 + 60.0),
        "and its own credits replace them"
    );
}

#[test]
fn the_machine_between_the_ask_and_its_answer() {
    let t1 = at(2.0);
    let mut st = claude_ask();
    failed(&mut st, Failure::RateLimited, T0, 0, t1);
    check!(
        st.handle(Event::Stop {}) == [Action::PlanResetRead { at: None }] && st.stopped(),
        "(stopped while Claude Code is asked)"
    );
    check!(
        answer(
            &mut st,
            Some(wk_from(77.0, t1, Source::ClaudeCode)),
            Some("k1"),
            T0,
            0,
            t1
        ) == []
            && st.usage().is_none()
            && !st.in_flight()
            && st.falling_back_from().is_none()
            && *st.state() == FetchState::Idle,
        "stopped between the ask and its answer: the answer changes and saves nothing"
    );

    let mut rf2 = claude_ask();
    failed(&mut rf2, Failure::RateLimited, T0, 0, t1);
    rf2.handle(Event::RefreshRequested {});
    let during = tick(&mut rf2, t1 + 1.0);
    check!(
        !has(&during, is_fetch)
            && !during.contains(&read_sign_in(0))
            && !asks_claude(&during)
            && rf2.in_flight()
            && rf2.falling_back_from() == Some(&Failure::RateLimited),
        "Refresh now while Claude Code is asked: no second read starts meanwhile"
    );
    answer(
        &mut rf2,
        Some(wk_from(41.0, t1, Source::ClaudeCode)),
        Some("k1"),
        T0,
        0,
        t1 + 2.0,
    );
    check!(
        *rf2.state() == FetchState::Ok
            && week_of(&rf2) == Some(41.0)
            && !rf2.in_flight()
            && rf2.falling_back_from().is_none()
            && tick(&mut rf2, t1 + 3.0).contains(&read_sign_in(0)),
        "its answer is taken, and the refresh asked for then reads the sign-in again at once"
    );

    let mut mv = claude_ask();
    failed(&mut mv, Failure::RateLimited, T0, 0, t1);
    let moved = mv.handle(Event::Relinked {
        folder_moved: true,
        now: t1,
    });
    check!(
        moved.contains(&Action::Tick) && mv.generation() > 0 && mv.usage().is_none(),
        "(the profile's folder moved while Claude Code is asked)"
    );
    check!(
        answer(&mut mv, Some(wk_from(88.0, t1, Source::ClaudeCode)), Some("k1"), T0, 0, t1)
            == [Action::Tick]
            && mv.usage().is_none()
            && !mv.in_flight()
            && mv.falling_back_from().is_none()
            && mv.backoff() == 0.0,
        "the folder moved between the ask and its answer: the old folder's answer is dropped, read again now"
    );
    check!(
        failed(&mut mv, Failure::Network("x".into()), T0, 0, t1) == [Action::Tick]
            && *mv.state() == FetchState::Idle,
        "and a failure of that ask afterwards changes nothing"
    );

    // no sign-in to ask with, or one that changed while Claude Code was asked: nobody is asked
    let mut gone2 = claude_ask();
    let gone_out = failed_with(&mut gone2, Failure::SignInGone, T0, 0, t1, Some("k1"));
    check!(
        gone_out == [Action::Save]
            && !asks_claude(&gone_out)
            && *gone2.state() == FetchState::Failed("the sign-in to ask with is gone".into())
            && !gone2.in_flight()
            && gone2.falling_back_from().is_none()
            && gone2.backoff() == 0.0,
        "the sign-in to ask with is gone: failed, Claude Code is not asked"
    );
    // the key a read was asked with comes with its failure when the app says it
    let mut keyed = claude_ask();
    check!(
        failed_with(&mut keyed, Failure::RateLimited, T0, 0, t1, Some("k7"))
            == [Action::AskThroughClaude(req("k7", 0, T0))],
        "a failure that names its key: Claude Code's ask is filed under it"
    );
}

// -- the account lookup, a folder signed in to another account -----------------------------------

#[test]
fn the_account_lookup_retries_and_a_second_reading_without_one_is_unconfirmed() {
    let mut look = machine();
    let mut waits = vec![];
    for _ in 0..7 {
        look.handle(Event::LookupFailed { now: T0 });
        waits.push(look.next_lookup() - T0);
    }
    check!(
        waits == [60.0, 120.0, 240.0, 480.0, 960.0, 1800.0, 1800.0],
        format!("the lookup's retries: {waits:?}")
    );
    answer(&mut look, Some(wk(50.0, T0)), Some("k2"), T0, 0, T0);
    answer(&mut look, Some(wk(60.0, T0)), Some("k2"), T0, 0, T0);
    check!(
        look.unconfirmed()
            && week_of(&look) == Some(60.0)
            && look.numbers_owner().is_none()
            && look.held().is_none(),
        "the second reading still without an account: shown, not confirmed"
    );
    found(&mut look, "mo@example.com", "k2", None, T0, None, None);
    check!(
        !look.unconfirmed() && look.numbers_owner() == Some("mo@example.com"),
        "its account back: confirmed"
    );
}

#[test]
fn another_account_signing_in_mid_read_drops_everything_of_the_old_one() {
    let mut sw = machine();
    tick(&mut sw, T0);
    sign_in(&mut sw, token(), 0, T0);
    lookup(&mut sw, Some("mo@example.com"), "k1", T0, 0, None, T0);
    answer(&mut sw, Some(wk(70.0, T0)), Some("k1"), T0, 0, T0);
    tick(&mut sw, at(301.0)); // a read under way, generation 0
    let t1 = at(302.0);
    check!(
        folder_looked(&mut sw, true, Some(pat()), t1)
            == [Action::ForgetSignIn, Action::StartedOver]
            && sw.usage().is_none()
            && sw.kept().is_none()
            && *sw.state() == FetchState::Idle
            && sw.generation() == 1
            && sw.force_login_read()
            && sw.plan().is_none()
            && sw.login_email().is_none()
            && sw.sign_in_changed_at() == Some(t1)
            && sw.on_other_account(),
        "another account signed in: the old one's numbers, sign-in and plan go"
    );
    check!(
        answer(&mut sw, Some(wk(99.0, t1)), Some("k1"), at(301.0), 0, t1) == [Action::Tick]
            && sw.usage().is_none()
            && !sw.in_flight(),
        "the old account's answer under way: dropped, read again now"
    );
    check!(
        answer(&mut sw, Some(wk(99.0, t1)), Some("k1"), T0, 1, t1) == [] && sw.usage().is_none(),
        "an answer asked before the change: the old account's, dropped"
    );
    check!(
        lookup(
            &mut sw,
            Some("mo@example.com"),
            "k1",
            T0,
            1,
            Some("pat@example.com"),
            t1
        ) == [],
        "a lookup asked before the change: dropped"
    );
    check!(
        tick_line(&mut sw, t1 + 1.0, Some(line(5.0, at(200.0)))) == [read_sign_in(1), Action::Save]
            && sw.usage().is_none(),
        "the new sign-in read at once; a status line written before the change isn't taken"
    );
    // the Keychain still holds the old sign-in: read again 15, 30... seconds on, at most four times
    sign_in(&mut sw, token_key("old", None), 1, t1);
    let mut retries = vec![];
    for i in 1..=5 {
        retries.extend(found(
            &mut sw,
            "MO@example.com",
            "old",
            Some("pat@example.com"),
            t1 + i as f64,
            None,
            None,
        ));
    }
    check!(
        retries
            .iter()
            .filter(|a| **a == Action::SignInNotThereYet)
            .count()
            == 4
            && sw.sign_in_retries() == 4
            && sw.force_login_read(),
        "the sign-in still the old account's: read again, four times at most"
    );
    let mut same = machine();
    folder_looked(&mut same, true, Some(mo()), T0);
    check!(
        found(
            &mut same,
            "MO@example.com",
            "k1",
            Some("mo@example.com"),
            T0,
            None,
            None
        ) == []
            && same.sign_in_retries() == 0,
        "the sign-in's address the folder's (any case): no read again"
    );
    let mut late = machine();
    folder_looked(&mut late, true, Some(pat()), T0);
    check!(
        found(
            &mut late,
            "mo@example.com",
            "k1",
            Some("pat@example.com"),
            at(301.0),
            None,
            None
        ) == [],
        "more than 5 minutes after the change: no read again"
    );
}

#[test]
fn one_logins_other_seat_is_told_by_the_organisation() {
    let seat_retry = |org: Option<String>, seen: Seat| {
        let mut x = machine();
        folder_looked(&mut x, true, Some(seen), T0);
        found(
            &mut x,
            "mo@example.com",
            "k1",
            Some("mo@example.com"),
            T0,
            Some(&mo().account),
            org.as_deref(),
        )
    };
    let m = mo();
    let mo_no_org = Seat::claude(m.account.clone(), None, m.email.clone());
    let mo_empty_org = Seat::claude(m.account.clone(), Some(String::new()), m.email.clone());
    check!(
        seat_retry(Some(uuid(72)), mo()) == [Action::SignInNotThereYet]
            && seat_retry(Some(uuid(71).to_uppercase()), mo()) == []
            && seat_retry(None, mo()) == []
            && seat_retry(Some(uuid(72)), mo_no_org) == []
            && seat_retry(Some(uuid(72)), mo_empty_org) == [],
        "the folder on the login's other seat, the sign-in's organisation another: read again; the same (any case) or one not known: not"
    );
}

// -- the one "is it another account" rule -------------------------------------------------------

#[test]
fn a_seat_against_the_linked_one_by_the_owner_rule() {
    let r = machine_for(Some(mo()));
    check!(
        r.belongs(&Clue::Seat(None), None) == Belongs::Unknown
            && r.belongs(&Clue::Seat(Some(mo())), None) == Belongs::Same
            && r.belongs(&Clue::Seat(Some(pat())), None) == Belongs::Other
            && machine_for(None).belongs(&Clue::Seat(Some(pat())), None) == Belongs::NotLinked,
        "a seat against the linked one: unknown, same, other, not linked"
    );
    let hex = Seat::claude("00000000-0000-4000-8000-0000000000ab", Some(uuid(71)), None);
    check!(
        r.belongs(
            &Clue::Seat(Some(Seat::claude(uuid(61), Some(uuid(71)), Some("x@example.com".into())))),
            None
        ) == Belongs::Same
            && machine_for(Some(hex.clone())).belongs(
                &Clue::Seat(Some(Seat::claude(hex.account.to_uppercase(), Some(uuid(71)), None))),
                None
            ) == Belongs::Same
            && machine_for(Some(hex.clone())).belongs(
                &Clue::Seat(Some(Seat::claude(hex.account.clone(), Some(uuid(72)), None))),
                None
            ) == Belongs::Other
            && r.belongs(
                &Clue::Seat(Some(Seat::claude(uuid(62), Some(uuid(71)), mo().email))),
                None
            ) == Belongs::Other,
        "seats by the one owner rule: the ids in any case, another organisation another account, never the address"
    );
    let addr = |a: Option<&str>| Clue::Address(a.map(str::to_string));
    check!(
        r.belongs(&addr(Some("MO@example.com")), Some("mo@example.com")) == Belongs::Same
            && r.belongs(&addr(Some("pat@example.com")), Some("mo@example.com")) == Belongs::Other
            && r.belongs(&addr(Some("pat@example.com")), None) == Belongs::NotLinked
            && r.belongs(&addr(None), Some("mo@example.com")) == Belongs::Unknown,
        "addresses in any case; none expected: not linked"
    );
    let mut other = machine_for(Some(mo()));
    folder_looked(&mut other, false, Some(pat()), T0);
    check!(
        other.on_other_account()
            && !other.may_renew_by_itself(true, Some(&mo()), None, T0),
        "the folder last seen on another account: on another account, never renewed in this profile's name"
    );
    folder_looked(&mut other, false, Some(mo()), T0);
    check!(
        !other.on_other_account()
            && other.may_renew_by_itself(true, Some(&mo()), None, T0)
            && !other.may_renew_by_itself(true, Some(&pat()), None, T0)
            && !other.may_renew_by_itself(true, None, None, T0)
            && machine_for(None).renews_in(None),
        "the folder as it is now: renewed only when it's the profile's own (or none is linked)"
    );
}

// -- renewing, relinking ------------------------------------------------------------------------

#[test]
fn renewals_run_at_most_every_thirty_minutes_one_at_a_time() {
    let mut rn = machine_for(Some(mo()));
    check!(
        !rn.may_renew_by_itself(false, Some(&mo()), None, T0)
            && !rn.may_renew_by_itself(true, Some(&mo()), Some(at(-29.0 * 60.0)), T0)
            && rn.may_renew_by_itself(true, Some(&mo()), Some(at(-30.0 * 60.0)), T0),
        "off, or tried in the last 30 minutes: no renewal"
    );
    check!(
        rn.handle(Event::RenewStarted {
            note: "renewing".into()
        }) == [Action::Save]
            && rn.renewing()
            && rn.renew_note() == Some("renewing")
            && !rn.may_renew_by_itself(true, Some(&mo()), None, T0),
        "under way: no second one"
    );
    check!(
        rn.handle(Event::RenewEnded {
            note: "renewed".into(),
            generation: 0
        }) == [Action::Tick]
            && !rn.renewing()
            && rn.renew_note() == Some("renewed")
            && rn.force_login_read()
            && rn.next_fetch() == DISTANT_PAST,
        "renewed: the sign-in read again now"
    );
    rn.handle(Event::RenewStarted {
        note: "renewing".into(),
    });
    folder_looked(&mut rn, true, Some(pat()), T0);
    check!(
        rn.handle(Event::RenewEnded {
            note: "renewed".into(),
            generation: 0
        }) == []
            && !rn.renewing()
            && rn.renew_note().is_none(),
        "renewed for an account it no longer reads: its words dropped"
    );
    check!(
        rn.handle(Event::RenewRefused {
            note: "folder gone".into()
        }) == [Action::Save]
            && rn.renew_note() == Some("folder gone"),
        "a renewal refused: its note saved"
    );
    // a renewal failed and Claude Code emptied the sign-in: signed out, the renewal's words gone with it
    let mut emptied = machine_for(Some(mo()));
    tick(&mut emptied, T0);
    emptied.handle(Event::RenewStarted {
        note: "renewing".into(),
    });
    emptied.handle(Event::RenewEnded {
        note: "couldn't renew".into(),
        generation: 0,
    });
    check!(
        emptied.renew_note() == Some("couldn't renew"),
        "a failed renewal: its note"
    );
    sign_in(&mut emptied, SignInRead::NotFound {}, 0, T0);
    check!(
        *emptied.state() == FetchState::NoLogin && emptied.renew_note().is_none(),
        "then no sign-in left: signed out, the note dropped"
    );
}

#[test]
fn linking_to_another_account_reads_afresh_unless_the_folder_is_on_it() {
    let mut link = machine_for(Some(mo()));
    folder_looked(&mut link, false, Some(pat()), T0);
    link.handle(Event::Profile {
        linked: Some(pat()),
        poll: 600.0,
    });
    check!(
        link.handle(Event::Relinked {
            folder_moved: false,
            now: T0
        }) == [Action::Tick]
            && link.generation() == 0
            && link.timing().poll == 600.0,
        "linked to the account the folder is on already: its numbers stay, a tick"
    );
    link.handle(Event::Profile {
        linked: Some(mo()),
        poll: 600.0,
    });
    check!(
        link.handle(Event::Relinked {
            folder_moved: false,
            now: T0
        }) == [
            Action::ForgetSignIn,
            Action::StartedOver,
            Action::LookAfresh,
            Action::Tick
        ] && link.generation() == 1,
        "linked to another account than the folder's: start over, look afresh"
    );
    link.handle(Event::Profile {
        linked: Some(pat()),
        poll: 600.0,
    });
    check!(
        link.handle(Event::Relinked {
            folder_moved: true,
            now: T0
        }) == [
            Action::ForgetSignIn,
            Action::StartedOver,
            Action::LookAfresh,
            Action::Tick
        ] && link.generation() == 3,
        "with another folder: answers under way for the old folder dropped too"
    );
    check!(
        link.handle(Event::FolderMoved { now: T0 }) == [Action::ForgetSignIn]
            && link.generation() == 4
            && link.kept().is_none(),
        "the folder moved: its own sign-in"
    );
}

// -- a full limit, the status line file, refresh, stop ------------------------------------------

#[test]
fn a_full_limit_is_read_again_after_its_reset() {
    let mut full = machine();
    full.handle(Event::Numbers {
        usage: reading(None, Some(100.0), T0, Some(at(600.0)), Source::Endpoint),
        now: T0,
    });
    check!(
        full.reset_read_at(T0) == Some(at(602.0))
            && ReaderMachine::reset_passed(full.usage().unwrap(), at(601.0)),
        "full: a read planned 2 s after the reset"
    );
    let mut p2 = machine();
    tick(&mut p2, T0); // the first read: lastAsked t0
    sign_in(&mut p2, token(), 0, T0);
    answer(
        &mut p2,
        Some(reading(
            None,
            Some(100.0),
            T0,
            Some(at(10.0)),
            Source::Endpoint,
        )),
        None,
        T0,
        0,
        T0,
    );
    check!(
        !has(&tick(&mut p2, at(30.0)), is_fetch)
            && tick(&mut p2, at(61.0)).contains(&Action::FetchUsage(req("k1", 0, at(61.0)))),
        "a full limit past its reset: read again, once a minute at most"
    );
}

#[test]
fn a_newer_status_line_is_taken_with_the_model_limits_and_no_account() {
    let mut line_m = machine();
    let mut with_scoped = wk(20.0, T0);
    with_scoped.scoped = vec![ScopedLimit {
        name: "Fable".into(),
        percent: Some(10.0),
        resets_at: None,
    }];
    found(
        &mut line_m,
        "mo@example.com",
        "k1",
        None,
        T0,
        Some("acct-mo"),
        None,
    );
    answer(
        &mut line_m,
        Some(with_scoped.clone()),
        Some("k1"),
        T0,
        0,
        T0,
    );
    check!(
        line_m.numbers_owner() == Some("mo@example.com") && line_m.numbers_account() == Some("acct-mo"),
        "(read with a key whose account is known: its account's, with its id when the reply gave one)"
    );
    tick_line(
        &mut line_m,
        at(5.0),
        Some(reading(
            Some(3.0),
            Some(25.0),
            at(4.0),
            None,
            Source::Other("line".into()),
        )),
    );
    check!(
        week_of(&line_m) == Some(25.0)
            && line_m
                .usage()
                .and_then(|u| u.scoped.first())
                .and_then(|s| s.percent)
                == Some(10.0)
            && line_m.numbers_owner().is_none()
            && line_m.numbers_account().is_none(),
        "a newer status line: its two limits, the model limit kept, no account (nor its id)"
    );
    let mut no_id = machine();
    found(&mut no_id, "mo@example.com", "k1", None, T0, None, None);
    answer(&mut no_id, Some(with_scoped.clone()), Some("k1"), T0, 0, T0);
    let adopt = |owner: Option<&str>, account: Option<&str>, org: Option<&str>| {
        let mut m = machine();
        m.handle(Event::Adopt {
            usage: with_scoped.clone(),
            login_email: Some("mo@example.com".into()),
            owner: owner.map(str::to_string),
            plan: None,
            renew_note: None,
            owner_account: account.map(str::to_string),
            owner_organization: org.map(str::to_string),
        });
        m
    };
    let adopted = adopt(Some("mo@example.com"), Some("acct-mo"), None);
    let adopted_no_owner = adopt(None, Some("acct-mo"), None);
    check!(
        no_id.numbers_owner() == Some("mo@example.com")
            && no_id.numbers_account().is_none()
            && adopted.numbers_account() == Some("acct-mo")
            && adopted_no_owner.numbers_account().is_none(),
        "a reply without an id: the address only, as before; a saved record's id adopted only with its owner"
    );
    // the reply's organisation: kept with the account's id only, adopted with it, gone with a status line
    let mut with_org = machine();
    found(
        &mut with_org,
        "mo@example.com",
        "k1",
        None,
        T0,
        Some("acct-mo"),
        Some("org-team"),
    );
    answer(
        &mut with_org,
        Some(with_scoped.clone()),
        Some("k1"),
        T0,
        0,
        T0,
    );
    let mut org_no_id = machine();
    found(
        &mut org_no_id,
        "mo@example.com",
        "k1",
        None,
        T0,
        None,
        Some("org-team"),
    );
    answer(
        &mut org_no_id,
        Some(with_scoped.clone()),
        Some("k1"),
        T0,
        0,
        T0,
    );
    let mut org_empty = machine();
    found(
        &mut org_empty,
        "mo@example.com",
        "k1",
        None,
        T0,
        Some("acct-mo"),
        Some(""),
    );
    answer(
        &mut org_empty,
        Some(with_scoped.clone()),
        Some("k1"),
        T0,
        0,
        T0,
    );
    let org_adopted = adopt(Some("mo@example.com"), Some("acct-mo"), Some("org-team"));
    let org_adopted_no_id = adopt(Some("mo@example.com"), None, Some("org-team"));
    check!(
        with_org.numbers_organization() == Some("org-team")
            && with_org.login_organization() == Some("org-team")
            && org_no_id.numbers_organization().is_none()
            && org_empty.numbers_organization().is_none()
            && org_adopted.numbers_organization() == Some("org-team")
            && org_adopted_no_id.numbers_organization().is_none(),
        "the reply's organisation: kept with the account's id (never alone, never empty), adopted only with the id"
    );
    tick_line(&mut with_org, at(5.0), Some(line(26.0, at(4.0))));
    check!(
        with_org.numbers_organization().is_none() && with_org.numbers_account().is_none(),
        "a newer status line: no organisation either"
    );
    tick_line(&mut line_m, at(6.0), Some(line(90.0, at(1.0))));
    check!(
        week_of(&line_m) == Some(25.0),
        "an older status line: not taken"
    );
}

#[test]
fn refresh_now_and_a_stopped_reader() {
    let mut rf = machine();
    rf.handle(Event::RefreshRequested {});
    check!(
        rf.rewrite_due() && rf.force_login_read() && rf.next_fetch() == DISTANT_PAST,
        "Refresh now: read now, the sign-in again, the record rewritten"
    );
    check!(
        rf.handle(Event::Stop {}) == [Action::PlanResetRead { at: None }]
            && tick(&mut rf, T0) == []
            && rf.reset_read_at(T0).is_none(),
        "stopped: nothing more"
    );
    check!(
        rf.handle(Event::RenewStarted {
            note: "renewing".into()
        }) == []
            && rf.handle(Event::RenewRefused {
                note: "gone".into()
            }) == []
            && !rf.renewing()
            && rf.renew_note().is_none(),
        "stopped: a renewal's start or refusal changes nothing"
    );
}

#[test]
fn a_request_the_app_could_not_send_is_answered_as_a_failure() {
    let mut lost = machine();
    tick(&mut lost, T0);
    sign_in(&mut lost, token(), 0, T0);
    check!(lost.in_flight(), "(a read under way)");
    check!(
        failed(&mut lost, Failure::SignInGone, T0, 0, T0) == [Action::Save],
        "(the usage request not sent: nobody else is asked)"
    );
    check!(
        !lost.in_flight() && lost.failing() && has(&tick(&mut lost, at(300.0)), is_fetch),
        "the usage request not sent: the read ends as failed, the next one comes on time"
    );
    lookup(&mut lost, None, "k1", T0, 0, None, T0);
    check!(
        lost.lookup_fails() == 1 && lost.next_lookup() == at(60.0),
        "the lookup not sent: a failed lookup, tried again in a minute"
    );
}

// -- the plan facts and "no plan" ---------------------------------------------------------------

fn profile(account: &str, organization: &str) -> Value {
    serde_json::from_str(&format!(
        r#"{{"account":{{"uuid":"00000000-0000-4000-8000-000000000001","email_address":"ann@example.com","full_name":"Ann Sample",{account}}},"organization":{{"uuid":"00000000-0000-4000-8000-000000000002","name":"Ann's org",{organization}}}}}"#
    ))
    .unwrap()
}

const NEITHER: &str = r#""has_claude_max":false,"has_claude_pro":false"#;

fn plan_of(account: &str, organization: &str) -> PlanFacts {
    PlanFacts::parse(&profile(account, organization)).expect("a profile reply")
}

#[test]
fn plan_facts_are_read_from_the_profile_reply() {
    let max = plan_of(
        r#""has_claude_max":true,"has_claude_pro":false"#,
        r#""organization_type":"claude_max","rate_limit_tier":"default_claude_max_20x","billing_type":"stripe_subscription","subscription_created_at":"2026-11-10T09:30:00Z","subscription_status":"active""#,
    );
    check!(
        max.has_max == Some(true)
            && max.has_pro == Some(false)
            && max.org_type.as_deref() == Some("claude_max")
            && max.tier.as_deref() == Some("default_claude_max_20x")
            && max.billing.as_deref() == Some("stripe_subscription")
            && max.status.as_deref() == Some("active")
            && max.subscription_created_at == parse_iso("2026-11-10T09:30:00Z")
            && max.verdict() == PlanVerdict::Paid,
        "plan facts: a Max reply is read, and is a plan"
    );
    let ended = plan_of(
        NEITHER,
        r#""organization_type":"claude_free","billing_type":"none""#,
    );
    check!(
        ended.verdict() == PlanVerdict::None
            && ended.billing.as_deref() == Some("none")
            && ended.tier.is_none(),
        "plan facts: neither Max nor Pro, a free organisation: no plan"
    );
    let pro_only = plan_of(
        r#""has_claude_max":false,"has_claude_pro":true"#,
        r#""organization_type":"claude_free""#,
    );
    check!(
        pro_only.verdict() == PlanVerdict::Paid,
        "plan facts: Pro on the account is a plan whatever the organisation says"
    );
    for kind in [
        "claude_team",
        "claude_enterprise",
        "claude_pro",
        "claude_max",
        "some_new_paid_type",
    ] {
        let f = plan_of(NEITHER, &format!(r#""organization_type":"{kind}""#));
        check!(
            f.verdict() == PlanVerdict::Paid,
            format!(
                "plan facts: a paid organisation type ({kind}) is a plan even with neither flag"
            )
        );
    }
    let no_org = plan_of(NEITHER, r#""x":1"#);
    check!(
        no_org.verdict() == PlanVerdict::Unclear && no_org.org_type.is_none(),
        "plan facts: both flags false and no organisation type: not clear (a missing type is never free)"
    );
    let real_ended = plan_of(
        NEITHER,
        r#""organization_type":"claude_free","rate_limit_tier":"default_claude_ai","billing_type":"none","subscription_status":"canceled""#,
    );
    check!(
        real_ended.verdict() == PlanVerdict::None
            && real_ended.status.as_deref() == Some("canceled")
            && real_ended.tier.as_deref() == Some("default_claude_ai"),
        "plan facts: the ended account's real reply (claude_free, billing none, canceled): no plan"
    );
    let team_seat = plan_of(
        NEITHER,
        r#""organization_type":"claude_team","rate_limit_tier":"default_claude_max_5x","billing_type":"stripe_subscription","subscription_status":"active""#,
    );
    check!(
        team_seat.verdict() == PlanVerdict::Paid,
        "plan facts: a Team seat (false flags, paid type): a plan"
    );
    let team_no_type = plan_of(
        NEITHER,
        r#""rate_limit_tier":"default_claude_max_5x","billing_type":"stripe_subscription","subscription_status":"active""#,
    );
    check!(
        team_no_type.verdict() == PlanVerdict::Unclear
            && team_no_type.verdict() != PlanVerdict::None,
        "plan facts: a Team reply that has no organisation type: not clear, never no plan"
    );
    let none_type = plan_of(NEITHER, r#""organization_type":"none""#);
    check!(
        none_type.verdict() == PlanVerdict::None,
        "plan facts: the type \"none\" is no plan"
    );
    let no_flags = plan_of(r#""x":1"#, r#""organization_type":"claude_free""#);
    check!(
        no_flags.verdict() == PlanVerdict::Unclear
            && no_flags.has_max.is_none()
            && no_flags.has_pro.is_none(),
        "plan facts: no flags at all: not clear (never \"no plan\" by itself)"
    );
    let odd = PlanFacts::parse(&json!({
        "account": {"has_claude_max": "yes", "has_claude_pro": 1},
        "organization": {"organization_type": 7}
    }))
    .unwrap();
    check!(
        odd.has_max.is_none()
            && odd.has_pro.is_none()
            && odd.org_type.is_none()
            && odd.verdict() == PlanVerdict::Unclear,
        "plan facts: fields of another type are not known, not guessed"
    );
    check!(
        PlanFacts::parse(&json!([1, 2])).is_none() && PlanFacts::parse(&Value::Null).is_none(),
        "plan facts: a body that isn't an object: none"
    );
    check!(
        PlanFacts::parse(&json!({})).map(|f| f.verdict()) == Some(PlanVerdict::Unclear),
        "plan facts: an empty object: not clear"
    );
}

#[test]
fn claude_code_saying_no_limits() {
    let answer_text = |body: &str, subtype: &str| {
        format!(
            r#"{{"type":"control_response","response":{{"subtype":"{subtype}","request_id":"u1"{body}}}}}"#
        ) + "\n"
    };
    let said = |body: &str| claude_code_output_said_no_limits(&answer_text(body, "success"), "u1");
    check!(
        said(r#","response":{"session":{},"rate_limits":null}"#)
            && said(r#","response":{"session":{}}"#),
        "Claude Code said no limits: success with rate_limits null or missing"
    );
    check!(
        !said(r#","response":{"rate_limits":{"seven_day":{"utilization":3}}}"#)
            && !said(r#","response":{"rate_limits":{}}"#)
            && !claude_code_output_said_no_limits(
                &answer_text(r#","response":{"rate_limits":null}"#, "error"),
                "u1"
            )
            && !claude_code_output_said_no_limits(
                &answer_text(r#","response":{"rate_limits":null}"#, "success"),
                "other"
            )
            && !claude_code_output_said_no_limits("", "u1")
            && !claude_code_output_said_no_limits("junk", "u1"),
        "not numbers, empty limits, an error answer, another request's, nothing, junk"
    );
}

/// A machine that read its sign-in, asked the account and the usage, with the account back.
fn reading_machine() -> ReaderMachine {
    let mut x = machine();
    tick(&mut x, T0);
    sign_in(&mut x, token(), 0, T0);
    lookup(&mut x, Some("mo@example.com"), "k1", T0, 0, None, T0);
    x
}

fn facts(verdict: PlanVerdict) -> PlanFacts {
    match verdict {
        PlanVerdict::Paid => PlanFacts {
            has_max: Some(true),
            has_pro: Some(false),
            org_type: Some("claude_max".into()),
            ..PlanFacts::default()
        },
        PlanVerdict::None => PlanFacts {
            has_max: Some(false),
            has_pro: Some(false),
            org_type: Some("claude_free".into()),
            ..PlanFacts::default()
        },
        _ => PlanFacts::default(),
    }
}

fn looked_with(f: Option<PlanFacts>, now: Epoch, key: &str, generation: u32) -> Event {
    Event::PlanLooked {
        facts: f,
        key: key.into(),
        asked: T0,
        generation,
        now,
    }
}

fn looked(f: Option<PlanFacts>, now: Epoch) -> Event {
    looked_with(f, now, "k1", 0)
}

#[test]
fn claude_code_saying_no_limits_with_an_unsettled_profile_is_no_plan() {
    let t1 = at(2.0);
    // the real case: busy, Claude Code answers with no limits, the profile doesn't settle it: no plan
    let mut real = reading_machine();
    check!(
        failed(&mut real, Failure::RateLimited, T0, 0, t1)
            == [Action::AskThroughClaude(req("k1", 0, T0))],
        "(the 429: Claude Code is asked)"
    );
    let after_no = failed(&mut real, Failure::NoLimits, T0, 0, t1);
    check!(
        after_no.contains(&Action::LookUpPlan(req("k1", 0, t1)))
            && *real.state() == FetchState::RateLimited
            && real.no_plan_since().is_none()
            && real.claude_no_limits_key() == Some("k1"),
        "no limits from Claude Code, no plan facts yet: the profile is looked at; still just busy"
    );
    let began = real.handle(looked(Some(facts(PlanVerdict::Unclear)), t1));
    check!(
        *real.state() == FetchState::NoPlan
            && real.no_plan_since() == Some(t1)
            && has(&began, is_began)
            && began.contains(&Action::PlanResetRead { at: None })
            && began.last() == Some(&Action::Save)
            && !real.failing()
            && real.usage().is_none(),
        "the profile doesn't settle it, Claude Code said no limits: no plan since then, not an error"
    );
    check!(
        real.next_plan_check() == t1 + 3600.0 && real.next_fetch() == real.next_plan_check(),
        "the next look in an hour, no read at the busy pace"
    );

    // a 429 alone never enters it
    let mut busy = reading_machine();
    failed(&mut busy, Failure::RateLimited, T0, 0, t1);
    let busy_end = failed(
        &mut busy,
        Failure::Network("Claude Code gave no numbers".into()),
        T0,
        0,
        t1,
    );
    check!(
        busy_end == [Action::Save]
            && *busy.state() == FetchState::RateLimited
            && busy.no_plan_since().is_none()
            && busy.backoff() == 120.0,
        "a 429 and an ask that failed: busy, never no plan"
    );
    let mut busy2 = reading_machine();
    check!(
        !has(
            &failed(&mut busy2, Failure::RateLimited, T0, 0, t1),
            is_began
        ) && *busy2.state() == FetchState::Idle,
        "a 429 alone: not no plan"
    );
    // unclear facts with no "no limits" never enter
    let mut vague = reading_machine();
    failed(&mut vague, Failure::RateLimited, T0, 0, t1);
    failed(&mut vague, Failure::Network("x".into()), T0, 0, t1);
    check!(
        !has(
            &vague.handle(looked(Some(facts(PlanVerdict::Unclear)), t1)),
            is_began
        ) && *vague.state() == FetchState::RateLimited,
        "plan facts that aren't clear, no \"no limits\": not no plan"
    );
    // a paid plan is never overruled by Claude Code's "no limits"
    let mut paid = reading_machine();
    failed(&mut paid, Failure::RateLimited, T0, 0, t1);
    failed(&mut paid, Failure::NoLimits, T0, 0, t1);
    check!(
        !has(
            &paid.handle(looked(Some(facts(PlanVerdict::Paid)), t1)),
            is_began
        ) && *paid.state() == FetchState::RateLimited
            && paid.no_plan_since().is_none(),
        "a plan in the profile reply, Claude Code saying no limits: not no plan"
    );
    // facts that are fresh are judged at once, without a second look
    let mut fresh = reading_machine();
    fresh.handle(looked(Some(facts(PlanVerdict::Unclear)), T0));
    failed(&mut fresh, Failure::RateLimited, T0, 0, t1);
    let fresh_end = failed(&mut fresh, Failure::NoLimits, T0, 0, t1);
    check!(
        !has(&fresh_end, is_look_up_plan)
            && has(&fresh_end, is_began)
            && *fresh.state() == FetchState::NoPlan,
        "recent plan facts and Claude Code's \"no limits\": judged at once"
    );
    // older facts are looked at again
    let mut older = reading_machine();
    older.handle(looked(Some(facts(PlanVerdict::Unclear)), T0));
    failed(&mut older, Failure::RateLimited, T0, 0, at(700.0));
    check!(
        has(
            &failed(&mut older, Failure::NoLimits, T0, 0, at(700.0)),
            is_look_up_plan
        ) && *older.state() == FetchState::RateLimited,
        "plan facts older than ten minutes: the profile is looked at again"
    );
}

#[test]
fn the_profile_alone_can_say_no_plan_and_numbers_outrank_it() {
    let t1 = at(2.0);
    let mut alone = reading_machine();
    check!(
        has(
            &alone.handle(looked(Some(facts(PlanVerdict::None)), T0)),
            is_began
        ) && *alone.state() == FetchState::NoPlan
            && alone.no_plan_since() == Some(T0),
        "the profile says neither Max nor Pro: no plan"
    );
    check!(
        failed(&mut alone, Failure::RateLimited, T0, 0, t1) == [Action::Save]
            && *alone.state() == FetchState::NoPlan
            && alone.no_plan_since() == Some(T0)
            && alone.backoff() == 0.0
            && !alone.failing(),
        "the usage read that was under way failing after it changes nothing: Claude Code isn't asked, still no plan, no backoff"
    );
    // numbers that were read outrank a profile reply that raced them
    let mut raced = reading_machine();
    answer(
        &mut raced,
        Some(reading(
            None,
            Some(30.0),
            T0,
            Some(at(86400.0)),
            Source::Endpoint,
        )),
        Some("k1"),
        T0,
        0,
        T0,
    );
    check!(
        *raced.state() == FetchState::Ok
            && !has(
                &raced.handle(looked(Some(facts(PlanVerdict::None)), T0)),
                is_began
            )
            && *raced.state() == FetchState::Ok,
        "numbers read this moment: a profile reply saying none doesn't take them away"
    );
}

#[test]
fn while_there_is_no_plan_only_the_profile_is_looked_at_once_an_hour() {
    let mut np = reading_machine();
    np.handle(looked(Some(facts(PlanVerdict::None)), T0));
    check!(
        tick(&mut np, at(300.0)) == [Action::Save]
            && tick(&mut np, at(1800.0)) == [Action::Save]
            && tick(&mut np, at(3599.0)) == [Action::Save],
        "no plan: no read at the interval (300 s), none for the first hour"
    );
    let hour = tick(&mut np, at(3600.0));
    check!(
        hour == [Action::LookUpPlan(req("k1", 0, at(3600.0))), Action::Save]
            && !has(&hour, is_fetch)
            && np.in_flight()
            && np.next_plan_check() == at(7200.0),
        format!("at the hour only the profile is looked at: {hour:?}")
    );
    check!(
        tick(&mut np, at(3700.0)) == [Action::Save],
        "and not again while that look is under way"
    );
    check!(
        np.handle(looked(Some(facts(PlanVerdict::None)), at(3601.0))) == [Action::Save]
            && *np.state() == FetchState::NoPlan
            && np.no_plan_since() == Some(T0)
            && !np.in_flight()
            && np.next_plan_check() == at(3601.0 + 3600.0),
        "still no plan at the look: the same \"since\", the next look in an hour"
    );
    // a failed look: tried again in five minutes
    let at2 = at(3601.0 + 3600.0);
    tick(&mut np, at2);
    np.handle(looked(None, at2 + 1.0));
    check!(
        *np.state() == FetchState::NoPlan
            && np.next_plan_check() == at2 + 1.0 + 300.0
            && !np.in_flight(),
        "a look that failed: no plan stays, tried again in five minutes"
    );
    // Refresh now looks at once (it reads the sign-in again first, then only the profile is asked)
    np.handle(Event::RefreshRequested {});
    let refresh_tick = tick(&mut np, at2 + 10.0);
    check!(
        np.next_plan_check() != DISTANT_PAST
            && np.rewrite_due()
            && has(&refresh_tick, is_read_sign_in)
            && !has(&refresh_tick, is_fetch),
        format!("Refresh now: the sign-in is read again at the next tick: {refresh_tick:?}")
    );
    let refresh_ask = sign_in(&mut np, token(), 0, at2 + 11.0);
    check!(
        has(&refresh_ask, is_look_up_plan) && !has(&refresh_ask, is_fetch),
        format!("then the profile is looked at, not the usage: {refresh_ask:?}")
    );
    np.handle(looked(Some(facts(PlanVerdict::None)), at2 + 12.0));
    // a plan again: normal reads at once
    np.handle(Event::Written {});
    let back_at = at2 + 20.0;
    let back = np.handle(looked(Some(facts(PlanVerdict::Paid)), back_at));
    check!(
        back.first() == Some(&Action::PlanBack)
            && back.contains(&Action::Tick)
            && *np.state() == FetchState::Idle
            && np.no_plan_since().is_none()
            && np.next_fetch() == DISTANT_PAST
            && np.rewrite_due(),
        "a plan seen again: back to normal at once"
    );
    check!(
        has(&tick(&mut np, back_at), is_fetch) || has(&tick(&mut np, back_at), is_read_sign_in),
        "and the next tick reads the usage"
    );
}

#[test]
fn plan_facts_of_another_account_or_sign_in_judge_nothing() {
    let t1 = at(2.0);
    // the sign-in's account changed: the facts are the old account's
    let mut other = reading_machine();
    other.handle(looked(Some(facts(PlanVerdict::None)), T0));
    folder_looked(&mut other, true, Some(pat()), t1);
    check!(
        *other.state() == FetchState::Idle
            && other.no_plan_since().is_none()
            && other.plan_facts().is_none()
            && other.next_fetch() == DISTANT_PAST,
        "the folder signed in to another account: no plan is forgotten, read afresh"
    );
    // a reply for another sign-in is dropped
    let mut wrong_key = reading_machine();
    check!(
        wrong_key.handle(looked_with(Some(facts(PlanVerdict::None)), T0, "k9", 0)) == []
            && *wrong_key.state() == FetchState::Idle,
        "plan facts of another sign-in's key: dropped"
    );
    let mut old_gen = reading_machine();
    check!(
        old_gen.handle(looked_with(Some(facts(PlanVerdict::None)), T0, "k1", 5)) == []
            && *old_gen.state() == FetchState::Idle,
        "plan facts of an old generation: dropped"
    );
    // numbers coming back end it
    let mut nums = reading_machine();
    nums.handle(looked(Some(facts(PlanVerdict::None)), T0));
    let got = nums.handle(Event::Numbers {
        usage: reading(Some(5.0), Some(9.0), T0, None, Source::Endpoint),
        now: t1,
    });
    check!(
        *nums.state() == FetchState::Ok
            && nums.no_plan_since().is_none()
            && got.first() == Some(&Action::PlanBack),
        "numbers read: no plan ends"
    );
}

#[test]
fn a_saved_no_plan_is_adopted_and_looked_at_again_at_once() {
    let mut ad = machine();
    ad.handle(Event::AdoptNoPlan {
        since: at(-86400.0),
    });
    check!(
        *ad.state() == FetchState::NoPlan
            && ad.no_plan_since() == Some(at(-86400.0))
            && ad.next_plan_check() == DISTANT_PAST
            && !ad.failing(),
        "saved \"no plan\" is adopted at the start, its first day kept, looked at again at once"
    );
    let ad_tick = tick(&mut ad, T0);
    check!(
        ad_tick == [read_sign_in(0), Action::Save] && !has(&ad_tick, is_fetch),
        "its first tick reads the sign-in, never the usage"
    );
    // a reader that started on a saved "no plan" doesn't know the account yet: one reply for both
    let ad_ask = sign_in(&mut ad, token(), 0, T0);
    check!(
        ad_ask == [Action::KeepSignIn, Action::LookUp(req("k1", 0, T0))] && !has(&ad_ask, is_fetch),
        format!(
            "then the account and its plan are looked up in one reply, not the usage: {ad_ask:?}"
        )
    );
    // a lookup that failed in no plan: not stuck "in flight", looked at again in five minutes
    let ad_fail = lookup(&mut ad, None, "k1", T0, 0, None, at(1.0));
    check!(
        !ad.in_flight()
            && *ad.state() == FetchState::NoPlan
            && ad.next_plan_check() == at(1.0 + 300.0)
            && ad_fail == [Action::Save],
        "a failed account lookup while there is no plan: not in flight, no plan stays, tried again in five minutes"
    );
    let ad_again = tick(&mut ad, at(1.0 + 300.0));
    check!(
        has(&ad_again, is_look_up) || has(&ad_again, is_look_up_plan),
        format!("and it is looked at then: {ad_again:?}")
    );
    // once the account is known, only the plan is asked
    let mut known = machine();
    known.handle(Event::AdoptNoPlan { since: T0 });
    tick(&mut known, T0);
    sign_in(&mut known, token(), 0, T0);
    lookup(
        &mut known,
        Some("mo@example.com"),
        "k1",
        T0,
        0,
        None,
        at(1.0),
    );
    check!(
        !known.in_flight(),
        "an account found while there is no plan ends the look that asked for it"
    );
    known.handle(looked_with(
        Some(facts(PlanVerdict::None)),
        at(2.0),
        "k1",
        0,
    ));
    known.handle(Event::RefreshRequested {});
    tick(&mut known, at(10.0));
    let known_ask = sign_in(&mut known, token(), 0, at(10.0));
    check!(
        has(&known_ask, is_look_up_plan) && !has(&known_ask, is_look_up),
        "a known account in no plan: only the plan is looked at"
    );
}

#[test]
fn no_plan_meets_a_lapsed_sign_in_no_sign_in_and_a_moved_folder() {
    let t1 = at(2.0);
    // a lapsed sign-in while there is no plan is an expired one: its own words and renewal, the first day kept
    let mut lapsed = machine();
    lapsed.handle(Event::AdoptNoPlan { since: T0 });
    tick(&mut lapsed, T0);
    let lapsed_out = sign_in(&mut lapsed, token_key("k1", Some(at(-60.0))), 0, T0);
    check!(
        lapsed_out == [Action::KeepSignIn, Action::Save, Action::ConsiderRenew]
            && *lapsed.state() == FetchState::Expired
            && lapsed.no_plan_since() == Some(T0)
            && !lapsed.in_flight(),
        "a lapsed sign-in while there is no plan: expired (renewal considered), the first day kept"
    );
    // once it is renewed, a profile reply that says no plan goes back to "no plan" with the first day
    let mut renewed = lapsed.clone();
    renewed.handle(Event::RenewEnded {
        note: String::new(),
        generation: 0,
    });
    check!(
        renewed.next_plan_check() == DISTANT_PAST,
        "a renewal that ended: the plan is looked at again at once"
    );
    let back_none = renewed.handle(looked(Some(facts(PlanVerdict::None)), at(120.0)));
    check!(
        *renewed.state() == FetchState::NoPlan
            && renewed.no_plan_since() == Some(T0)
            && has(&back_none, is_began),
        format!("and no plan again, with the first day it had: {back_none:?}")
    );
    let mut paid_after = lapsed.clone();
    paid_after.handle(looked(Some(facts(PlanVerdict::Paid)), at(120.0)));
    check!(
        paid_after.no_plan_since().is_none() && *paid_after.state() == FetchState::Expired,
        "a plan seen while expired: no first day kept"
    );
    // no sign-in at all while there is no plan: that is the state ("no sign-in")
    let mut gone = machine();
    gone.handle(Event::AdoptNoPlan { since: T0 });
    tick(&mut gone, T0);
    sign_in(&mut gone, SignInRead::NotFound {}, 0, T0);
    check!(
        *gone.state() == FetchState::NoLogin && gone.no_plan_since().is_none(),
        "no sign-in any more: the sign-in state shows, no first day kept"
    );
    // the folder moved: no plan is forgotten, and the state goes with it
    let mut moved = reading_machine();
    moved.handle(looked(Some(facts(PlanVerdict::None)), T0));
    moved.handle(Event::FolderMoved { now: t1 });
    check!(
        *moved.state() == FetchState::Idle
            && moved.no_plan_since().is_none()
            && moved.plan_facts().is_none(),
        "the folder moved: not \"no plan\" any more (no state left without its day)"
    );
}

#[test]
fn a_status_line_after_the_first_day_ends_no_plan_an_older_one_does_not() {
    let status_line = |read_at: Epoch| {
        reading(
            Some(3.0),
            Some(4.0),
            read_at,
            None,
            Source::Other("status line".into()),
        )
    };
    let mut via_line = reading_machine();
    via_line.handle(looked(Some(facts(PlanVerdict::None)), at(100.0)));
    let mut with_resets = status_line(at(50.0));
    with_resets.five_hour_resets = Some(at(7200.0));
    let old_line = tick_line(&mut via_line, at(160.0), Some(with_resets));
    check!(
        via_line.usage().is_none()
            && *via_line.state() == FetchState::NoPlan
            && !has(&old_line, is_numbers_taken),
        "a status line older than the look: no numbers, still no plan"
    );
    let mut newer = status_line(at(190.0));
    newer.five_hour_resets = Some(at(7200.0));
    let new_line = tick_line(&mut via_line, at(200.0), Some(newer));
    check!(
        *via_line.state() == FetchState::Ok
            && via_line.usage().and_then(|u| u.five_hour) == Some(3.0)
            && via_line.no_plan_since().is_none()
            && new_line.first() == Some(&Action::PlanBack),
        format!("a status line newer than the first day and the last look: its numbers are taken, no plan ends: {new_line:?}")
    );
}

#[test]
fn refresh_a_changed_record_and_a_renewal_look_at_the_plan_at_once() {
    let events: Vec<(&str, Event)> = vec![
        ("Refresh now", Event::RefreshRequested {}),
        ("read now", Event::ReadNow {}),
        (
            "a changed sign-in record",
            Event::SignInRecordChanged {
                now: at(7200.0),
                floor: 0.0,
            },
        ),
        (
            "a renewal that ended",
            Event::RenewEnded {
                note: String::new(),
                generation: 0,
            },
        ),
    ];
    for (what, event) in events {
        let mut w = reading_machine();
        w.handle(looked(Some(facts(PlanVerdict::None)), T0));
        tick(&mut w, at(1800.0)); // (nothing: the hour isn't up)
        w.handle(event);
        check!(
            w.next_plan_check() == DISTANT_PAST,
            format!("no plan: {what} looks at the plan at once")
        );
    }
}

#[test]
fn after_a_sign_in_switch_the_old_accounts_plan_facts_judge_nothing() {
    let mut sw = machine();
    folder_looked(&mut sw, true, Some(pat()), T0);
    tick(&mut sw, T0);
    sign_in(&mut sw, token(), 1, T0);
    let old_acct = lookup(
        &mut sw,
        Some("old@example.com"),
        "k1",
        T0,
        1,
        Some("new@example.com"),
        at(1.0),
    );
    check!(
        old_acct.contains(&Action::SignInNotThereYet),
        "the lookup named the old account after a switch: not there yet"
    );
    let old_facts = sw.handle(looked_with(
        Some(facts(PlanVerdict::None)),
        at(1.0),
        "k1",
        1,
    ));
    check!(
        !has(&old_facts, is_began)
            && *sw.state() != FetchState::NoPlan
            && sw.plan_facts().is_none(),
        "its plan facts are the old account's: dropped, not no plan"
    );
    lookup(
        &mut sw,
        Some("new@example.com"),
        "k1",
        T0,
        1,
        Some("new@example.com"),
        at(60.0),
    );
    let new_facts = sw.handle(looked_with(
        Some(facts(PlanVerdict::None)),
        at(60.0),
        "k1",
        1,
    ));
    check!(
        has(&new_facts, is_began) && *sw.state() == FetchState::NoPlan,
        "then the new account's facts judge it"
    );
}

// -- carrying credits between readings ----------------------------------------------------------

#[test]
fn carry_credits_stamps_a_rise_and_keeps_the_old_stamp_otherwise() {
    let old = Credits {
        spent_at: Some(at(-100.0)),
        ..credits(3, 0, 50)
    };
    // the amount rose by more than a thousandth: stamped now
    let up = carry_credits(Some(credits(4, 0, 50)), Some(&old), T0).unwrap();
    check!(up.spent_at == Some(T0), "credits that went up: stamped now");
    // the same amount, or a rise of a thousandth: the old stamp kept
    let same = carry_credits(Some(credits(3, 0, 50)), Some(&old), T0).unwrap();
    check!(
        same.spent_at == Some(at(-100.0)),
        "credits that did not move: the old stamp kept"
    );
    let milli = carry_credits(Some(credits(3001, 3, 50)), Some(&old), T0).unwrap();
    check!(
        milli.spent_at == Some(at(-100.0)),
        "a rise of exactly a thousandth is no rise"
    );
    let a_bit = carry_credits(Some(credits(30011, 4, 50)), Some(&old), T0).unwrap();
    check!(
        a_bit.spent_at == Some(T0),
        "more than a thousandth is a rise"
    );
    // no old: no stamp; none new: none
    check!(
        carry_credits(Some(credits(3, 0, 50)), None, T0)
            .unwrap()
            .spent_at
            .is_none(),
        "no earlier credits: no stamp"
    );
    check!(
        carry_credits(None, Some(&old), T0).is_none(),
        "no new credits: none"
    );
}

// -- the parsers: Anthropic's usage replies, the profile reply, Claude Code's own answer ---------

use agent_usage_model::claude::usage::{
    account_id, email, from_api, from_claude_code_output, organization_id, percent,
};

fn api(body: &str) -> Option<Usage> {
    from_api(
        &serde_json::from_str(body).ok()?,
        T0,
        Source::Other("test source".into()),
    )
}

fn api_credits(tail: &str) -> Option<Credits> {
    api(&format!(r#"{{"seven_day":{{"utilization":10}},{tail}}}"#))?.credits
}

fn money(minor: i64) -> String {
    format!(r#"{{"amount_minor":{minor},"currency":"USD","exponent":2}}"#)
}

fn dec(mantissa: i128, scale: u32) -> Option<agent_usage_model::decimal::Decimal> {
    agent_usage_model::decimal::Decimal::new(mantissa, scale)
}

#[test]
fn the_usage_reply_gives_both_limits_the_model_limit_and_the_credits() {
    let reply = concat!(
        r#"{"five_hour":{"utilization":7,"resets_at":"2099-01-01T00:00:00.000Z"},"seven_day":{"utilization":64,"resets_at":1800000000},"#,
        r#""limits":[{"kind":"weekly_scoped","percent":40,"resets_at":"2099-01-02T00:00:00Z","scope":{"model":{"display_name":"Fable"}}},{"kind":"session"}],"#,
        r#""spend":{"enabled":true,"used":{"amount_minor":420,"currency":"USD","exponent":2},"limit":{"amount_minor":5000}}}"#
    );
    let u = api(reply).unwrap();
    check!(
        u.five_hour == Some(7.0)
            && u.weekly == Some(64.0)
            && u.weekly_resets == Some(1_800_000_000.0)
            && u.fetched_at == T0
            && u.source == Source::Other("test source".into())
            && !u.no_five_hour,
        "the usage reply: both limits, a numeric reset, the caller's source name"
    );
    check!(
        u.scoped
            == [ScopedLimit {
                name: "Fable".into(),
                percent: Some(40.0),
                resets_at: parse_iso("2099-01-02T00:00:00Z"),
            }],
        "a model's own weekly limit"
    );
    let c = u.credits.unwrap();
    check!(
        c.used == dec(42, 1) && c.cap == dec(50, 0) && c.enabled,
        "usage credits (spend)"
    );
}

#[test]
fn credits_come_from_spend_then_from_extra_usage_each_amount_on_its_own() {
    let off = api_credits(
        r#""spend":{"enabled":false,"limit":null,"cap":null,"used":null,"percent":null,"severity":null,"balance":null,"auto_reload":null,"disabled_reason":null,"can_toggle":true},"extra_usage":{"is_enabled":false,"monthly_limit":null,"used_credits":null,"utilization":null,"currency":null,"decimal_places":null,"spend_limit_reached":false,"disabled_reason":null}"#,
    );
    check!(
        off.as_ref().is_some_and(|c| !c.enabled),
        "credits off (today's reply): there, not enabled"
    );
    let on = api_credits(&format!(
        r#""spend":{{"enabled":true,"used":{},"limit":{}}}"#,
        money(640),
        money(1000)
    ))
    .unwrap();
    check!(
        on.used == dec(64, 1)
            && on.cap == dec(10, 0)
            && on.currency.as_deref() == Some("USD")
            && !on.out,
        "on, a cap, 64%: $6.40 of $10"
    );
    let under_cap = api_credits(&format!(
        r#""spend":{{"enabled":true,"used":{},"cap":{}}}"#,
        money(800),
        money(1000)
    ))
    .unwrap();
    check!(
        under_cap.used == dec(8, 0) && under_cap.cap == dec(10, 0),
        "the cap under `cap`: the same"
    );
    let reached = api_credits(&format!(
        r#""spend":{{"enabled":true,"used":{},"limit":{}}},"extra_usage":{{"is_enabled":true,"spend_limit_reached":true}}"#,
        money(1000),
        money(1000)
    ))
    .unwrap();
    check!(
        reached.out,
        "on, the cap reached (spend_limit_reached): out"
    );
    let out_low = api_credits(&format!(
        r#""spend":{{"enabled":false,"disabled_reason":"out_of_credits","used":{},"limit":{}}}"#,
        money(300),
        money(1000)
    ))
    .unwrap();
    check!(
        out_low.out && out_low.used == dec(3, 0),
        "out of credits under the cap: still read, out"
    );
    let no_cap = api_credits(&format!(
        r#""spend":{{"enabled":true,"used":{},"limit":null}}"#,
        money(640)
    ))
    .unwrap();
    check!(
        no_cap.used == dec(64, 1) && no_cap.cap.is_none(),
        "on, no cap: the cap is not known"
    );
    let bare = api_credits(r#""spend":{"enabled":true}"#).unwrap();
    check!(
        bare.enabled && bare.used.is_none() && bare.cap.is_none(),
        "on with no amounts at all: no number made up"
    );
    // extra_usage alone: its amounts in units of 10^-decimal_places, only where that is given
    let extra = api_credits(
        r#""extra_usage":{"is_enabled":true,"monthly_limit":1000,"used_credits":640,"decimal_places":2,"currency":"USD","spend_limit_reached":false}"#,
    )
    .unwrap();
    check!(
        extra.used == dec(64, 1) && extra.cap == dec(10, 0),
        "extra_usage alone: used_credits and monthly_limit by decimal_places"
    );
    let no_unit =
        api_credits(r#""extra_usage":{"is_enabled":true,"monthly_limit":1000,"used_credits":640}"#)
            .unwrap();
    check!(
        no_unit.used.is_none() && no_unit.cap.is_none(),
        "extra_usage without decimal_places: no amounts taken"
    );
    let odd = api_credits(
        r#""extra_usage":{"is_enabled":true,"monthly_limit":1000,"used_credits":640,"decimal_places":2.5,"currency":"USD"}"#,
    )
    .unwrap();
    check!(
        odd.used.is_none() && odd.cap.is_none(),
        "extra_usage with a fractional decimal_places: no amounts"
    );
    let boolean = api_credits(
        r#""extra_usage":{"is_enabled":true,"monthly_limit":true,"used_credits":-5,"decimal_places":2,"currency":"USD"}"#,
    )
    .unwrap();
    check!(
        boolean.used.is_none() && boolean.cap.is_none(),
        "extra_usage's amounts as a boolean or below zero: none"
    );
    let no_code = api_credits(
        r#""extra_usage":{"is_enabled":true,"monthly_limit":1000,"used_credits":640,"decimal_places":2}"#,
    )
    .unwrap();
    check!(
        no_code.used.is_none(),
        "extra_usage without a currency: no amounts (no $ guessed)"
    );
    let both = api_credits(&format!(
        r#""spend":{{"enabled":true,"used":{},"limit":{}}},"extra_usage":{{"is_enabled":true,"monthly_limit":9999,"used_credits":9999,"decimal_places":2,"currency":"USD"}}"#,
        money(200),
        money(500)
    ))
    .unwrap();
    check!(
        both.used == dec(2, 0) && both.cap == dec(5, 0),
        "spend's money first: extra_usage's amounts only when spend gives none"
    );
    let half = api_credits(&format!(
        r#""spend":{{"enabled":true,"used":null,"limit":{}}},"extra_usage":{{"is_enabled":true,"used_credits":640,"decimal_places":2,"currency":"USD"}}"#,
        money(1000)
    ))
    .unwrap();
    check!(
        half.used == dec(64, 1) && half.cap == dec(10, 0),
        "spend.limit, spend.used null, extra_usage.used_credits: $6.40 of $10"
    );
    let half_euro = api_credits(&format!(
        r#""spend":{{"enabled":true,"used":null,"limit":{}}},"extra_usage":{{"is_enabled":true,"used_credits":640,"decimal_places":2,"currency":"EUR"}}"#,
        money(1000)
    ))
    .unwrap();
    check!(
        half_euro.used.is_none() && half_euro.cap == dec(10, 0),
        "the same with extra_usage in another currency: never mixed, the cap alone"
    );
    let empty_spend = api_credits(
        r#""spend":{},"extra_usage":{"is_enabled":true,"monthly_limit":1000,"used_credits":640,"decimal_places":2,"currency":"USD"}"#,
    )
    .unwrap();
    check!(
        empty_spend.enabled && empty_spend.used == dec(64, 1) && empty_spend.cap == dec(10, 0),
        "spend there but empty: extra_usage's on and amounts"
    );
    let empty_off = api_credits(r#""spend":{},"extra_usage":{"is_enabled":false}"#);
    check!(
        !matches!(empty_off, Some(ref c) if c.enabled),
        "spend empty, extra_usage off: not enabled"
    );
    // JPY (no minor digits) and an exponent of 3
    let yen = api_credits(
        r#""spend":{"enabled":true,"used":{"amount_minor":640,"currency":"JPY","exponent":0},"limit":{"amount_minor":1000,"currency":"JPY","exponent":0}}"#,
    )
    .unwrap();
    check!(
        yen.used == dec(640, 0)
            && yen.cap == dec(1000, 0)
            && yen.currency.as_deref() == Some("JPY"),
        "JPY, exponent 0: 640 of 1000"
    );
    let milli = api_credits(&format!(
        r#""spend":{{"enabled":true,"used":{{"amount_minor":6400,"currency":"USD","exponent":3}},"limit":{}}}"#,
        money(1000)
    ))
    .unwrap();
    check!(
        milli.used == dec(64, 1) && milli.cap == dec(10, 0),
        "an exponent of 3: 6.40 of 10"
    );
}

#[test]
fn the_other_usage_reply_shapes_and_the_small_readers() {
    let ultra = r#"{"limits":[{"type":"seven_day","percent":12,"resets_at":"2099-01-01T00:00:00Z","kind":"weekly"}]}"#;
    let v = api(ultra).unwrap();
    check!(
        v.weekly == Some(12.0) && v.five_hour.is_none() && v.no_five_hour,
        "the limits[] variant, a plan with no 5-hour limit (Ultra)"
    );
    check!(
        api("{}").is_none() && api("nope").is_none(),
        "no limit or not JSON: nothing"
    );
    check!(
        percent(json!({"used_percentage": 33}).as_object().unwrap()) == Some(33.0)
            && percent(json!({}).as_object().unwrap()).is_none(),
        "the percent under its several names"
    );
    let profile = json!({"account":{"uuid":"x","email_address":"ann@example.com"},"organization":{"name":"o"}});
    check!(
        email(&profile).as_deref() == Some("ann@example.com")
            && email(&json!({"a":[{"email":"no-at"}]})).is_none(),
        "the profile reply's address, wherever it sits"
    );
    check!(
        account_id(&profile).as_deref() == Some("x")
            && account_id(&json!({"account":{"uuid":""}})).is_none()
            && account_id(&json!({"organization":{"uuid":"o"}})).is_none(),
        "the profile reply's account id: account.uuid only (never the organisation's), none when empty"
    );
    check!(
        organization_id(&json!({"account":{"uuid":"x"},"organization":{"uuid":"o-1","name":"o"}})).as_deref()
            == Some("o-1")
            && organization_id(&profile).is_none()
            && organization_id(&json!({"organization":{"uuid":""}})).is_none()
            && organization_id(&json!({"account":{"uuid":"a"}})).is_none(),
        "the profile reply's organisation id: organization.uuid only (never the account's), none when empty or missing"
    );
}

/// Claude Code's output: an init line, a line that is not JSON, the answer, a result line.
fn claude_output(limits: Option<&str>, id: &str, subtype: &str) -> String {
    let body = limits.map_or(String::new(), |l| {
        format!(r#","response":{{"session":{{}},"rate_limits":{l}}}"#)
    });
    format!(
        "{{\"type\":\"system\",\"subtype\":\"init\"}}\nnot json at all\n{{\"type\":\"control_response\",\"response\":{{\"subtype\":\"{subtype}\",\"request_id\":\"{id}\"{body}}}}}\n{{\"type\":\"result\"}}\n"
    )
}

fn cc(limits: &str) -> Option<Usage> {
    from_claude_code_output(
        &claude_output(Some(limits), "u1", "success"),
        "u1",
        T0,
        Source::Other("s".into()),
    )
}

#[test]
fn claude_codes_own_answer_is_the_endpoints_body() {
    let full = claude_output(
        Some(
            r#"{"five_hour":{"utilization":30,"utilization_precise":30.2,"resets_at":"2099-01-01T00:00:00Z"},"seven_day":{"utilization":45,"resets_at":"2099-01-02T00:00:00Z"},"model_scoped":[{"display_name":"Fable","utilization":40,"utilization_precise":40.1,"resets_at":"2099-01-02T00:00:00Z"}],"extra_usage":{"is_enabled":true,"monthly_limit":5000,"used_credits":1250,"decimal_places":2,"currency":"USD"}}"#,
        ),
        "u1",
        "success",
    );
    let u = from_claude_code_output(&full, "u1", T0, Source::ClaudeCode).unwrap();
    check!(
        u.five_hour == Some(30.0)
            && u.weekly == Some(45.0)
            && u.five_hour_resets == parse_iso("2099-01-01T00:00:00Z")
            && u.source == Source::ClaudeCode
            && u.fetched_at == T0
            && !u.no_five_hour,
        "Claude Code's answer: both limits, their resets, the source named, the time of the read"
    );
    check!(
        u.scoped
            == [ScopedLimit {
                name: "Fable".into(),
                percent: Some(40.0),
                resets_at: parse_iso("2099-01-02T00:00:00Z"),
            }],
        "the model limits from model_scoped"
    );
    let c = u.credits.unwrap();
    check!(
        c.enabled
            && c.used == dec(125, 1)
            && c.cap == dec(50, 0)
            && c.currency.as_deref() == Some("USD")
            && !c.out,
        "the credits from extra_usage"
    );

    let session_limits = r#""limits":[{"kind":"session","group":"session","percent":0,"resets_at":null},{"kind":"weekly_all","group":"weekly","percent":12,"resets_at":"2099-01-02T00:00:00Z"}]"#;
    let week = r#""seven_day":{"utilization":12,"resets_at":"2099-01-02T00:00:00Z"}"#;
    let idle = cc(&format!(r#"{{"five_hour":null,{week},{session_limits}}}"#)).unwrap();
    check!(
        idle.five_hour == Some(0.0)
            && idle.five_hour_resets.is_none()
            && idle.weekly == Some(12.0)
            && !idle.no_five_hour
            && idle.scoped.is_empty(),
        "five_hour null, a session limit listed: an idle window, 0% with no reset"
    );
    let null = cc(&format!(
        r#"{{"five_hour":{{"utilization":null,"resets_at":null}},{week},{session_limits}}}"#
    ))
    .unwrap();
    check!(
        null.five_hour == Some(0.0) && null.five_hour_resets.is_none(),
        "a five_hour with no number and no reset: idle, 0%"
    );
    let no_reset = cc(&format!(
        r#"{{"five_hour":{{"utilization":30}},{week},{session_limits}}}"#
    ))
    .unwrap();
    check!(
        no_reset.five_hour == Some(30.0) && no_reset.five_hour_resets.is_none(),
        "a real five-hour number with no resets_at: kept, not turned into 0"
    );
    let bare = cc(&format!("{{{week}}}")).unwrap();
    check!(
        bare.five_hour.is_none() && bare.weekly == Some(12.0) && !bare.no_five_hour,
        "no limits[] and no five_hour: the five-hour limit has no number (not 0)"
    );
    let empty_limits = cc(&format!(r#"{{{week},"limits":[]}}"#)).unwrap();
    check!(
        empty_limits.five_hour.is_none(),
        "an empty limits[]: no number either"
    );
    let ultra_null = cc(&format!(
        r#"{{"five_hour":null,{week},"limits":[{{"kind":"weekly_all","group":"weekly","percent":12,"resets_at":"2099-01-02T00:00:00Z"}}]}}"#
    ))
    .unwrap();
    check!(
        ultra_null.five_hour.is_none() && ultra_null.no_five_hour,
        "five_hour null and no session limit listed (Ultra's real answer): no 5-hour limit"
    );
    let ultra = cc(r#"{"limits":[{"type":"seven_day","percent":12,"resets_at":"2099-01-01T00:00:00Z","kind":"weekly"}]}"#).unwrap();
    check!(
        ultra.weekly == Some(12.0) && ultra.five_hour.is_none() && ultra.no_five_hour,
        "limits[] with no session limit: no 5-hour limit, as the endpoint's body says"
    );
    let limits = cc(
        r#"{"five_hour":{"utilization":5,"resets_at":"2099-01-01T00:00:00Z"},"seven_day":{"utilization":6,"resets_at":"2099-01-02T00:00:00Z"},"limits":[{"kind":"weekly_scoped","percent":9,"resets_at":"2099-01-02T00:00:00Z","scope":{"model":{"display_name":"Opus"}}}],"model_scoped":[{"display_name":"Fable","utilization":1}]}"#,
    )
    .unwrap();
    check!(
        limits
            .scoped
            .iter()
            .map(|s| s.name.as_str())
            .collect::<Vec<_>>()
            == ["Opus"],
        "limits[]'s model limits win over model_scoped"
    );
    // no answer: an error answer, rate_limits null or without numbers, another request's answer, no answer line, junk
    let none = |output: &str| {
        from_claude_code_output(output, "u1", T0, Source::Other("s".into())).is_none()
    };
    check!(
        none(&claude_output(None, "u1", "error"))
            && none(&claude_output(Some("null"), "u1", "success"))
            && none(&claude_output(Some("{}"), "u1", "success"))
            && none(&claude_output(Some(r#"{"seven_day":{}}"#), "u1", "success"))
            && none(&claude_output(Some(r#"{"seven_day":{"utilization":1}}"#), "other", "success"))
            && none("")
            && none("{\"type\":\"result\"}\n")
            && none("garbage"),
        "an error answer, rate_limits null or empty, another request's answer, none, junk: no numbers"
    );
}
