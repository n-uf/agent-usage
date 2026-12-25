//! The provider adapters against fake programs and made-up files. Never a real `claude`, `agy`,
//! Codex folder or home.
#![cfg(all(
    feature = "provider-claude",
    feature = "provider-codex",
    feature = "provider-antigravity"
))]

mod common;

use agent_usage_collect::providers::antigravity::AntigravitySource;
use agent_usage_collect::providers::claude::{ClaudeFolder, ClaudeSource};
use agent_usage_collect::providers::{claude, codex, discover};
use agent_usage_collect::reader_v2::{refresh, Collected, RefreshPolicy};
use agent_usage_collect::store_v2::read_record;
use agent_usage_collect::wire_v2;
use agent_usage_model::v2::{
    seat_key, CheckOutcome, MeterState, RefreshDisposition, TimeBasis, Timestamp, VerifiedIdentity,
};
use common::{fake_claude, FakeClock, TempDir, NOW};
use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

fn account(organization: &str) -> Value {
    json!({"oauthAccount": {
        "accountUuid": "acct-1", "organizationUuid": organization,
        "emailAddress": "ann@example.com", "organizationName": "Side Lab",
    }})
}

/// A home with a signed-in folder, `.claude-work`, that the fake `claude` runs on.
struct Home {
    dir: TempDir,
}

impl Home {
    fn new(name: &str, mode: &str) -> Home {
        let h = Home {
            dir: TempDir::new(name),
        };
        fs::create_dir(h.work()).unwrap();
        fs::write(h.work().join("mode"), mode).unwrap();
        fs::write(h.work().join(".claude.json"), account("org-1").to_string()).unwrap();
        h
    }
    fn path(&self) -> &Path {
        self.dir.path()
    }
    fn work(&self) -> PathBuf {
        self.path().join(".claude-work")
    }
    fn source(&self) -> ClaudeSource {
        let folder = ClaudeFolder::new(self.path(), Some(&self.work()));
        let mut s = ClaudeSource::new(folder, fake_claude());
        s.timeout = Duration::from_secs(10);
        s.grace = Duration::from_millis(300);
        s.base_environment = Some(environment());
        s
    }
    fn collect(&self) -> Collected {
        self.source().collect(&*FakeClock::new(NOW))
    }
    fn runs(&self) -> usize {
        fs::read_to_string(self.work().join("runs.txt")).map_or(0, |s| s.lines().count())
    }
}

fn environment() -> BTreeMap<String, String> {
    [
        ("HOME", "/nowhere"),
        ("PATH", "/usr/bin:/bin"),
        ("BROWSER", "open"),
        ("SECRET_TOKEN", "sk-Sample0Token"),
    ]
    .map(|(k, v)| (k.to_string(), v.to_string()))
    .into()
}

// -- Claude ----------------------------------------------------------------------------------------

#[test]
fn a_reading_carries_the_seat_all_three_points_agree_on() {
    let h = Home::new("claude-ok", "ok");
    let got = h.collect();
    assert_eq!(got.check.outcome, CheckOutcome::Ok);
    let seat = seat_key("anthropic", "acct-1", Some("org-1")).unwrap();
    assert_eq!(got.seat_key, Some(seat));
    assert_eq!(got.verified_identity, Some(VerifiedIdentity::Bracketed));
    assert_eq!(got.windows.len(), 2);
    assert!(got
        .windows
        .iter()
        .all(|w| w.time_basis == TimeBasis::Capture && w.source == "claude_code"));
    // the home is the folder's, whatever the environment says
    let env = fs::read_to_string(h.work().join("env.txt")).unwrap();
    assert!(env.contains(&format!("HOME={}\n", h.path().display())));
    assert!(!env.contains("SECRET_TOKEN"));
}

#[test]
fn who_it_is_may_come_after_the_numbers() {
    let h = Home::new("claude-late", "late_init");
    assert!(h.collect().seat_key.is_some());
}

#[test]
fn a_reading_nobody_can_attribute_is_the_callers_own() {
    for (name, prepare) in [
        ("never says who it is", "never_init"),
        ("no record", "ok"),
        ("a twin", "ok"),
    ] {
        let h = Home::new("claude-unverified", prepare);
        match name {
            "no record" => fs::remove_file(h.work().join(".claude.json")).unwrap(),
            "a twin" => {
                // another folder, with the same labels on another organization
                let twin = h.path().join(".claude-twin");
                fs::create_dir(&twin).unwrap();
                fs::write(twin.join(".claude.json"), account("org-2").to_string()).unwrap();
            }
            _ => {}
        }
        let got = h.collect();
        assert_eq!(got.check.outcome, CheckOutcome::Ok, "{name}");
        assert_eq!(got.seat_key, None, "{name}");
        assert_eq!(got.verified_identity, None, "{name}");
        assert!(!got.identity_changed, "{name}");
        assert!(!got.windows.is_empty(), "{name}: to show locally");
    }
}

#[test]
fn another_accounts_answer_is_dropped() {
    // the folder signs in elsewhere while claude runs
    let h = Home::new("claude-switch", "ok");
    fs::write(
        h.work().join("switch-to.json"),
        account("org-2").to_string(),
    )
    .unwrap();
    let got = h.collect();
    assert!(got.windows.is_empty() && got.seat_key.is_none());
    assert_eq!(got.check.failure_stage.as_deref(), Some("identity"));
    assert!(got.identity_changed);
    // claude runs on another account than the folder names
    let h = Home::new("claude-mismatch", "ok");
    let mut other = account("org-1");
    other["oauthAccount"]["organizationName"] = json!("Team Org");
    fs::write(h.work().join(".claude.json"), other.to_string()).unwrap();
    let got = h.collect();
    assert!(got.windows.is_empty() && got.identity_changed);
}

#[test]
fn a_claude_refresh_without_a_proven_seat_files_nothing() {
    let twin = |h: &Home| {
        let twin = h.path().join(".claude-twin");
        fs::create_dir(&twin).unwrap();
        fs::write(twin.join(".claude.json"), account("org-2").to_string()).unwrap();
    };
    let never_says = |h: &Home| fs::write(h.work().join("mode"), "never_init").unwrap();
    let switches = |h: &Home| {
        let to = account("org-2").to_string();
        fs::write(h.work().join("switch-to.json"), to).unwrap();
    };
    let signs_out = |h: &Home| fs::write(h.work().join("switch-to.json"), "{}").unwrap();
    let another = |h: &Home| {
        let mut other = account("org-1");
        other["oauthAccount"]["organizationName"] = json!("Team Org");
        fs::write(h.work().join(".claude.json"), other.to_string()).unwrap();
    };
    type Prepare<'a> = &'a dyn Fn(&Home);
    let cases: [(&str, Prepare, bool); 5] = [
        ("a twin", &twin, false),
        ("never says who it is", &never_says, false),
        ("switches", &switches, true),
        ("signs out", &signs_out, true),
        ("is another", &another, true),
    ];
    for (name, prepare, changed) in cases {
        // with no record there, and with one from before
        for seen_before in [false, true] {
            let h = Home::new("claude-nothing-filed", "ok");
            let (root, locks) = (h.path().join("root"), h.path().join("locks"));
            fs::create_dir(&locks).unwrap();
            let ask = |now: f64| {
                let request = json!({
                    "now": now, "ownerRoot": root, "lockRoot": locks, "timeoutSecs": 10,
                    "manual": true,
                    "source": {"kind": "claude_code", "claude": fake_claude(),
                               "configDir": h.work(), "home": h.path()},
                });
                wire_v2::refresh(&request).unwrap()
            };
            if seen_before {
                assert_eq!(ask(NOW - 60.0)["published"], true, "{name}");
            }
            let before = files(&root);
            prepare(&h);
            let got = ask(NOW);
            assert_eq!(files(&root), before, "{name}");
            assert_eq!(got["published"], false, "{name}: {got}");
            if changed {
                assert_eq!(got["degraded"], "identity_changed", "{name}: {got}");
                assert_eq!(got["refresh"], "failed", "{name}");
                assert_eq!(got["checks"][0]["failureStage"], "identity", "{name}");
            } else {
                assert_eq!(got["degraded"], Value::Null, "{name}: {got}");
                assert_eq!(got["seatKey"], Value::Null, "{name}");
                assert_eq!(got.get("verifiedIdentity"), None, "{name}");
                assert_eq!(got["automatedActionAllowed"], false, "{name}");
                assert_eq!(got["snapshot"]["windows"][0]["used"], "33", "{name}");
            }
        }
    }
}

/// Every file under `root`, with its bytes.
fn files(root: &Path) -> Vec<(PathBuf, Vec<u8>)> {
    let (mut out, mut left) = (Vec::new(), vec![root.to_path_buf()]);
    while let Some(p) = left.pop() {
        if p.is_dir() {
            left.extend(fs::read_dir(&p).unwrap().flatten().map(|e| e.path()));
        } else if p.exists() {
            out.push((p.clone(), fs::read(&p).unwrap()));
        }
    }
    out.sort();
    out
}

#[test]
fn an_answer_without_numbers_says_why() {
    use CheckOutcome::*;
    for (mode, outcome, stage) in [
        ("empty", Empty, None),
        ("no_plan", NoPlan, None),
        ("no_account", NoSignIn, None),
        ("error", InvalidResponse, None),
        ("crash", Unavailable, Some("exit")),
        ("silent", Unavailable, Some("timeout")),
    ] {
        let h = Home::new("claude-why", mode);
        let mut s = h.source();
        if mode == "silent" {
            s.timeout = Duration::from_millis(400);
        }
        let got = s.collect(&*FakeClock::new(NOW));
        assert_eq!(got.check.outcome, outcome, "{mode}");
        assert_eq!(got.check.failure_stage.as_deref(), stage, "{mode}");
        assert!(got.windows.is_empty() && got.credits.is_empty(), "{mode}");
    }
    let h = Home::new("claude-missing", "ok");
    let mut s = h.source();
    s.claude = h.path().join("no-such-claude");
    let got = s.collect(&*FakeClock::new(NOW));
    assert_eq!(got.check.failure_stage.as_deref(), Some("start"));
}

#[test]
fn an_empty_answer_leaves_the_last_reading_dated() {
    let h = Home::new("claude-refresh", "ok");
    let clock = FakeClock::new(NOW);
    let root = h.path().join("root");
    let locks = h.path().join("locks");
    fs::create_dir(&locks).unwrap();
    let source = h.source();
    let folder = source.folder.clone();
    let seat = folder.seat_key().unwrap();
    let policy = RefreshPolicy {
        manual: true,
        lock_root: Some(locks),
        ..RefreshPolicy::new(claude::SOURCE)
    };
    let ask = || {
        refresh(
            &root,
            &[],
            &seat,
            "claude",
            &policy,
            &*clock,
            &|| folder.still_on(&seat),
            || source.collect(&*clock),
        )
        .unwrap()
    };
    let first = ask();
    assert_eq!(first.result.refresh, RefreshDisposition::Refreshed);
    fs::write(h.work().join("mode"), "empty").unwrap();
    clock.set(NOW + 180.0);
    let second = ask();
    assert_eq!(second.result.refresh, RefreshDisposition::Failed);
    assert_eq!(second.result.checks[0].outcome, CheckOutcome::Empty);
    let shown = second.result.snapshot.unwrap();
    assert_eq!(shown.windows[0].age_seconds, 180);
    assert_eq!(h.runs(), 2);
}

#[test]
fn a_linked_folder_is_the_folder_it_leads_to() {
    let h = Home::new("claude-link", "ok");
    let link = h.path().join(".claude-linked");
    std::os::unix::fs::symlink(h.work(), &link).unwrap();
    let mut s = h.source();
    s.folder = ClaudeFolder::new(h.path(), Some(&link));
    let got = s.collect(&*FakeClock::new(NOW));
    assert_eq!(got.seat_key.unwrap(), h.source().folder.seat_key().unwrap());
}

#[test]
fn the_default_folder_keeps_its_record_in_the_home() {
    let h = Home::new("claude-default", "ok");
    fs::create_dir(h.path().join(".claude")).unwrap();
    fs::write(h.path().join(".claude.json"), account("org-9").to_string()).unwrap();
    let expected = seat_key("anthropic", "acct-1", Some("org-9")).ok();
    let named = h.path().join(".claude/");
    for dir in [None, Some(named.as_path())] {
        let f = ClaudeFolder::new(h.path(), dir);
        assert_eq!(f.config_dir(), None);
        assert_eq!(f.seat_key().ok(), expected);
    }
}

#[test]
fn a_record_is_a_file_and_not_a_link_or_a_pipe() {
    let h = Home::new("claude-record", "ok");
    let folder = ClaudeFolder::new(h.path(), Some(&h.work()));
    let record = h.work().join(".claude.json");
    assert!(folder.account().is_some());

    let elsewhere = h.path().join("elsewhere.json");
    fs::rename(&record, &elsewhere).unwrap();
    std::os::unix::fs::symlink(&elsewhere, &record).unwrap();
    assert_eq!(folder.account(), None);

    // and a pipe without a writer does not hold the read
    fs::remove_file(&record).unwrap();
    let made = std::process::Command::new("mkfifo").arg(&record).status();
    assert!(made.unwrap().success());
    assert_eq!(folder.account(), None);
}

// -- Codex -----------------------------------------------------------------------------------------

fn event(at: &str, limits: Value) -> String {
    json!({"timestamp": at, "type": "event_msg",
           "payload": {"type": "token_count", "info": {}, "rate_limits": limits}})
    .to_string()
}

fn limits(used: f64) -> Value {
    json!({"limit_id": "codex", "plan_type": "plus",
        "primary": {"used_percent": used, "window_minutes": 300, "resets_at": NOW as i64 + 3600},
        "secondary": {"used_percent": 12.5, "window_minutes": 10080, "resets_at": NOW as i64 + 400_000},
        "credits": {"has_credits": true, "unlimited": false, "balance": "7.50"}})
}

fn codex_home(name: &str, files: &[(&str, String)]) -> TempDir {
    let h = TempDir::new(name);
    for (path, text) in files {
        let p = h.path().join(".codex/sessions").join(path);
        fs::create_dir_all(p.parent().unwrap()).unwrap();
        fs::write(&p, text).unwrap();
        // written after the events in it, as Codex's are
        let at = std::time::UNIX_EPOCH + Duration::from_secs(NOW as u64);
        let file = fs::File::options().write(true).open(&p).unwrap();
        file.set_modified(at).unwrap();
    }
    h
}

fn collect_codex(h: &TempDir, now: f64) -> Collected {
    codex::collect(&codex::usual_folder(h.path()), &*FakeClock::new(now))
}

#[test]
fn an_old_session_is_as_old_as_its_event_however_often_it_is_found() {
    let old = "2027-01-11T08:00:00.500Z"; // four days before NOW
    let talk = json!({"type": "response_item", "payload": {"text": "say \"rate_limits\" to ann@example.com"}});
    let h = codex_home(
        "codex-old",
        &[(
            "2027/01/11/a.jsonl",
            format!("{talk}\nnot json\n{}\n", event(old, limits(41.0))),
        )],
    );
    let observed = Timestamp::parse(old).unwrap();
    for later in [0.0, 60.0, 3000.0] {
        // the file was written just now by its own clock, and that says nothing
        let got = collect_codex(&h, NOW + later);
        assert_eq!(got.check.outcome, CheckOutcome::Ok);
        assert_eq!(got.windows.len(), 2);
        for w in &got.windows {
            assert_eq!(w.observed_at, observed);
            assert_eq!(w.time_basis, TimeBasis::Source);
        }
        assert_eq!(got.check.checked_at.epoch(), NOW + later);
        let balance = got.credits[0].quantities.remaining.unwrap();
        assert_eq!(balance.to_string(), "7.50");
    }
    let got = collect_codex(&h, NOW);
    let seat = got.seat_key.unwrap();
    assert!(seat.as_str().starts_with("openai/local-"), "no id is known");
    assert_eq!(got.verified_identity, None);
    assert!(!format!("{:?}", (got.windows, got.credits)).contains("ann"));
}

#[test]
fn a_scan_through_the_exchange_moves_the_check_and_not_the_value() {
    let old = "2027-01-15T07:00:00Z";
    let h = codex_home("codex-scan", &[("a.jsonl", event(old, limits(41.0)))]);
    let folder = codex::usual_folder(h.path());
    let seat = codex::seat_key(&folder).unwrap();
    let locks = h.path().join("locks");
    fs::create_dir(&locks).unwrap();
    let policy = RefreshPolicy {
        lock_root: Some(locks),
        ..RefreshPolicy::new(codex::SOURCE)
    };
    let mut ages = Vec::new();
    for later in [0.0, 600.0] {
        let clock = FakeClock::new(NOW + later);
        let got = refresh(
            &h.path().join("root"),
            &[],
            &seat,
            "codex",
            &policy,
            &*clock,
            &|| true,
            || codex::collect(&folder, &*clock),
        )
        .unwrap();
        assert_eq!(got.result.checks[0].checked_at.epoch(), NOW + later);
        // nobody read an account's ids, and neither the file nor the answer says otherwise
        assert_eq!(got.to_value().get("verifiedIdentity"), None);
        let filed = read_record(&h.path().join("root"), &seat, "codex").unwrap();
        assert_eq!(filed.to_value().get("verifiedIdentity"), None);
        ages.push(got.result.snapshot.unwrap().windows[0].age_seconds);
    }
    assert_eq!(ages, [3600, 4200]);
}

#[test]
fn the_newest_event_wins_whatever_file_it_is_in() {
    let h = codex_home(
        "codex-many",
        &[
            (
                "2027/01/14/a.jsonl",
                [
                    event("2027-01-14T08:00:00Z", limits(10.0)),
                    event("2027-01-15T07:59:00Z", limits(50.0)),
                    event("2027-01-15T07:00:00Z", limits(40.0)),
                ]
                .join("\n"),
            ),
            (
                "2027/01/15/b.jsonl",
                [
                    event("2027-01-15T07:30:00Z", limits(45.0)),
                    // from a clock that is ahead, from nowhen, and of another kind
                    event("2027-01-15T09:00:00Z", limits(99.0)),
                    json!({"type": "event_msg", "payload": {"type": "token_count", "rate_limits": limits(98.0)}}).to_string(),
                    json!({"timestamp": "2027-01-15T07:59:30Z", "type": "session_meta", "payload": {"rate_limits": limits(97.0)}}).to_string(),
                    format!("{}\n", "x".repeat(3 << 20)),
                    event("2027-01-15T07:20:00Z", json!({"limit_id": "codex_mini",
                        "primary": {"used_percent": 3, "window_minutes": 300, "resets_at": NOW as i64 + 60},
                        "secondary": {"used_percent": 4}})),
                ]
                .join("\n"),
            ),
        ],
    );
    let got = collect_codex(&h, NOW);
    let shown: Vec<_> = got
        .windows
        .iter()
        .map(|w| {
            (
                w.id.as_str(),
                w.scope.as_str(),
                w.quantities.used.unwrap().to_string(),
            )
        })
        .collect();
    let row = |a, b, c: &str| (a, b, c.to_string());
    assert_eq!(
        shown,
        [
            row("five_hour", "all", "50"),
            row("weekly", "all", "12.5"),
            row("five_hour", "group:codex-mini", "3"),
        ]
    );
}

#[test]
fn a_newer_file_does_not_hide_an_allowance_only_an_older_one_names() {
    let mini = json!({"limit_id": "codex_mini",
        "primary": {"used_percent": 3, "window_minutes": 300, "resets_at": NOW as i64 + 60}});
    let h = codex_home(
        "codex-older",
        &[
            ("2027/01/14/a.jsonl", event("2027-01-14T08:00:00Z", mini)),
            (
                "2027/01/15/b.jsonl",
                event("2027-01-15T07:59:00Z", limits(50.0)),
            ),
        ],
    );
    // last written before the newer file's event
    let old = h.path().join(".codex/sessions/2027/01/14/a.jsonl");
    let written = std::time::UNIX_EPOCH + Duration::from_secs(NOW as u64 - 86_000);
    let file = fs::File::options().write(true).open(old).unwrap();
    file.set_modified(written).unwrap();
    let got = collect_codex(&h, NOW);
    let scopes: Vec<_> = got.windows.iter().map(|w| w.scope.as_str()).collect();
    assert_eq!(scopes, ["all", "all", "group:codex-mini"]);
    let mini = &got.windows[2];
    assert_eq!(
        mini.observed_at,
        Timestamp::parse("2027-01-14T08:00:00Z").unwrap()
    );
}

#[test]
fn two_homes_on_one_machine_are_two_profiles() {
    let (a, b) = (TempDir::new("home-a"), TempDir::new("home-b"));
    let key = |h: &TempDir| codex::seat_key(&codex::usual_folder(h.path())).unwrap();
    assert_ne!(key(&a), key(&b));
    let real = agent_usage_collect::paths::real_home_dir().unwrap();
    let usual = codex::seat_key(&codex::usual_folder(&real)).unwrap();
    assert!(usual != key(&a) && usual != key(&b));
    // a link to a folder is that folder
    fs::create_dir(a.path().join(".codex")).unwrap();
    let link = b.path().join("linked");
    std::os::unix::fs::symlink(a.path().join(".codex"), &link).unwrap();
    assert_eq!(codex::seat_key(&link).unwrap(), key(&a));
}

#[test]
fn a_codex_that_was_never_used_or_says_nothing() {
    let h = TempDir::new("codex-none");
    let got = collect_codex(&h, NOW);
    assert_eq!(got.check.outcome, CheckOutcome::Unavailable);
    let h = codex_home("codex-empty", &[("a.jsonl", "{}\n".into())]);
    assert_eq!(collect_codex(&h, NOW).check.outcome, CheckOutcome::Empty);
}

// -- Antigravity -----------------------------------------------------------------------------------

fn agy(dir: &TempDir, body: &str) -> AntigravitySource {
    let program = dir.path().join("agy");
    let text = format!("#!/bin/sh\nhere='{}'\n{body}\n", dir.path().display());
    fs::write(&program, text).unwrap();
    fs::set_permissions(&program, fs::Permissions::from_mode(0o755)).unwrap();
    let mut s = AntigravitySource::new(program, dir.path());
    s.timeout = Duration::from_secs(10);
    s.base_environment = Some(environment());
    s
}

const AGY: &str = r#"{"status": "SUCCESS", "account": "ann@example.com", "command": {"data": {"groups": [
 {"name": "Gemini Models", "description": "Ann Example's", "buckets": [
   {"id": "1", "window": "5h", "remaining_fraction": 1.0},
   {"id": "2", "window": "weekly", "remaining_fraction": 0.93, "reset_time": "2027-01-20T01:06:00Z"},
   {"id": "3", "window": "monthly", "remaining_fraction": 0.5},
   {"id": "4", "window": "5h"}]},
 {"name": "Claude and GPT models", "buckets": [
   {"window": "5h", "remaining_fraction": 0.07, "reset_time": "2027-01-15T09:57:00Z"},
   {"window": "weekly", "remaining_fraction": 1.5}]},
 {"name": "\u2603"}]}}}"#;

#[test]
fn what_agy_has_left_becomes_what_is_used() {
    let dir = TempDir::new("agy");
    let s = agy(
        &dir,
        &format!(
            "printf '%s ' \"$@\" > \"$here/args.txt\"; env > \"$here/env.txt\"; cat > \"$here/in.txt\"\ncat <<'END'\n{AGY}\nEND"
        ),
    );
    let got = s.collect(&*FakeClock::new(NOW));
    assert_eq!(got.check.outcome, CheckOutcome::Ok);
    let shown: Vec<_> = got
        .windows
        .iter()
        .map(|w| {
            let q = w.quantities;
            (
                format!("{} {}", w.id, w.scope),
                w.state,
                format!("{}/{}", q.used.unwrap(), q.remaining.unwrap()),
            )
        })
        .collect();
    let row = |a: &str, s, q: &str| (a.to_string(), s, q.to_string());
    assert_eq!(
        shown,
        [
            row("five_hour group:gemini", MeterState::Idle, "0/100"),
            row("weekly group:gemini", MeterState::Active, "7/93"),
            row("five_hour group:claude-gpt", MeterState::Active, "93/7"),
        ]
    );
    let seat = got.seat_key.clone().unwrap();
    assert!(seat.as_str().starts_with("google/local-"), "no id is known");
    assert_eq!(got.verified_identity, None);
    assert!(!format!("{got:?}").to_lowercase().contains("ann"));
    let note = |n: &str| fs::read_to_string(dir.path().join(n)).unwrap();
    assert_eq!(note("args.txt"), "usage --json ");
    assert_eq!(note("in.txt"), "", "its input is closed");
    let env = note("env.txt");
    assert!(env.contains(&format!("HOME={}\n", dir.path().display())));
    for gone in ["BROWSER", "SECRET_TOKEN", "CLAUDE_"] {
        assert!(!env.contains(gone), "{gone}");
    }
}

#[test]
fn an_agy_that_fails_says_so_without_its_words() {
    let dir = TempDir::new("agy-fail");
    for (body, outcome, stage) in [
        (
            "echo 'sign in as ann@example.com'; exit 1",
            CheckOutcome::Unavailable,
            "exit",
        ),
        ("echo not json", CheckOutcome::InvalidResponse, "parse"),
        (
            "echo '{\"status\": \"FAILED\"}'",
            CheckOutcome::Unavailable,
            "status",
        ),
        (
            "echo '{\"status\": \"SUCCESS\"}'",
            CheckOutcome::InvalidResponse,
            "parse",
        ),
        (
            "yes | head -c 5000000",
            CheckOutcome::InvalidResponse,
            "size",
        ),
    ] {
        let got = agy(&dir, body).collect(&*FakeClock::new(NOW));
        assert_eq!(got.check.outcome, outcome, "{body}");
        assert_eq!(got.check.failure_stage.as_deref(), Some(stage), "{body}");
        assert!(!format!("{got:?}").contains("ann"));
    }
}

#[test]
fn an_agy_that_hangs_is_stopped_with_what_it_started() {
    let dir = TempDir::new("agy-hang");
    let mut s = agy(
        &dir,
        "trap '' TERM\nsleep 60 & echo $! > \"$here/bg.txt\"\nsleep 60",
    );
    s.timeout = Duration::from_millis(500);
    let started = Instant::now();
    let got = s.collect(&*FakeClock::new(NOW));
    assert!(started.elapsed() < Duration::from_secs(5));
    assert_eq!(got.check.failure_stage.as_deref(), Some("timeout"));
    let bg = fs::read_to_string(dir.path().join("bg.txt")).unwrap();
    std::thread::sleep(Duration::from_millis(100));
    let alive = std::process::Command::new("kill")
        .args(["-0", bg.trim()])
        .stderr(std::process::Stdio::null())
        .status()
        .unwrap()
        .success();
    assert!(!alive, "the helper outlived the run");
}

// -- discovery and the JSON calls ------------------------------------------------------------------

#[test]
fn discovery_looks_at_files_and_runs_nothing() {
    let h = Home::new("discover", "ok");
    assert!(discover(&h.path().join("elsewhere")).is_empty());
    // signed out: a folder without a record is no source
    fs::create_dir(h.path().join(".claude-out")).unwrap();
    fs::create_dir_all(h.path().join(".codex/sessions")).unwrap();
    fs::create_dir_all(h.path().join(".gemini/antigravity-cli")).unwrap();
    let got = wire_v2::discover(&json!({"home": h.path()})).unwrap();
    let found: Vec<_> = got["sources"]
        .as_array()
        .unwrap()
        .iter()
        .map(|s| {
            (
                s["product"].as_str().unwrap(),
                s["folder"].as_str().unwrap(),
            )
        })
        .collect();
    assert_eq!(
        found,
        [
            ("claude", "~/.claude-work"),
            ("codex", "~/.codex"),
            ("antigravity", "~/.gemini/antigravity-cli"),
        ]
    );
    let text = got.to_string();
    assert!(!text.contains("example.com") && !text.contains("acct-1"));
    assert_eq!(h.runs(), 0);
}

#[test]
fn a_refresh_as_json_from_folder_to_result() {
    let h = Home::new("wire", "ok");
    let (root, locks) = (h.path().join("root"), h.path().join("locks"));
    fs::create_dir(&locks).unwrap();
    let request = json!({
        "now": NOW, "ownerRoot": root, "lockRoot": locks, "timeoutSecs": 10,
        "source": {"kind": "claude_code", "claude": fake_claude(), "configDir": h.work(),
                   "home": h.path()},
    });
    let got = wire_v2::refresh(&request).unwrap();
    assert_eq!(got["refresh"], "refreshed", "{got}");
    assert_eq!(got["published"], true);
    let identity = json!({"configDir": h.work(), "home": h.path()});
    let named = wire_v2::claude_folder_identity(&identity).unwrap();
    assert_eq!(named["seatKey"], got["seatKey"]);
    let peek = json!({"now": NOW + 10.0, "ownerRoot": root, "seatKey": got["seatKey"], "product": "claude"});
    let seen = wire_v2::peek(&peek).unwrap();
    assert_eq!(seen["snapshot"]["windows"][0]["used"], "33");
    assert_eq!(seen["refresh"], "not_requested");
    // the ids were read before and after: the file says so, and so do both answers
    let filed: Value = serde_json::from_slice(&files(&root)[0].1).unwrap();
    for v in [&filed, &got, &seen] {
        assert_eq!(v["verifiedIdentity"], "bracketed", "{v}");
    }
    // the caller thinks of another seat than the folder is on
    let mut other = request.clone();
    other["seatKey"] = json!("anthropic/s-0000000000000000");
    let got = wire_v2::refresh(&other).unwrap();
    assert_eq!(got["degraded"], "identity_changed");
    assert_eq!(h.runs(), 1);
    // no identity: this caller's own, in no file
    fs::write(h.work().join(".claude.json"), "{}").unwrap();
    fs::remove_dir_all(&root).unwrap();
    let got = wire_v2::refresh(&request).unwrap();
    assert_eq!(got["seatKey"], Value::Null);
    assert_eq!(got["automatedActionAllowed"], false);
    assert_eq!(got["snapshot"]["windows"][0]["used"], "33");
    assert!(!root.exists());
}

#[test]
fn an_observation_as_json_needs_an_identity() {
    let h = Home::new("wire-observe", "ok");
    let (root, locks) = (h.path().join("root"), h.path().join("locks"));
    fs::create_dir(&locks).unwrap();
    let identity = json!({"configDir": h.work(), "home": h.path()});
    let seat = wire_v2::claude_folder_identity(&identity).unwrap()["seatKey"].clone();
    let record = json!({"schemaVersion": 2, "producerVersion": "1.0", "vendor": "anthropic",
        "product": "claude", "seatKey": seat, "credits": [], "checks": [],
        "windows": [{"id": "weekly", "scope": "all", "cadence": {"kind": "rolling", "seconds": 604800},
            "state": "active", "unit": "percent", "used": "62", "observedAt": "2027-01-15T08:00:00Z",
            "resetsAt": "2027-01-18T08:00:00Z", "timeBasis": "capture", "source": "claude_code"}]});
    let request = |identity: Value| {
        json!({"now": NOW, "ownerRoot": root, "lockRoot": locks,
        "record": record, "identity": identity})
    };
    let say = |identity| wire_v2::observe(&request(identity)).unwrap();
    let folder = json!({"claudeConfigDir": h.work(), "home": h.path()});
    assert_eq!(say(folder.clone()), json!({"published": true}));
    assert_eq!(
        say(json!({"verifiedSeatKey": seat})),
        json!({"published": true})
    );
    fs::write(h.work().join(".claude.json"), account("org-2").to_string()).unwrap();
    let refused = json!({"published": false, "reason": "identity_changed"});
    assert_eq!(say(folder), refused);
    assert_eq!(
        say(json!({"verifiedSeatKey": "anthropic/s-0000000000000000"})),
        refused
    );
    assert!(wire_v2::observe(&request(json!({}))).is_err());
    assert!(wire_v2::observe(&request(Value::Null)).is_err());
    assert_eq!(h.runs(), 0, "nothing was asked");
}

#[test]
fn a_local_key_as_json_is_the_contracts_and_the_providers() {
    let fixture = include_str!("../../../contract/v2/fixtures/identity.json");
    let fixture: Value = serde_json::from_str(fixture).unwrap();
    let cases = fixture["local"].as_array().unwrap();
    assert!(!cases.is_empty());
    for c in cases {
        let got = wire_v2::local_seat_key(&c["input"]);
        // the older way to ask for one is the same operation
        let mut older = c["input"].clone();
        older["kind"] = json!("local");
        assert_eq!(wire_v2::seat_key_v2(&older), got);
        match c.get("seatKey") {
            Some(key) => assert_eq!(got.unwrap(), json!({"seatKey": key})),
            None => assert_eq!(got.unwrap_err().kind, "badInput"),
        }
    }
    // without a machine's id it is this one's, and `default` is what the providers call the usual
    // folder of the user's own home (nothing in it is opened)
    let request = json!({"vendor": "openai", "product": "codex", "profile": "default"});
    let home = agent_usage_collect::paths::real_home_dir().unwrap();
    match codex::seat_key(&codex::usual_folder(&home)) {
        Some(key) => assert_eq!(
            wire_v2::local_seat_key(&request).unwrap(),
            json!({"seatKey": key.as_str()})
        ),
        // (a machine without an id has no such key, and says what is missing)
        None => assert_eq!(
            wire_v2::local_seat_key(&request).unwrap_err().kind,
            "badInput"
        ),
    }
}

#[test]
fn a_request_that_is_not_one_is_refused_without_its_words() {
    let private = "/home/ann/secret";
    let relative = "ann/secret";
    type Call = fn(&Value) -> Result<Value, agent_usage_collect::wire::WireError>;
    let calls: [(Call, Value); 11] = [
        (wire_v2::peek, json!([])),
        (
            wire_v2::peek,
            json!({"seatKey": private, "product": "claude"}),
        ),
        (
            wire_v2::peek,
            json!({"now": NOW, "seatKey": private, "product": "claude"}),
        ),
        (
            wire_v2::peek,
            json!({"now": NOW, "seatKey": "google/named-a", "product": private}),
        ),
        (
            wire_v2::peek,
            json!({"now": NOW, "seatKey": "google/named-a", "product": "a", "peerRoots": [relative]}),
        ),
        (wire_v2::refresh, json!({"now": NOW, "ownerRoot": relative})),
        (
            wire_v2::refresh,
            json!({"now": NOW, "source": {"kind": private}}),
        ),
        (
            wire_v2::seat_key_v2,
            json!({"vendor": "anthropic", "accountId": "ann"}),
        ),
        (
            wire_v2::seat_key_v2,
            json!({"kind": "named", "vendor": "google", "slug": private}),
        ),
        (
            wire_v2::local_seat_key,
            json!({"vendor": "google", "product": "antigravity", "profile": private,
                   "machineId": "machine-example"}),
        ),
        (
            wire_v2::local_seat_key,
            json!({"vendor": "google", "product": "antigravity", "profile": "default",
                   "machineId": "ann\u{0}"}),
        ),
    ];
    for (call, request) in calls {
        let e = call(&request).unwrap_err();
        assert_eq!(e.kind, "badInput");
        assert!(!e.message.contains("ann"), "{}", e.message);
    }
}
