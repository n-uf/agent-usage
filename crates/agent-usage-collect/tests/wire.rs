//! The direct-read JSON calls behind the C ABI, with fakes.
#![cfg(feature = "direct-read")]

mod common;

use agent_usage_collect::credentials::SignIn;
use agent_usage_collect::wire::{cache_read, claude_ask, claude_read, find_claude};
use common::{fake_claude, FakeCredentials, FakeTransport, TempDir, NOW};
use serde_json::{json, Value};
use std::sync::atomic::Ordering;

fn read(req: Value, t: &FakeTransport, c: &std::sync::Arc<FakeCredentials>) -> Value {
    claude_read(&req, &*c.boxed(), Some(Box::new(t.clone()))).unwrap()
}

#[test]
fn a_read_returns_numbers_account_and_plan_and_no_token() {
    let t = FakeTransport::new();
    let c = FakeCredentials::token("sk-sample-token-not-real");
    let v = read(json!({"now": NOW, "profile": true}), &t, &c);
    assert_eq!(v["outcome"], "ok");
    assert_eq!(v["usage"]["fiveHour"], 41.0);
    // stamped when it was read: the call's `now`, moved on by what the call took
    let at = v["usage"]["fetchedAt"].as_f64().unwrap();
    assert!((NOW..NOW + 2.0).contains(&at), "{at}");
    assert_eq!(v["usage"]["source"], "endpoint");
    assert_eq!(v["profile"]["email"], "ann@example.com");
    assert_eq!(v["profile"]["organizationName"], "Side Lab");
    assert_eq!(v["profile"]["plan"]["verdict"], "paid");
    assert_eq!(v["signInKey"].as_str().unwrap().len(), 8);
    assert!(!v.to_string().contains("sk-sample"));
}

#[test]
fn the_profile_is_looked_up_only_when_asked_for_and_the_server_was_reached() {
    let t = FakeTransport::new();
    let c = FakeCredentials::token("t");
    let v = read(json!({"now": NOW}), &t, &c);
    assert_eq!(t.count("profile"), 0, "no profile look unless asked for");
    assert!(v["profile"].is_null());
    // offline and a rejected sign-in: the server was never reached or said no, so no more asks
    for failure in ["offline", "401"] {
        let t = FakeTransport::new();
        match failure {
            "offline" => {
                t.fail("usage", agent_usage_collect::TransportError::Offline);
            }
            _ => {
                t.reply("usage", 401, "{}");
            }
        }
        let v = read(json!({"now": NOW, "profile": true}), &t, &c);
        assert_ne!(v["outcome"], "ok");
        assert_eq!(t.count("profile"), 0, "{failure}");
    }
    // a busy or odd answer still looks (the server is there)
    let t = FakeTransport::new();
    t.reply("usage", 500, "");
    read(json!({"now": NOW, "profile": true}), &t, &c);
    assert_eq!(t.count("profile"), 1);
}

#[test]
fn a_bad_request_is_refused_before_any_credential_is_read() {
    let t = FakeTransport::new();
    let c = FakeCredentials::token("t");
    for req in [
        json!({}),
        json!([1]),
        json!({"now": "soon"}),
        json!({"now": NOW, "cache": {"dir": "/x"}}),
        // a cache names the seat: its account is required
        json!({"now": NOW, "cache": {"dir": "/x", "key": "k"}}),
        json!({"now": NOW, "timeoutSecs": 99999}),
    ] {
        let e = claude_read(&req, &*c.boxed(), Some(Box::new(t.clone()))).unwrap_err();
        assert_eq!(e.kind, "badInput", "{req}");
    }
    assert_eq!(c.reads.load(Ordering::SeqCst), 0);
    assert!(t.seen.lock().unwrap().is_empty());
}

#[test]
fn what_the_host_says_about_the_sign_in_is_an_outcome() {
    for (answer, word) in [
        (SignIn::NotFound, "noSignIn"),
        (SignIn::Denied, "denied"),
        (SignIn::Unreadable, "unreadable"),
    ] {
        let t = FakeTransport::new();
        let c = FakeCredentials::says(answer);
        let v = read(json!({"now": NOW}), &t, &c);
        assert_eq!(v["outcome"], word);
        assert!(t.seen.lock().unwrap().is_empty());
    }
}

#[test]
fn every_failure_class_has_its_word() {
    let cases: [(u16, &str); 5] = [
        (401, "signInRejected"),
        (403, "signInRejected"),
        (429, "busy"),
        (500, "http"),
        (200, "unexpectedReply"),
    ];
    for (code, word) in cases {
        let t = FakeTransport::new();
        t.reply("usage", code, if code == 200 { "<html>" } else { "{}" });
        let v = read(
            json!({"now": NOW, "profile": false}),
            &t,
            &FakeCredentials::token("t"),
        );
        assert_eq!(v["outcome"], word, "{code}");
        assert_eq!(v["failure"]["kind"], word);
        assert!(v["usage"].is_null());
        if code == 500 {
            assert_eq!(v["failure"]["httpStatus"], 500);
        }
    }
    let t = FakeTransport::new();
    t.fail("usage", agent_usage_collect::TransportError::Offline);
    let v = read(
        json!({"now": NOW, "profile": false}),
        &t,
        &FakeCredentials::token("t"),
    );
    assert_eq!(v["outcome"], "offline");
}

#[test]
fn with_a_cache_the_second_call_is_served_and_a_rejection_is_not_shared() {
    let dir = TempDir::new("wire-cache");
    let cache = json!({"dir": dir.path(), "key": "acct-1/org-1", "account": "acct-1", "organization": "org-1"});
    let t = FakeTransport::new();
    let c = FakeCredentials::token("t");
    let first = read(
        json!({"now": NOW, "profile": false, "cache": cache}),
        &t,
        &c,
    );
    assert_eq!(first["fromCache"], false);
    let second = read(
        json!({"now": NOW + 10.0, "profile": false, "cache": cache}),
        &t,
        &c,
    );
    assert_eq!(second["fromCache"], true);
    assert_eq!(second["usage"]["fiveHour"], 41.0);
    assert_eq!(t.count("usage"), 1);
    // the file is readable without a lock, through the other call
    let e =
        cache_read(&json!({"dir": dir.path(), "key": "acct-1/org-1", "now": NOW + 11.0})).unwrap();
    assert_eq!(e["entry"]["state"], "ok");
    assert_eq!(e["entry"]["cache"]["version"], 1);
    // a rejected sign-in is the reader's own: nothing written
    let dir2 = TempDir::new("wire-cache2");
    let t2 = FakeTransport::new();
    t2.reply("usage", 401, "{}");
    let v = read(
        json!({"now": NOW, "profile": false, "cache": {"dir": dir2.path(), "key": "k", "account": "acct-1", "organization": "org-1"}}),
        &t2,
        &c,
    );
    assert_eq!(v["outcome"], "signInRejected");
    let e = cache_read(&json!({"dir": dir2.path(), "key": "k", "now": NOW})).unwrap();
    assert!(e["entry"].is_null());
}

#[test]
fn a_busy_answer_is_shared_with_the_floor_of_the_backoff() {
    let dir = TempDir::new("wire-busy");
    let t = FakeTransport::new();
    t.reply("usage", 429, "{}");
    let c = FakeCredentials::token("t");
    let cache =
        json!({"dir": dir.path(), "key": "k", "account": "acct-1", "organization": "org-1"});
    let first = read(json!({"now": NOW, "cache": cache}), &t, &c);
    // (the call's own time moves on from `now`, so a time is "about" now plus the backoff)
    let near = |v: &Value, t: f64| (v.as_f64().unwrap() - t).abs() < 2.0;
    let e = cache_read(&json!({"dir": dir.path(), "key": "k", "now": NOW})).unwrap();
    assert_eq!(e["entry"]["state"], "rateLimited");
    assert!(near(&e["entry"]["nextTry"], NOW + 120.0));
    // the caller gets the time to ask again and the backoff to pass next time
    assert!(near(&first["nextTry"], NOW + 120.0));
    assert_eq!(first["backoffSecs"], 120.0);
    let v = read(
        json!({"now": NOW + 30.0, "cache": cache, "backoffSecs": 120}),
        &t,
        &c,
    );
    assert_eq!(v["outcome"], "busy");
    assert_eq!(v["fromCache"], true);
    assert!(near(&v["nextTry"], NOW + 120.0), "the shared time stands");
    assert_eq!(
        v["backoffSecs"], 120.0,
        "another process's answer is not counted again"
    );
    assert_eq!(t.count("usage"), 1);
}

#[test]
fn the_callers_backoff_doubles_to_the_cap_and_a_good_read_resets_it() {
    let c = FakeCredentials::token("t");
    for (before, after) in [
        (0.0, 120.0),
        (120.0, 240.0),
        (240.0, 480.0),
        (480.0, 600.0),
        (600.0, 600.0),
    ] {
        let t = FakeTransport::new();
        t.reply("usage", 429, "{}");
        let v = read(json!({"now": NOW, "backoffSecs": before}), &t, &c);
        assert_eq!(v["backoffSecs"], after, "from {before}");
        let next = v["nextTry"].as_f64().unwrap();
        assert!((next - (NOW + after)).abs() < 2.0);
    }
    let t = FakeTransport::new();
    let v = read(json!({"now": NOW, "backoffSecs": 480}), &t, &c);
    assert_eq!(v["backoffSecs"], 0.0);
    assert!(v["nextTry"].is_null());
    // another failure leaves it as it was
    let t = FakeTransport::new();
    t.reply("usage", 500, "");
    let v = read(json!({"now": NOW, "backoffSecs": 240}), &t, &c);
    assert_eq!(v["backoffSecs"], 240.0);
}

#[test]
fn a_fresh_entry_is_served_before_the_credential_is_read() {
    let dir = TempDir::new("wire-nocred");
    let t = FakeTransport::new();
    let c = FakeCredentials::token("t");
    let cache = json!({"dir": dir.path(), "key": "acct-1/org-1", "account": "acct-1", "organization": "org-1"});
    read(json!({"now": NOW, "cache": cache}), &t, &c);
    assert_eq!(c.reads.load(Ordering::SeqCst), 1);
    let v = read(json!({"now": NOW + 5.0, "cache": cache}), &t, &c);
    assert_eq!(v["fromCache"], true);
    assert_eq!(v["usage"]["fiveHour"], 41.0);
    assert_eq!(
        c.reads.load(Ordering::SeqCst),
        1,
        "the keychain was not asked again"
    );
}

#[test]
fn an_entry_of_another_account_is_not_served() {
    let dir = TempDir::new("wire-seat");
    let t = FakeTransport::new();
    let c = FakeCredentials::token("t");
    let first = read(
        json!({"now": NOW, "cache": {"dir": dir.path(), "key": "profile-work", "account": "acct-1", "organization": "org-1"}}),
        &t,
        &c,
    );
    // (the fake sign-in answers with acct-1's profile: the host vouches for it below, with the
    // sign-in key it knows, as it does when the folder really is signed in to another account)
    let sign_in = first["signInKey"].clone();
    let seat = |account: &str, org: &str| json!({"dir": dir.path(), "key": "profile-work", "account": account, "organization": org, "signInKey": sign_in});
    assert_eq!(t.count("usage"), 1);
    // the same profile folder, now signed in to another account: its numbers are not ours
    let v = read(
        json!({"now": NOW + 5.0, "cache": seat("acct-2", "org-2")}),
        &t,
        &c,
    );
    assert_eq!(v["fromCache"], false);
    assert_eq!(t.count("usage"), 2);
    // the same account in other letters is the same account
    let v = read(
        json!({"now": NOW + 6.0, "cache": seat("ACCT-2", "ORG-2")}),
        &t,
        &c,
    );
    assert_eq!(v["fromCache"], true);
    // and the other organisation of an account is another seat
    let v = read(
        json!({"now": NOW + 7.0, "cache": seat("acct-2", "org-9")}),
        &t,
        &c,
    );
    assert_eq!(v["fromCache"], false);
    let e =
        cache_read(&json!({"dir": dir.path(), "key": "profile-work", "now": NOW + 8.0})).unwrap();
    assert_eq!(e["entry"]["numbersAccount"], "acct-2");
    assert_eq!(e["entry"]["numbersOrganization"], "org-9");
}

#[test]
fn a_failed_read_keeps_the_numbers_and_the_time_of_the_entry_before_it() {
    let dir = TempDir::new("wire-carry");
    let t = FakeTransport::new();
    let c = FakeCredentials::token("t");
    let cache =
        json!({"dir": dir.path(), "key": "k", "account": "acct-1", "organization": "org-1"});
    read(json!({"now": NOW, "cache": cache}), &t, &c);
    t.reply("usage", 429, "{}");
    let forced = json!({"dir": dir.path(), "key": "k", "account": "acct-1", "organization": "org-1", "force": true});
    let v = read(json!({"now": NOW + 100.0, "cache": forced}), &t, &c);
    assert_eq!(v["outcome"], "busy");
    let e = cache_read(&json!({"dir": dir.path(), "key": "k", "now": NOW + 101.0})).unwrap();
    assert_eq!(e["entry"]["state"], "rateLimited");
    assert_eq!(e["entry"]["fiveHour"], 41.0, "the numbers are carried over");
    assert!(
        (e["entry"]["updatedAt"].as_f64().unwrap() - NOW).abs() < 2.0,
        "with the time they were read"
    );
}

#[test]
fn a_lock_held_elsewhere_for_the_whole_wait_is_busy_elsewhere_and_costs_nothing() {
    let dir = TempDir::new("wire-lock");
    let t = FakeTransport::new();
    let c = FakeCredentials::token("t");
    let cache = agent_usage_collect::Cache::open(dir.path()).unwrap();
    let _held = cache.lock("k", std::time::Duration::from_secs(1)).unwrap();
    let v = read(
        json!({"now": NOW, "cache": {"dir": dir.path(), "key": "k", "account": "acct-1", "lockWaitSecs": 0.1}, "backoffSecs": 120}),
        &t,
        &c,
    );
    assert_eq!(v["outcome"], "busyElsewhere");
    assert!(v["usage"].is_null());
    assert_eq!(v["backoffSecs"], 120.0);
    assert_eq!(c.reads.load(Ordering::SeqCst), 0, "no credential was read");
    assert!(t.seen.lock().unwrap().is_empty(), "no request was made");
}

#[test]
fn two_processes_with_clocks_a_fraction_apart_make_one_request() {
    // the second one's clock is behind the first's: its `now` is earlier than the time the
    // first wrote ("written at" moves on while it works), which once made the entry look like
    // it came from the future and be fetched again
    let dir = TempDir::new("wire-skew");
    let usage_requests = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let call = |now: f64, start_after_ms: u64| {
        let (path, counter) = (dir.path().to_path_buf(), usage_requests.clone());
        std::thread::spawn(move || {
            std::thread::sleep(std::time::Duration::from_millis(start_after_ms));
            let t = SlowTransport(FakeTransport::new(), counter);
            let c = FakeCredentials::token("t");
            claude_read(
                &json!({"now": now, "cache": {"dir": path, "key": "k", "account": "acct-1", "organization": "org-1"}}),
                &*c.boxed(),
                Some(Box::new(t)),
            )
            .unwrap()
        })
    };
    let a = call(NOW + 0.2, 0);
    let b = call(NOW, 100);
    let (a, b) = (a.join().unwrap(), b.join().unwrap());
    assert_eq!(usage_requests.load(Ordering::SeqCst), 1);
    assert_eq!(a["outcome"], "ok");
    assert_eq!(b["outcome"], "ok");
    assert_eq!(
        [&a, &b].iter().filter(|v| v["fromCache"] == true).count(),
        1
    );
}

/// A transport whose usage answer takes a while, counting usage requests.
struct SlowTransport(
    FakeTransport,
    std::sync::Arc<std::sync::atomic::AtomicUsize>,
);

impl agent_usage_collect::Transport for SlowTransport {
    fn get(
        &self,
        req: &agent_usage_collect::HttpRequest,
    ) -> Result<agent_usage_collect::HttpResponse, agent_usage_collect::TransportError> {
        if req.url.ends_with("/usage") {
            self.1.fetch_add(1, Ordering::SeqCst);
            std::thread::sleep(std::time::Duration::from_millis(600));
        }
        self.0.get(req)
    }
}

const OTHER_PROFILE: &str = r#"{
  "account": {"uuid": "acct-2", "email_address": "bob@example.com"},
  "organization": {"uuid": "org-2", "name": "Main"}
}"#;

#[test]
fn a_token_of_another_account_is_not_filed_under_the_named_seat() {
    // the host still believes acct-1; its keychain already holds acct-2's token
    let dir = TempDir::new("wire-wrong-seat");
    let t = FakeTransport::new();
    t.reply("profile", 200, OTHER_PROFILE);
    let c = FakeCredentials::token("token-of-acct-2");
    let cache = json!({"dir": dir.path(), "key": "acct-1/org-1", "account": "acct-1", "organization": "org-1"});
    let v = read(json!({"now": NOW, "profile": true, "cache": cache}), &t, &c);
    assert_eq!(v["outcome"], "otherSeat");
    assert!(
        v["usage"].is_null(),
        "no numbers are given for the wrong seat"
    );
    assert_eq!(
        v["profile"]["accountId"], "acct-2",
        "who it is, for the host"
    );
    assert_eq!(t.count("usage"), 0, "nothing was fetched with it");
    let e =
        cache_read(&json!({"dir": dir.path(), "key": "acct-1/org-1", "now": NOW + 1.0})).unwrap();
    assert!(e["entry"].is_null(), "and nothing was written");
    // the right organisation of the right account is the seat; another organisation is not
    let t = FakeTransport::new();
    t.reply("profile", 200, PROFILE_OF_ACCT_1_OTHER_ORG);
    let v = read(json!({"now": NOW, "cache": cache}), &t, &c);
    assert_eq!(v["outcome"], "otherSeat");
    assert_eq!(t.count("usage"), 0);
}

const PROFILE_OF_ACCT_1_OTHER_ORG: &str = r#"{
  "account": {"uuid": "acct-1", "email_address": "ann@example.com"},
  "organization": {"uuid": "org-9", "name": "Lab"}
}"#;

#[test]
fn a_seat_that_cannot_be_confirmed_is_not_fetched_for_either() {
    let dir = TempDir::new("wire-unconfirmed");
    let t = FakeTransport::new();
    t.reply("profile", 500, "{}");
    let c = FakeCredentials::token("t");
    let cache =
        json!({"dir": dir.path(), "key": "k", "account": "acct-1", "organization": "org-1"});
    let v = read(json!({"now": NOW, "cache": cache}), &t, &c);
    assert_eq!(v["outcome"], "seatUnconfirmed");
    assert_eq!(t.count("usage"), 0);
    assert!(
        cache_read(&json!({"dir": dir.path(), "key": "k", "now": NOW})).unwrap()["entry"].is_null()
    );
}

#[test]
fn a_sign_in_key_the_host_vouches_for_needs_no_profile_look() {
    let dir = TempDir::new("wire-vouched");
    let t = FakeTransport::new();
    let c = FakeCredentials::token("t");
    let key = read(json!({"now": NOW}), &t, &c)["signInKey"].clone();
    let t = FakeTransport::new();
    let cache = json!({"dir": dir.path(), "key": "k", "account": "acct-1", "organization": "org-1", "signInKey": key});
    let v = read(json!({"now": NOW, "cache": cache}), &t, &c);
    assert_eq!(v["outcome"], "ok");
    assert_eq!(t.count("profile"), 0);
    // another token under the same word of the host is looked at: it is not the one vouched for
    let t = FakeTransport::new();
    t.reply("profile", 200, OTHER_PROFILE);
    let other = FakeCredentials::token("another-token");
    let v = read(
        json!({"now": NOW + 400.0, "cache": cache, "profile": false}),
        &t,
        &other,
    );
    assert_eq!(v["outcome"], "otherSeat");
}

#[test]
fn a_folder_that_cannot_be_locked_is_not_busy_elsewhere() {
    use std::os::unix::fs::PermissionsExt;
    let dir = TempDir::new("wire-ro");
    let ro = dir.path().join("c");
    std::fs::create_dir(&ro).unwrap();
    std::fs::set_permissions(&ro, std::fs::Permissions::from_mode(0o500)).unwrap();
    let cache = json!({"dir": ro, "key": "k", "account": "acct-1", "organization": "org-1"});
    for i in 0..2 {
        let t = FakeTransport::new();
        let c = FakeCredentials::token("t");
        let v = read(
            json!({"now": NOW + 1000.0 * f64::from(i), "cache": cache}),
            &t,
            &c,
        );
        assert_eq!(v["outcome"], "ok", "the read is made for this caller");
        assert!(
            v["cacheProblem"]
                .as_str()
                .is_some_and(|p| p.contains("lock")),
            "{v}"
        );
        assert_eq!(t.count("usage"), 1);
    }
    std::fs::set_permissions(&ro, std::fs::Permissions::from_mode(0o700)).unwrap();
}

#[test]
fn a_cache_read_of_nothing_is_null_and_makes_nothing() {
    let dir = TempDir::new("wire-none");
    let missing = dir.path().join("nope");
    let e = cache_read(&json!({"dir": missing, "key": "k", "now": NOW})).unwrap();
    assert!(e["entry"].is_null());
    assert!(!missing.exists());
    assert!(e["cacheProblem"].is_null());
}

#[test]
fn a_cache_read_of_a_refused_folder_says_why_instead_of_failing() {
    let dir = TempDir::new("wire-refused");
    let open = dir.path().join("open");
    std::fs::create_dir(&open).unwrap();
    std::fs::set_permissions(&open, std::os::unix::fs::PermissionsExt::from_mode(0o777)).unwrap();
    let e = cache_read(&json!({"dir": open, "key": "k", "now": NOW})).unwrap();
    assert!(e["entry"].is_null());
    assert!(
        e["cacheProblem"]
            .as_str()
            .unwrap()
            .contains("written to by others"),
        "{e}"
    );
}

#[test]
fn the_ask_runs_the_fake_claude_and_names_its_answer() {
    let dir = TempDir::new("wire-ask");
    std::fs::write(dir.path().join("mode"), "ok").unwrap();
    let v = claude_ask(&json!({
        "now": NOW, "claude": fake_claude(), "configDir": dir.path(),
        "timeoutSecs": 10, "graceSecs": 0.3, "environment": {"HOME": "/Users/ann"}
    }))
    .unwrap();
    assert_eq!(v["outcome"], "answered");
    assert_eq!(v["usage"]["fiveHour"], 33.0);
    assert_eq!(v["usage"]["source"], "Claude Code");
    assert_eq!(v["account"]["email"], "ann@example.com");
    assert_eq!(v["stop"], "inputClosed");
    let bad = claude_ask(&json!({"now": NOW})).unwrap_err();
    assert_eq!(bad.kind, "badInput");
    let v = claude_ask(&json!({"now": NOW, "claude": "claude"})).unwrap();
    assert_eq!(v["outcome"], "couldNotStart");
}

#[test]
fn find_claude_looks_only_at_files() {
    let home = TempDir::new("wire-home");
    let v = find_claude(&json!({"home": home.path()})).unwrap();
    let found = v["path"].as_str().map(str::to_string);
    // nothing in the made-up home; a machine with a claude in /opt/homebrew or /usr/local
    // finds that one, which is fine
    if let Some(p) = found {
        assert!(
            p.starts_with("/opt/homebrew") || p.starts_with("/usr/local"),
            "{p}"
        );
    }
    let bin = home.path().join(".local/bin");
    std::fs::create_dir_all(&bin).unwrap();
    let claude = bin.join("claude");
    std::fs::write(&claude, "#!/bin/sh\n").unwrap();
    std::fs::set_permissions(&claude, std::os::unix::fs::PermissionsExt::from_mode(0o755)).unwrap();
    let v = find_claude(&json!({"home": home.path()})).unwrap();
    let p = v["path"].as_str().unwrap();
    assert!(
        p.starts_with("/opt/homebrew")
            || p.starts_with("/usr/local")
            || p == claude.to_str().unwrap()
    );
}
