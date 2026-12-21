//! The JSON calls behind the C ABI, with fakes.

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
    let v = read(json!({"now": NOW}), &t, &c);
    assert_eq!(v["outcome"], "ok");
    assert_eq!(v["usage"]["fiveHour"], 41.0);
    assert_eq!(v["usage"]["fetchedAt"], NOW);
    assert_eq!(v["usage"]["source"], "Anthropic");
    assert_eq!(v["profile"]["email"], "ann@example.com");
    assert_eq!(v["profile"]["organizationName"], "Side Lab");
    assert_eq!(v["profile"]["plan"]["verdict"], "paid");
    assert_eq!(v["signInKey"].as_str().unwrap().len(), 8);
    assert!(!v.to_string().contains("sk-sample"));
}

#[test]
fn the_profile_can_be_left_out() {
    let t = FakeTransport::new();
    let c = FakeCredentials::token("t");
    let v = read(json!({"now": NOW, "profile": false}), &t, &c);
    assert_eq!(t.count("profile"), 0);
    assert!(v["profile"].is_null());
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
    let cache = json!({"dir": dir.path(), "key": "acct-1/org-1"});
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
        json!({"now": NOW, "profile": false, "cache": {"dir": dir2.path(), "key": "k"}}),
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
    let cache = json!({"dir": dir.path(), "key": "k"});
    read(
        json!({"now": NOW, "profile": false, "cache": cache}),
        &t,
        &c,
    );
    let e = cache_read(&json!({"dir": dir.path(), "key": "k", "now": NOW})).unwrap();
    assert_eq!(e["entry"]["state"], "rateLimited");
    assert_eq!(e["entry"]["nextTry"], NOW + 120.0);
    let v = read(
        json!({"now": NOW + 30.0, "profile": false, "cache": cache}),
        &t,
        &c,
    );
    assert_eq!(v["outcome"], "busy");
    assert_eq!(v["fromCache"], true);
    assert_eq!(t.count("usage"), 1);
}

#[test]
fn a_cache_read_of_nothing_is_null_and_makes_nothing() {
    let dir = TempDir::new("wire-none");
    let missing = dir.path().join("nope");
    let e = cache_read(&json!({"dir": missing, "key": "k", "now": NOW})).unwrap();
    assert!(e["entry"].is_null());
    assert!(!missing.exists());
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
