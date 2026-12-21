//! The host surface (`host::eval`, `ReaderHandle`): the caller's clock and source are required,
//! readings carry when and where from, and a reader's state goes to JSON and back.

use agent_usage_model::claude::reader::{Action, FetchState, ReaderMachine, Timing};
use agent_usage_model::host::{self, ReaderHandle};
use agent_usage_model::{Error, Seat, Source};
use serde_json::{json, Value};

const NOW: f64 = 1_900_000_000.0;

fn usage_body() -> Value {
    json!({
        "five_hour": {"utilization": 42.0, "resets_at": "2030-03-17T20:00:00Z"},
        "seven_day": {"utilization": 7.5, "resets_at": "2030-03-20T00:00:00Z"},
        "extra_usage": {"is_enabled": true, "currency": "USD", "decimal_places": 2,
                        "used_credits": 640, "monthly_limit": 1000},
    })
}

#[test]
fn a_host_call_without_a_clock_or_source_is_refused() {
    let no_now = json!({"body": usage_body(), "source": "endpoint"});
    let no_source = json!({"body": usage_body(), "now": NOW});
    for input in [&no_now, &no_source] {
        match host::eval("usage.parse", input) {
            Err(Error::BadInput(why)) => assert!(why.contains("required"), "{why}"),
            other => panic!("expected a refusal, got {other:?}"),
        }
    }
    // the clock-needing ops refuse too, where the contract would have used its own
    for op in [
        "limit.current",
        "limit.full",
        "limit.blocker",
        "record.decode",
        "record.shown",
        "credits.old",
        "pace.compute",
        "pace.holds",
        "claude_status.parse",
    ] {
        assert!(
            matches!(host::eval(op, &json!({})), Err(Error::BadInput(_))),
            "{op} must need a clock"
        );
    }
    // an op that needs no clock does not ask for one
    assert!(host::eval("seat.key", &json!({"account": "A", "organization": "O"})).is_ok());
    assert!(matches!(
        host::eval("reader.script", &json!({})),
        Err(Error::UnknownOp(_))
    ));
}

#[test]
fn a_reading_says_when_and_where_from() {
    let out = host::eval(
        "usage.parse",
        &json!({"body": usage_body(), "now": NOW, "source": "endpoint"}),
    )
    .unwrap();
    assert_eq!(out["fetchedAt"], json!(NOW));
    assert_eq!(out["source"], "endpoint");
    assert_eq!(out["fiveHour"], 42.0);
    assert_eq!(out["fiveHourWindow"]["state"], "active");
    assert_eq!(out["weeklyWindow"]["percent"], 7.5);
    // money: a number for the contract's sake, and the exact text beside it
    assert_eq!(out["credits"]["usedDecimal"], "6.40");
    assert_eq!(out["credits"]["capDecimal"], "10.00");
    assert_eq!(out["credits"]["currency"], "USD");
    // another source word is kept as it is
    let out = host::eval(
        "usage.parse",
        &json!({"bodyText": usage_body().to_string(), "now": 5, "source": "my cache"}),
    )
    .unwrap();
    assert_eq!(out["source"], "my cache");
    assert_eq!(out["fetchedAt"], 5.0);
}

#[test]
fn claude_code_output_text_is_read_line_by_line() {
    let ok = json!({"type": "control_response", "response": {"request_id": "r7", "subtype": "success",
        "response": {"rate_limits": usage_body()}}});
    let output = format!("hello\n{ok}\n{{\"torn\":");
    let out = host::eval(
        "usage.claude_code",
        &json!({"output": output, "requestId": "r7", "now": NOW, "source": "Claude Code"}),
    )
    .unwrap();
    assert_eq!(out["usage"]["weekly"], 7.5);
    assert_eq!(out["usage"]["source"], "Claude Code");
    assert_eq!(out["saidNoLimits"], false);
}

#[test]
fn a_record_is_decoded_at_the_callers_now() {
    let file = json!({"state": "ok", "weekly": 10.0, "weeklyResets": NOW + 3600.0, "updatedAt": NOW - 60.0,
                      "source": "Claude Code"});
    let at = |now: f64| host::eval("record.decode", &json!({"file": file, "now": now})).unwrap();
    assert_eq!(at(NOW)["weekly"], 10.0);
    assert_eq!(at(NOW)["source"], "Claude Code");
    // a record whose times are more than 100 years from the caller's clock has no times
    assert_eq!(at(NOW + 200.0 * 365.0 * 86400.0)["updatedAt"], Value::Null);
}

#[test]
fn credits_are_old_without_a_record() {
    let old = |at: Value| {
        host::eval(
            "credits.old",
            &json!({"creditsAt": at, "pollMinutes": 5, "now": NOW}),
        )
        .unwrap()["old"]
            .clone()
    };
    assert_eq!(old(json!(NOW - 1000.0)), false);
    assert_eq!(old(json!(NOW - 2000.0)), true);
    assert_eq!(old(Value::Null), false);
}

fn token_event(now: f64, generation: u32) -> Value {
    json!({"event": "signInRead", "generation": generation, "now": now,
           "read": {"kind": "token", "key": "k1", "expiresAt": now + 8.0 * 3600.0, "plan": "max"}})
}

#[test]
fn a_reader_is_kept_as_text_between_calls() {
    let made = host::eval(
        "reader.new",
        &json!({"firstFetch": NOW, "linked": {"account": "acct-test-1", "organization": "org-test-1"}}),
    )
    .unwrap();
    assert_eq!(made["state"], "idle");
    // the snapshot is text a server can keep
    let kept = made["reader"].to_string();
    let reader: Value = serde_json::from_str(&kept).unwrap();

    let tick = json!({"event": "tick", "now": NOW, "statusLine": null, "folderThere": true});
    let step = host::eval("reader.handle", &json!({"reader": reader, "event": tick})).unwrap();
    assert_eq!(step["actions"][0]["action"], "readSignIn");
    assert_eq!(step["actions"][0]["generation"], 0);
    assert_eq!(step["actions"][1]["action"], "save");
    assert_eq!(step["inFlight"], true);

    let kept = step["reader"].to_string();
    let reader: Value = serde_json::from_str(&kept).unwrap();
    let step = host::eval(
        "reader.handle",
        &json!({"reader": reader, "event": token_event(NOW, 0)}),
    )
    .unwrap();
    let names: Vec<_> = step["actions"]
        .as_array()
        .unwrap()
        .iter()
        .map(|a| a["action"].as_str().unwrap().to_string())
        .collect();
    assert_eq!(names, ["keepSignIn", "lookUp", "fetchUsage"]);
    assert_eq!(step["actions"][2]["key"], "k1");
    assert_eq!(step["actions"][2]["asked"], json!(NOW));

    // a usage answer, as the host's own parse of the reply gave it
    let parsed = host::eval(
        "usage.parse",
        &json!({"body": usage_body(), "now": NOW + 1.0, "source": "endpoint"}),
    )
    .unwrap();
    assert_eq!(parsed["fetchedAt"], json!(NOW + 1.0));
    let usage = json!({"fiveHour": 42.0, "fiveHourResets": NOW + 3600.0, "weekly": 7.5,
                       "weeklyResets": NOW + 86400.0, "fetchedAt": NOW + 1.0, "source": "endpoint"});
    let answer = json!({"event": "usageAnswer", "usage": usage, "key": "k1", "asked": NOW,
                        "generation": 0, "now": NOW + 1.0});
    let step = host::eval(
        "reader.handle",
        &json!({"reader": step["reader"], "event": answer}),
    )
    .unwrap();
    // the account is not known yet: the reading is held, nothing taken
    assert_eq!(step["state"], "ok");
    let lookup = json!({"event": "lookupAnswer", "email": "ann@example.com", "key": "k1",
                        "asked": NOW, "generation": 0, "expected": null, "now": NOW + 2.0,
                        "account": "acct-test-1", "organization": "org-test-1"});
    let step = host::eval(
        "reader.handle",
        &json!({"reader": step["reader"], "event": lookup}),
    )
    .unwrap();
    assert_eq!(step["actions"][0]["action"], "numbersTaken");
    assert_eq!(step["actions"][0]["usage"]["weekly"], 7.5);
    assert_eq!(step["actions"][0]["usage"]["source"], "endpoint");
    assert_eq!(
        step["actions"][1]["action"], "planResetRead",
        "{:?}",
        step["actions"]
    );

    let restored = ReaderHandle::restore(&step["reader"]).unwrap();
    assert_eq!(restored.machine().numbers_owner(), Some("ann@example.com"));
    assert_eq!(restored.machine().usage().unwrap().weekly, Some(7.5));
    assert_eq!(restored.machine().state(), &FetchState::Ok);
}

#[test]
fn a_snapshot_round_trips_every_field_of_a_busy_reader() {
    let mut m = ReaderMachine::new(
        Timing::new(300.0, Source::Endpoint),
        Some(Seat::claude("acct-test-1", Some("org-test-1".into()), None)),
        NOW,
    );
    let mut h = ReaderHandle::new(m.clone());
    let fresh = h.snapshot();
    // a fresh reader holds the two infinities the wire form must carry
    assert_eq!(fresh["nextLookup"], "distantPast");
    assert_eq!(fresh["nextFetch"], json!(NOW));
    for event in [
        json!({"event": "tick", "now": NOW, "folderThere": true}),
        token_event(NOW, 0),
        json!({"event": "usageFailed", "failure": "rateLimited", "asked": NOW, "generation": 0, "now": NOW + 1.0}),
        json!({"event": "usageFailed", "failure": {"network": "Claude Code gave no numbers"}, "asked": NOW, "generation": 0, "now": NOW + 2.0}),
        json!({"event": "lookupFailed", "now": NOW + 3.0}),
    ] {
        h.handle_json(&event).unwrap();
        m.handle(agent_usage_model::host::event_from_json(&event).unwrap());
        let again = ReaderHandle::restore(&h.snapshot()).unwrap();
        assert_eq!(again.snapshot(), h.snapshot(), "after {event}");
        assert_eq!(again.snapshot(), m.snapshot(), "after {event}");
    }
    assert_eq!(h.machine().state(), &FetchState::RateLimited);
    assert_eq!(h.machine().backoff(), 120.0);
    assert!(h.machine().lookup_fails() == 1);
}

#[test]
fn events_and_actions_have_one_json_form() {
    let e = host::event_from_json(
        &json!({"event": "tick", "now": 3, "statusLine": null, "folderThere": false}),
    )
    .unwrap();
    assert_eq!(
        serde_json::to_value(&e).unwrap(),
        json!({"event": "tick", "now": 3.0, "statusLine": null, "folderThere": false})
    );
    assert!(matches!(
        host::event_from_json(&json!({"event": "nope"})),
        Err(Error::BadInput(_))
    ));
    assert!(matches!(
        host::event_from_json(&json!({"event": "tick"})),
        Err(Error::BadInput(_))
    ));
    let actions = host::actions_to_json(&[
        Action::Save,
        Action::PlanResetRead { at: Some(9.0) },
        Action::PlanResetRead { at: None },
    ]);
    assert_eq!(
        actions,
        json!([
            {"action": "save"},
            {"action": "planResetRead", "at": 9.0},
            {"action": "planResetRead", "at": null},
        ])
    );
    // a reading goes to JSON and back unchanged, an amount as exact text
    let u = host::usage_from_json(&json!({
        "weekly": 1.5, "fetchedAt": 10, "source": "endpoint",
        "credits": {"enabled": true, "used": "6.40", "cap": "10", "currency": "USD", "out": false}
    }))
    .unwrap();
    assert_eq!(host::usage_to_json(&u)["credits"]["used"], "6.40");
    assert_eq!(host::usage_from_json(&host::usage_to_json(&u)).unwrap(), u);
    assert!(host::usage_from_json(&json!({"weekly": "lots"})).is_err());
}

#[test]
fn a_snapshot_that_is_not_one_is_refused() {
    assert!(matches!(
        host::eval(
            "reader.handle",
            &json!({"reader": {"timing": 3}, "event": {}})
        ),
        Err(Error::BadInput(_))
    ));
    assert!(matches!(
        host::eval("reader.handle", &json!({})),
        Err(Error::BadInput(_))
    ));
    assert!(matches!(
        host::eval("reader.new", &json!({})),
        Err(Error::BadInput(_))
    ));
}
