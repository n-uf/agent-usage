//! Every outcome class of the Claude client, with a fake transport: no network.
#![cfg(feature = "direct-read")]

mod common;

use agent_usage_collect::client::{ClaudeClient, ClientConfig, PROFILE_URL, USAGE_URL};
use agent_usage_collect::transport::TransportError;
use agent_usage_collect::Secret;
use agent_usage_model::claude::reader::Failure;
use common::{FakeClock, FakeTransport, NOW, PROFILE_BODY, USAGE_BODY};

fn client(t: &FakeTransport) -> ClaudeClient {
    ClaudeClient::new(Box::new(t.clone()), ClientConfig::default()).with_clock(FakeClock::new(NOW))
}

fn token() -> Secret {
    Secret::new("sk-sample-token-not-real")
}

#[test]
fn a_200_with_numbers_is_a_usage_read_at_the_answers_time() {
    let t = FakeTransport::new();
    t.reply("usage", 200, USAGE_BODY);
    let u = client(&t).fetch_usage(&token()).expect("usage");
    assert_eq!(u.five_hour, Some(41.0));
    assert_eq!(u.weekly, Some(12.5));
    assert_eq!(u.fetched_at, NOW);
    assert_eq!(u.source, agent_usage_model::Source::Endpoint);
    assert!(u.five_hour_resets.is_some());
}

#[test]
fn the_request_is_the_one_cl_audit_makes() {
    let t = FakeTransport::new();
    client(&t).fetch_usage(&token()).unwrap();
    client(&t).look_up_profile(&token()).unwrap();
    let seen = t.seen.lock().unwrap();
    assert_eq!(seen[0].url, USAGE_URL);
    assert_eq!(seen[1].url, PROFILE_URL);
    for s in seen.iter() {
        assert_eq!(s.bearer.as_deref(), Some("sk-sample-token-not-real"));
        assert_eq!(s.timeout_secs, 20);
        let h = |n: &str| {
            s.headers
                .iter()
                .find(|(k, _)| k == n)
                .map(|(_, v)| v.as_str())
        };
        assert_eq!(h("anthropic-beta"), Some("oauth-2025-04-20"));
        assert_eq!(h("Accept"), Some("application/json"));
        assert!(h("User-Agent").unwrap().starts_with("agent-usage/"));
        // the token travels as the bearer only, never in a plain header
        assert!(s.headers.iter().all(|(_, v)| !v.contains("sk-sample")));
    }
}

#[test]
fn a_request_never_shows_its_token() {
    let t = FakeTransport::new();
    let req = client(&t).request(USAGE_URL, &token());
    assert!(!format!("{req:?}").contains("sk-sample"));
}

#[test]
fn rejected_sign_in_401_and_403() {
    for code in [401, 403] {
        let t = FakeTransport::new();
        t.reply("usage", code, "{}");
        assert_eq!(
            client(&t).fetch_usage(&token()).unwrap_err(),
            Failure::SignInRejected,
            "{code}"
        );
    }
}

#[test]
fn busy_429() {
    let t = FakeTransport::new();
    t.reply("usage", 429, r#"{"error":"rate_limited"}"#);
    assert_eq!(
        client(&t).fetch_usage(&token()).unwrap_err(),
        Failure::RateLimited
    );
}

#[test]
fn any_other_status_is_an_http_failure() {
    for code in [500, 502, 503, 404, 302, 418] {
        let t = FakeTransport::new();
        t.reply("usage", code, "whatever");
        assert_eq!(
            client(&t).fetch_usage(&token()).unwrap_err(),
            Failure::Http(i64::from(code))
        );
    }
}

#[test]
fn no_connection_is_offline_and_other_network_failures_keep_their_words() {
    let t = FakeTransport::new();
    t.fail("usage", TransportError::Offline);
    assert_eq!(
        client(&t).fetch_usage(&token()).unwrap_err(),
        Failure::Network("offline".into())
    );
    t.fail("usage", TransportError::Other("timed out".into()));
    assert_eq!(
        client(&t).fetch_usage(&token()).unwrap_err(),
        Failure::Network("timed out".into())
    );
}

#[test]
fn a_200_that_is_not_a_usage_answer_is_an_unexpected_reply() {
    for body in [
        "<html>maintenance</html>",
        "",
        "{}",
        "[1,2]",
        r#"{"five_hour":"x"}"#,
        "null",
    ] {
        let t = FakeTransport::new();
        t.reply("usage", 200, body);
        assert_eq!(
            client(&t).fetch_usage(&token()).unwrap_err(),
            Failure::UnexpectedReply,
            "body {body:?}"
        );
    }
}

#[test]
fn the_profile_reply_gives_ids_name_and_plan() {
    let t = FakeTransport::new();
    t.reply("profile", 200, PROFILE_BODY);
    let p = client(&t).look_up_profile(&token()).expect("profile");
    assert_eq!(p.email.as_deref(), Some("ann@example.com"));
    assert_eq!(p.account_id.as_deref(), Some("acct-1"));
    assert_eq!(p.organization_id.as_deref(), Some("org-1"));
    assert_eq!(p.organization_name.as_deref(), Some("Side Lab"));
    let plan = p.plan.expect("plan facts");
    assert_eq!(plan.org_type.as_deref(), Some("claude_max"));
}

#[test]
fn a_profile_look_that_is_not_a_200_has_no_answer() {
    for code in [401, 403, 429, 500] {
        let t = FakeTransport::new();
        t.reply("profile", code, PROFILE_BODY);
        assert!(client(&t).look_up_profile(&token()).is_none(), "{code}");
    }
    let t = FakeTransport::new();
    t.fail("profile", TransportError::Offline);
    assert!(client(&t).look_up_profile(&token()).is_none());
}

#[test]
fn a_200_profile_with_a_garbage_body_names_nothing() {
    let t = FakeTransport::new();
    t.reply("profile", 200, "<html>");
    let p = client(&t).look_up_profile(&token()).expect("answered");
    assert_eq!(p, Default::default());
}
