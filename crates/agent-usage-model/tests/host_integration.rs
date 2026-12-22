//! What a host integrating the reader needs from the host surface: a parse that feeds an event
//! unchanged, events that say what is wrong with them, a view of the reader, the renew rules,
//! and a restart that does not wait for an answer nobody will give. Sample data only.

use agent_usage_model::claude::reader::SignInRead;
use agent_usage_model::host::{self, ReaderHandle};
use agent_usage_model::{Error, Usage};
use serde_json::{json, Value};

const NOW: f64 = 1_900_000_000.0;

fn body() -> Value {
    json!({
        "five_hour": {"utilization": 100, "resets_at": "2030-03-17T20:00:00Z"},
        "seven_day": {"utilization": 7.5, "resets_at": "2030-03-20T00:00:00Z"},
        "extra_usage": {"is_enabled": true, "currency": "USD", "decimal_places": 2,
                        "used_credits": 640, "monthly_limit": 1000},
        "limits": [],
    })
}

fn new_reader(linked: Value) -> Value {
    host::eval("reader.new", &json!({"firstFetch": NOW, "linked": linked})).unwrap()["reader"]
        .clone()
}

fn step(reader: &Value, event: Value) -> Value {
    host::eval("reader.handle", &json!({"reader": reader, "event": event})).unwrap()
}

fn token_event(generation: u32) -> Value {
    json!({"event": "signInRead", "generation": generation, "now": NOW,
           "read": {"kind": "token", "key": "k1", "expiresAt": NOW + 8.0 * 3600.0, "plan": "max"}})
}

/// A reader asked for the usage under `k1`, generation 0.
fn asking() -> Value {
    let r = new_reader(json!({"account": "acct-1", "organization": "org-1"}));
    let s = step(
        &r,
        json!({"event": "tick", "now": NOW, "statusLine": null, "folderThere": true}),
    );
    step(&s["reader"], token_event(0))
}

/// The reader answered with `reading`, and the profile look named the account the reader is
/// linked to: the numbers are taken.
fn taken(asked: &Value, reading: Value) -> Value {
    let a = step(
        &asked["reader"],
        json!({"event": "usageAnswer", "usage": reading, "key": "k1", "asked": NOW,
               "generation": 0, "now": NOW + 1.0}),
    );
    step(
        &a["reader"],
        json!({"event": "lookupAnswer", "email": "ann@example.com", "key": "k1", "asked": NOW,
               "generation": 0, "expected": null, "now": NOW + 2.0,
               "account": "acct-1", "organization": "org-1"}),
    )
}

/// The read failed, and so did the Claude Code ask that follows a direct failure.
fn failed_twice(asked: &Value, failure: Value) -> Value {
    let event = json!({"event": "usageFailed", "failure": failure, "asked": NOW,
                       "generation": 0, "now": NOW + 1.0, "key": "k1"});
    let first = step(&asked["reader"], event.clone());
    step(&first["reader"], event)
}

// -- M2: the parse is the event form --------------------------------------------------------

#[test]
fn usage_parse_gives_the_reading_an_event_takes_unchanged() {
    let parsed = host::eval(
        "usage.parse",
        &json!({"body": body(), "now": NOW + 1.0, "source": "endpoint"}),
    )
    .unwrap();
    let reading = parsed["reading"].clone();
    assert_eq!(reading["fiveHourResets"], parsed["fiveHourResetsAt"]);
    assert!(
        reading["fiveHourResets"].is_number(),
        "the resets are there"
    );
    assert_eq!(
        reading["credits"]["used"], "6.40",
        "decimal credits are exact text"
    );
    // the reading is what the model's own reading writes, and reads back to the same one
    let usage: Usage = host::usage_from_json(&reading).unwrap();
    assert_eq!(host::usage_to_json(&usage), reading);

    let asked = asking();
    let after = taken(&asked, reading.clone());
    let machine = ReaderHandle::restore(&after["reader"]).unwrap();
    let held = machine
        .machine()
        .usage()
        .expect("the reader took the reading");
    assert_eq!(held.five_hour, Some(100.0));
    assert_eq!(held.weekly, Some(7.5));
    assert_eq!(
        held.credits.as_ref().unwrap().used.unwrap().to_string(),
        "6.40"
    );
    assert!(held.five_hour_resets.is_some() && held.weekly_resets.is_some());
}

#[test]
fn usage_claude_code_gives_the_same_reading_form() {
    let line = json!({"type": "control_response", "response": {
        "request_id": "u1", "subtype": "success",
        "response": {"rate_limits": body()}}});
    let out = host::eval(
        "usage.claude_code",
        &json!({"lines": [line], "requestId": "u1", "now": NOW + 1.0, "source": "Claude Code"}),
    )
    .unwrap();
    let reading = out["usage"]["reading"].clone();
    assert_eq!(reading["source"], "Claude Code");
    assert_eq!(reading["credits"]["used"], "6.40");
    let asked = asking();
    let after = taken(&asked, reading.clone());
    let m = ReaderHandle::restore(&after["reader"]).unwrap();
    assert_eq!(
        m.machine().usage().unwrap().five_hour_resets,
        parsed_resets(&reading)
    );
    // and a parse of nothing has no reading
    let none = host::eval(
        "usage.claude_code",
        &json!({"lines": [], "now": NOW, "source": "Claude Code"}),
    )
    .unwrap();
    assert!(none["usage"].is_null());
}

fn parsed_resets(reading: &Value) -> Option<f64> {
    reading["fiveHourResets"].as_f64()
}

#[test]
fn the_contract_surface_keeps_its_own_shape() {
    let out = agent_usage_model::contract::eval("usage.parse", &json!({"body": body()})).unwrap();
    assert!(out.get("reading").is_none());
}

// -- M3: events -------------------------------------------------------------------------------

#[test]
fn a_seat_in_an_event_needs_no_provider() {
    for event in [
        json!({"event": "profile", "poll": 300, "linked": {"account": "a", "organization": "o"}}),
        json!({"event": "folderLooked", "changed": false, "now": NOW,
               "seen": {"account": "a", "organization": null, "email": "ann@example.com"}}),
    ] {
        host::event_from_json(&event).unwrap();
    }
    // and a provider that is given is still read
    host::event_from_json(
        &json!({"event": "profile", "poll": 300, "linked": {"provider": "claude", "account": "a"}}),
    )
    .unwrap();
}

#[test]
fn a_failure_as_the_read_reports_it_is_an_events_failure() {
    let own = |f: Value| {
        host::event_from_json(&json!({"event": "usageFailed", "failure": f, "asked": NOW,
                                      "generation": 0, "now": NOW, "key": "k1"}))
    };
    for f in [
        json!({"kind": "busy"}),
        json!({"kind": "http", "httpStatus": 500}),
        json!({"kind": "offline"}),
        json!({"kind": "network", "message": "timed out"}),
        json!({"kind": "signInRejected"}),
        json!({"kind": "unexpectedReply"}),
        // the event's own forms still work
        json!("rateLimited"),
        json!({"http": 500}),
        json!({"network": "offline"}),
    ] {
        own(f.clone()).unwrap_or_else(|e| panic!("{f}: {e}"));
    }
    // and the same failure gives the same state
    let asked = asking();
    let a = failed_twice(&asked, json!({"kind": "busy"}));
    let b = failed_twice(&asked, json!("rateLimited"));
    assert_eq!(a["state"], b["state"]);
    assert_eq!(a["state"], "rateLimited");
    assert!(matches!(
        own(json!({"kind": "weird"})),
        Err(Error::BadInput(_))
    ));
}

#[test]
fn a_field_an_event_does_not_have_is_refused_by_name() {
    let tick = json!({"event": "tick", "now": NOW, "folderThere": true, "status_line": {"x": 1}});
    match host::event_from_json(&tick) {
        Err(Error::BadInput(why)) => assert!(why.contains("status_line"), "{why}"),
        other => panic!("{other:?}"),
    }
    // a reading with the contract's old member names is not taken as one either
    let reading =
        json!({"fiveHour": 1.0, "fiveHourResetsAt": NOW, "fetchedAt": NOW, "source": "endpoint"});
    let e = json!({"event": "usageAnswer", "usage": reading, "key": "k", "asked": NOW,
                   "generation": 0, "now": NOW});
    match host::event_from_json(&e) {
        Err(Error::BadInput(why)) => assert!(why.contains("fiveHourResetsAt"), "{why}"),
        other => panic!("{other:?}"),
    }
}

// -- money never refuses an event ---------------------------------------------------------------

/// A reading as an event carries it, with `credits` as given.
fn reading_with_credits(credits: Value) -> Value {
    json!({"fiveHour": 10.0, "fiveHourResets": null, "weekly": 5.0, "weeklyResets": null,
           "fetchedAt": NOW, "source": "endpoint", "scoped": [], "credits": credits,
           "noFiveHour": false})
}

fn credits(used: Value, cap: Value) -> Value {
    json!({"enabled": true, "used": used, "cap": cap, "currency": "USD", "out": false,
           "spentAt": null})
}

#[test]
fn an_amount_that_cannot_be_one_is_unknown_and_never_refuses_the_event() {
    let big = "170141183460469231731687303715884105728"; // 2^127, one past an i128
    let cases: Vec<(Value, Option<&str>)> = vec![
        // usable: kept exactly
        (json!("4.20"), Some("4.20")),
        (json!("-0.5"), Some("-0.5")),
        (json!(7), Some("7")),
        (json!(-7), Some("-7")),
        (
            json!("170141183460469231731687303715884105727"),
            Some("170141183460469231731687303715884105727"),
        ),
        // not usable: unknown
        (json!(big), None),
        (json!(format!("-{big}")), None),
        (json!("1.7e38"), None),
        (json!("1e3"), None),
        (json!("1E+3"), None),
        (json!("4.2e1"), None),
        (json!("garbage"), None),
        (json!(""), None),
        (json!("-"), None),
        (json!("."), None),
        (json!("1,5"), None),
        (json!(" 4.20"), None),
        (json!("+4.20"), None),
        (json!("0.0000000000000000000000000000001"), None), // 31 places
        (json!(1.7e38), None),
        (json!(1e300), None),
        (json!(6.4), None),
        (json!(true), None),
        (json!([1, 2]), None),
        (json!({"a": 1}), None),
        (Value::Null, None),
    ];
    for (amount, want) in cases {
        let reading = reading_with_credits(credits(amount.clone(), amount.clone()));
        // the reading itself
        let usage = host::usage_from_json(&reading)
            .unwrap_or_else(|e| panic!("{amount}: the reading was refused: {e:?}"));
        let c = usage.credits.expect("the credits stay");
        assert_eq!(c.used.map(|d| d.to_string()).as_deref(), want, "{amount}");
        assert_eq!(c.cap.map(|d| d.to_string()).as_deref(), want, "{amount}");
        assert_eq!(
            c.currency.as_deref(),
            Some("USD"),
            "{amount}: the rest of it stays"
        );
        assert!(c.enabled);

        // the events that carry one
        let answer = json!({"event": "usageAnswer", "usage": reading, "key": "k1", "asked": NOW,
                            "generation": 0, "now": NOW + 1.0});
        host::event_from_json(&answer).unwrap_or_else(|e| panic!("{amount}: {e:?}"));
        let adopt = json!({"event": "adopt", "usage": reading, "loginEmail": null, "owner": null,
                           "plan": null, "renewNote": null});
        host::event_from_json(&adopt).unwrap_or_else(|e| panic!("{amount}: {e:?}"));
        // and the reader takes them
        let r = new_reader(json!({"account": "acct-1", "organization": "org-1"}));
        assert!(host::eval("reader.handle", &json!({"reader": r, "event": adopt})).is_ok());
    }
    // one amount unusable and the other not: each on its own
    let usage =
        host::usage_from_json(&reading_with_credits(credits(json!(big), json!("50")))).unwrap();
    let c = usage.credits.unwrap();
    assert!(c.used.is_none());
    assert_eq!(c.cap.unwrap().to_string(), "50");
    // a member that is missing is unknown, as before
    let mut c = credits(json!("1"), json!("2"));
    c.as_object_mut().unwrap().remove("used");
    let usage = host::usage_from_json(&reading_with_credits(c)).unwrap();
    assert!(usage.credits.unwrap().used.is_none());
    // what is not money is still refused: a member of the credits it has no name for
    let mut c = credits(json!("1"), json!("2"));
    c["extra"] = json!(1);
    assert!(host::usage_from_json(&reading_with_credits(c)).is_err());
    // a reader snapshot with such an amount restores too
    let snapshot = {
        let r = new_reader(json!({"account": "acct-1", "organization": "org-1"}));
        let mut s = r.clone();
        s["usage"] = reading_with_credits(credits(json!(big), json!("1e3")));
        s
    };
    let restored = ReaderHandle::restore(&snapshot).expect("a snapshot with an unusable amount");
    assert!(restored
        .machine()
        .usage()
        .unwrap()
        .credits
        .as_ref()
        .unwrap()
        .used
        .is_none());
}

// -- times survive JSON ------------------------------------------------------------------------

#[test]
fn a_time_with_microseconds_survives_json_exactly() {
    // the dependency's `float_roundtrip` is what makes `1800000000.123456` read back as the f64
    // it was written from (without it a reading can come back one step off)
    let mut x: u64 = 0x2545_F491_4F6C_DD1D;
    let mut trips = 0;
    for i in 0..40_000 {
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        // up to 4e8 seconds past 1.8e9, with six decimal places
        let t = 1_800_000_000.0 + (x % 400_000_000_000_000) as f64 / 1e6;
        let text = serde_json::to_string(&json!({"t": t})).unwrap();
        let back: Value = serde_json::from_str(&text).unwrap();
        assert_eq!(back["t"].as_f64().unwrap().to_bits(), t.to_bits(), "{text}");
        // and through a reading, a snapshot and a view, over and over
        if i % 40 == 0 {
            let mut reading = reading_with_credits(Value::Null);
            reading["fetchedAt"] = json!(t);
            reading["fiveHourResets"] = json!(t + 0.000001);
            let mut v = reading.clone();
            for _ in 0..5 {
                let usage = host::usage_from_json(&v).unwrap();
                let text = serde_json::to_string(&host::usage_to_json(&usage)).unwrap();
                v = serde_json::from_str(&text).unwrap();
                trips += 1;
            }
            assert_eq!(
                v["fetchedAt"].as_f64().unwrap().to_bits(),
                t.to_bits(),
                "{t}"
            );
            assert_eq!(
                v["fiveHourResets"].as_f64().unwrap().to_bits(),
                (t + 0.000001).to_bits()
            );
        }
    }
    assert!(trips > 0);
    // the reader's snapshot, many round trips
    let mut r = new_reader(json!({"account": "acct-1", "organization": "org-1"}));
    let ev = json!({"event": "tick", "now": 1_800_000_000.123_456, "statusLine": null,
                    "folderThere": true});
    r = step(&r, ev)["reader"].clone();
    let first = r.to_string();
    for _ in 0..50 {
        let text = r.to_string();
        let h = ReaderHandle::restore(&serde_json::from_str(&text).unwrap()).unwrap();
        r = h.snapshot();
    }
    assert_eq!(r.to_string(), first);
    let view = view_at(&r, 1_800_000_000.123_456);
    assert_eq!(view["lastLoginRead"], Value::Null);
}

// -- the view -----------------------------------------------------------------------------------

#[test]
fn the_view_says_what_a_host_shows_of_the_reader() {
    let asked = asking();
    let failed = failed_twice(
        &asked,
        json!({"kind": "network", "message": "it said \"no\""}),
    );
    let view = host::eval(
        "reader.view",
        &json!({"reader": failed["reader"], "now": NOW + 2.0}),
    )
    .unwrap();
    for key in [
        "state",
        "stateKind",
        "failureReason",
        "usage",
        "held",
        "unconfirmed",
        "creditsAt",
        "numbersOwner",
        "numbersAccount",
        "numbersOrganization",
        "numbersKey",
        "generation",
        "stopped",
        "renewing",
        "nextFetch",
        "noPlanSince",
        "plan",
        "renewNote",
        "failing",
        "inFlight",
        "onOtherAccount",
        "watchesSignIn",
        "resetReadAt",
        "loginEmail",
        "kept",
        "loginRejected",
        "lastLoginRead",
        "rewriteDue",
        "timing",
    ] {
        assert!(view.get(key).is_some(), "{key} is missing: {view}");
    }
    assert_eq!(view["stateKind"], "failed");
    assert_eq!(
        view["failureReason"], "it said \"no\"",
        "the reason is the words, not the escaped state word"
    );
    assert_ne!(view["state"], view["failureReason"]);
    assert_eq!(view["failing"], true);
    assert_eq!(view["usage"], Value::Null);

    // numbers: a reading taken, whose they are, a reset to read for
    let parsed = host::eval(
        "usage.parse",
        &json!({"body": body(), "now": NOW + 1.0, "source": "endpoint"}),
    )
    .unwrap();
    let ok = step(
        &asked["reader"],
        json!({"event": "usageAnswer", "usage": parsed["reading"], "key": "k1", "asked": NOW,
               "generation": 0, "now": NOW + 1.0}),
    );
    let ok = step(
        &ok["reader"],
        json!({"event": "lookupAnswer", "email": "ann@example.com", "key": "k1", "asked": NOW,
               "generation": 0, "expected": null, "now": NOW + 2.0,
               "account": "acct-1", "organization": "org-1"}),
    );
    let view = ReaderHandle::restore(&ok["reader"])
        .unwrap()
        .view(NOW + 3.0);
    assert_eq!(view["state"], "ok");
    assert_eq!(view["stateKind"], "ok");
    assert_eq!(view["failureReason"], Value::Null);
    assert_eq!(view["numbersOwner"], "ann@example.com");
    assert_eq!(view["numbersAccount"], "acct-1");
    assert_eq!(view["numbersOrganization"], "org-1");
    assert_eq!(view["usage"]["fiveHour"], 100.0);
    assert!(
        view["resetReadAt"].is_number(),
        "a full limit has its reset read planned"
    );
    assert_eq!(view["unconfirmed"], false);
    assert_eq!(view["held"], Value::Null);
    assert_eq!(view["stopped"], false);
}

fn view_at(reader: &Value, now: f64) -> Value {
    host::eval("reader.view", &json!({"reader": reader, "now": now})).unwrap()
}

#[test]
fn the_view_says_what_the_reader_knows_of_its_sign_in() {
    // a reader that has not looked: every member is there, with nothing in it
    let fresh = new_reader(json!({"account": "acct-1", "organization": "org-1"}));
    let v = view_at(&fresh, NOW);
    assert_eq!(v["loginEmail"], Value::Null);
    assert_eq!(v["kept"], Value::Null);
    assert_eq!(v["loginRejected"], false);
    assert_eq!(
        v["lastLoginRead"],
        Value::Null,
        "never read is null, like nextFetch"
    );
    assert_eq!(v["rewriteDue"], false);

    // a token was read: its key, when it lapses and its plan, never the token
    let asked = asking();
    let v = view_at(&asked["reader"], NOW + 1.0);
    assert_eq!(
        v["kept"],
        json!({"kind": "token", "key": "k1", "expiresAt": NOW + 8.0 * 3600.0, "plan": "max"})
    );
    assert_eq!(v["lastLoginRead"], NOW);
    assert_eq!(v["loginEmail"], Value::Null, "no account looked up yet");
    assert!(v["lastLoginRead"].is_number() && v["kept"]["expiresAt"].is_number());

    // the account lookup's address, once it answers
    let done = taken(&asked, {
        let parsed = host::eval(
            "usage.parse",
            &json!({"body": body(), "now": NOW + 1.0, "source": "endpoint"}),
        )
        .unwrap();
        parsed["reading"].clone()
    });
    assert_eq!(
        view_at(&done["reader"], NOW + 3.0)["loginEmail"],
        "ann@example.com"
    );

    // a token that says neither when it lapses nor its plan
    let r = new_reader(json!({"account": "acct-1", "organization": "org-1"}));
    let s = step(
        &r,
        json!({"event": "tick", "now": NOW, "statusLine": null, "folderThere": true}),
    );
    let bare = step(
        &s["reader"],
        json!({"event": "signInRead", "generation": 0, "now": NOW,
               "read": {"kind": "token", "key": "k2", "expiresAt": null, "plan": null}}),
    );
    assert_eq!(
        view_at(&bare["reader"], NOW)["kept"],
        json!({"kind": "token", "key": "k2", "expiresAt": null, "plan": null})
    );

    // the sign-ins that are no token carry their kind alone
    for kind in ["notFound", "denied", "unreadable"] {
        let r = step(
            &s["reader"],
            json!({"event": "signInRead", "generation": 0, "now": NOW + 5.0,
                   "read": {"kind": kind}}),
        );
        assert_eq!(
            view_at(&r["reader"], NOW + 5.0)["kept"],
            json!({"kind": kind, "key": null, "expiresAt": null, "plan": null}),
            "{kind}"
        );
        assert_eq!(view_at(&r["reader"], NOW + 5.0)["lastLoginRead"], NOW + 5.0);
    }

    // the endpoint refused the sign-in
    let refused = step(
        &asked["reader"],
        json!({"event": "usageFailed", "failure": "signInRejected", "asked": NOW,
               "generation": 0, "now": NOW + 1.0, "key": "k1"}),
    );
    assert_eq!(
        view_at(&refused["reader"], NOW + 1.0)["loginRejected"],
        true
    );

    // a refresh asked for: the next save writes the record whether or not anything changed
    let refresh = step(&fresh, json!({"event": "refreshRequested"}));
    assert_eq!(view_at(&refresh["reader"], NOW)["rewriteDue"], true);
}

#[test]
fn a_token_never_enters_the_reader_so_the_view_cannot_show_one() {
    // an event takes a key, not a token: a member that names one is refused by name
    let r = new_reader(json!({"account": "acct-1", "organization": "org-1"}));
    let with_token = json!({"event": "signInRead", "generation": 0, "now": NOW,
        "read": {"kind": "token", "key": "k1", "token": "sk-sample-secret", "expiresAt": null, "plan": null}});
    assert!(host::eval("reader.handle", &json!({"reader": r, "event": with_token})).is_err());
    // the key in the view is the key the host gave and nothing else
    let asked = asking();
    let v = view_at(&asked["reader"], NOW).to_string();
    let snap = asked["reader"].to_string();
    for text in [&v, &snap] {
        assert!(!text.contains("sk-sample-secret") && !text.contains("\"token\":"));
    }
}

#[test]
fn every_kind_of_sign_in_refuses_a_token_and_keeps_its_form() {
    let r = new_reader(json!({"account": "acct-1", "organization": "org-1"}));
    let token = json!({"kind": "token", "key": "k1", "expiresAt": null, "plan": null});
    for form in [
        token,
        json!({"kind": "notFound"}),
        json!({"kind": "denied"}),
        json!({"kind": "unreadable"}),
    ] {
        let kind = form["kind"].as_str().unwrap().to_string();
        // as it is written: read back and written again, byte for byte
        let read: SignInRead = serde_json::from_value(form.clone()).unwrap();
        assert_eq!(serde_json::to_value(&read).unwrap(), form, "{kind}");
        if kind != "token" {
            let text = format!(r#"{{"kind":"{kind}"}}"#);
            assert_eq!(serde_json::to_string(&read).unwrap(), text);
        }

        let event = json!({"event": "signInRead", "generation": 0, "now": NOW, "read": form});
        let kept = step(&r, event.clone())["reader"].clone();
        assert_eq!(kept["kept"], form, "{kind}: the snapshot's form");
        let restored = ReaderHandle::restore(&kept).unwrap();
        assert_eq!(restored.snapshot(), kept, "{kind}: restored as it was");

        // the same with a token: refused by name, in an event and in a snapshot
        let mut stray = event.clone();
        stray["read"]["token"] = json!("sk-sample-secret");
        let why = host::eval("reader.handle", &json!({"reader": r, "event": stray}))
            .expect_err(&kind)
            .to_string();
        assert!(why.contains("unknown field `token`"), "{kind}: {why}");
        let mut snapshot = kept.clone();
        snapshot["kept"]["token"] = json!("sk-sample-secret");
        assert!(ReaderHandle::restore(&snapshot).is_err(), "{kind}");
    }
}

#[test]
fn an_event_without_fields_refuses_a_token_and_keeps_its_form() {
    let r = new_reader(json!({"account": "acct-1", "organization": "org-1"}));
    for name in ["readNow", "refreshRequested", "written", "stop"] {
        // the bare form, as a host sends it, is taken and written again byte for byte
        let text = format!(r#"{{"event":"{name}"}}"#);
        let event: Value = serde_json::from_str(&text).unwrap();
        let read = host::event_from_json(&event).expect(name);
        assert_eq!(serde_json::to_string(&read).unwrap(), text);
        let after = step(&r, event.clone())["reader"].clone();
        let restored = ReaderHandle::restore(&after).unwrap();
        assert_eq!(restored.snapshot(), after, "{name}");

        let mut stray = event;
        stray["token"] = json!("sk-sample-secret");
        let why = host::eval("reader.handle", &json!({"reader": r, "event": stray}))
            .expect_err(name)
            .to_string();
        assert!(why.contains("unknown field `token`"), "{name}: {why}");
    }
}

// -- the reader's intervals -------------------------------------------------------------------

fn timing_of_new(config: Value) -> Result<Value, Error> {
    let mut config = config;
    config["firstFetch"] = json!(NOW);
    let made = host::eval("reader.new", &config)?;
    Ok(view_at(&made["reader"], NOW)["timing"].clone())
}

#[test]
fn a_reader_shows_the_intervals_it_has_and_takes_them_in_its_config() {
    // the defaults: what the library has today, all of them in the view
    let defaults = timing_of_new(json!({})).unwrap();
    assert_eq!(
        defaults,
        json!({"poll": 300.0, "signInRetry": 60.0, "keptSignInRetry": 600.0, "expiresSoon": 60.0,
               "resetRereadFloor": 60.0, "backoffFloor": 120.0, "backoffCap": 600.0,
               "busyWaitCap": 600.0, "lookupRetry": 60.0, "lookupCap": 1800.0,
               "noPlanRecheck": 3600.0, "noPlanRetry": 300.0, "planCheckFloor": 600.0,
               "newSignInWindow": 300.0, "newSignInRetries": 4, "newSignInStep": 15.0,
               "renewSpacing": 1800.0, "endpointSource": "endpoint"})
    );
    // `timing` absent, null and empty are the same as the defaults
    for config in [json!({"timing": null}), json!({"timing": {}})] {
        assert_eq!(timing_of_new(config).unwrap(), defaults);
    }

    // the shorthands, as before
    let t = timing_of_new(json!({"pollSeconds": 120, "endpointSource": "my endpoint"})).unwrap();
    assert_eq!(t["poll"], 120.0);
    assert_eq!(t["endpointSource"], "my endpoint");

    // any member, the rest as they were
    let t = timing_of_new(json!({"timing": {"signInRetry": 5, "newSignInRetries": 2,
                                            "renewSpacing": 90.5, "lookupCap": null}}))
    .unwrap();
    let mut want = defaults.clone();
    want["signInRetry"] = json!(5.0);
    want["newSignInRetries"] = json!(2);
    want["renewSpacing"] = json!(90.5);
    assert_eq!(t, want);

    // timing without `poll` or `endpointSource` leaves the shorthands in force
    let t = timing_of_new(json!({"pollSeconds": 45, "endpointSource": "x",
                                 "timing": {"backoffCap": 1000}}))
    .unwrap();
    assert_eq!(
        (t["poll"].clone(), t["endpointSource"].clone()),
        (json!(45.0), json!("x"))
    );
    assert_eq!(t["backoffCap"], 1000.0);

    // both given: the member of `timing` wins
    let t = timing_of_new(json!({"pollSeconds": 45, "endpointSource": "short",
                                 "timing": {"poll": 90, "endpointSource": "long"}}))
    .unwrap();
    assert_eq!(
        (t["poll"].clone(), t["endpointSource"].clone()),
        (json!(90.0), json!("long"))
    );
    // (and a null in `timing` does not override the shorthand)
    let t = timing_of_new(json!({"pollSeconds": 45, "timing": {"poll": null}})).unwrap();
    assert_eq!(t["poll"], 45.0);

    // the intervals are the reader's: they drive it
    let r = host::eval(
        "reader.new",
        &json!({"firstFetch": NOW, "timing": {"signInRetry": 5, "keptSignInRetry": 7}}),
    )
    .unwrap();
    let m = ReaderHandle::restore(&r["reader"]).unwrap();
    assert_eq!(m.machine().timing().sign_in_retry, 5.0);
    assert_eq!(m.machine().timing().kept_sign_in_retry, 7.0);
}

#[test]
fn a_timing_that_is_not_one_is_refused_by_name() {
    let refused = |timing: Value| match timing_of_new(json!({"timing": timing})) {
        Err(Error::BadInput(why)) => why,
        other => panic!("{other:?}"),
    };
    let why = refused(json!({"signInRetyr": 5}));
    assert!(
        why.contains("unknown field \"signInRetyr\"") && why.contains("signInRetry"),
        "{why}"
    );
    assert!(refused(json!({"poll": "300"})).contains("\"poll\""));
    assert!(refused(json!({"poll": -1})).contains("0 or more"));
    assert!(refused(json!({"endpointSource": 3})).contains("a text"));
    assert!(refused(json!({"newSignInRetries": 1.5})).contains("whole number"));
    assert!(refused(json!({"newSignInRetries": -1})).contains("whole number"));
    assert!(refused(json!({"newSignInRetries": 4_294_967_296_u64})).contains("whole number"));
    assert!(refused(json!({"renewSpacing": true})).contains("\"renewSpacing\""));
    assert!(refused(json!([1])).contains("object"));
    assert!(refused(json!("fast")).contains("object"));
    // a timing that is refused makes no reader, and firstFetch is still asked for
    assert!(host::eval("reader.new", &json!({"timing": {}})).is_err());
}

// -- when the sign-in is read again ------------------------------------------------------------

fn needs_read(reader: &Value, at: f64) -> bool {
    host::eval(
        "reader.needs_sign_in_read",
        &json!({"reader": reader, "now": at}),
    )
    .unwrap()["needsSignInRead"]
        .as_bool()
        .unwrap()
}

#[test]
fn the_sign_in_is_read_again_by_the_readers_rule() {
    let fresh = new_reader(json!({"account": "acct-1", "organization": "org-1"}));
    // none kept yet: read at once
    assert!(needs_read(&fresh, NOW));
    let ticked = step(
        &fresh,
        json!({"event": "tick", "now": NOW, "statusLine": null, "folderThere": true}),
    );
    let read = |kind: Value, at: f64| {
        step(
            &ticked["reader"],
            json!({"event": "signInRead", "generation": 0, "now": at, "read": kind}),
        )["reader"]
            .clone()
    };

    // a usable token: not until it is about to lapse (`expiresSoon`, 60 s)
    let token = read(
        json!({"kind": "token", "key": "k1", "expiresAt": NOW + 3600.0, "plan": null}),
        NOW,
    );
    assert!(!needs_read(&token, NOW + 1.0));
    assert!(!needs_read(&token, NOW + 3539.0));
    assert!(needs_read(&token, NOW + 3541.0));
    // a token with no expiry never lapses
    let forever = read(
        json!({"kind": "token", "key": "k1", "expiresAt": null, "plan": null}),
        NOW,
    );
    assert!(!needs_read(&forever, NOW + 86_400.0 * 365.0));
    // one that lapses within a minute is not usable: read again after `keptSignInRetry` (10 min)
    let lapsing = read(
        json!({"kind": "token", "key": "k1", "expiresAt": NOW + 30.0, "plan": null}),
        NOW,
    );
    assert!(!needs_read(&lapsing, NOW + 599.0));
    assert!(needs_read(&lapsing, NOW + 600.0));
    // one the endpoint refused: the same wait
    let refused = step(
        &token,
        json!({"event": "usageFailed", "failure": "signInRejected", "asked": NOW,
               "generation": 0, "now": NOW + 1.0, "key": "k1"}),
    )["reader"]
        .clone();
    assert!(!needs_read(&refused, NOW + 599.0));
    assert!(needs_read(&refused, NOW + 600.0));
    // a read that was denied waits `keptSignInRetry`; one not found or unreadable `signInRetry`
    let denied = read(json!({"kind": "denied"}), NOW);
    assert!(!needs_read(&denied, NOW + 599.0));
    assert!(needs_read(&denied, NOW + 600.0));
    for kind in ["notFound", "unreadable"] {
        let r = read(json!({"kind": kind}), NOW);
        assert!(!needs_read(&r, NOW + 59.0), "{kind}");
        assert!(needs_read(&r, NOW + 60.0), "{kind}");
    }
    // a refresh asked for forces it, whatever the schedule
    let forced = step(&token, json!({"event": "refreshRequested"}))["reader"].clone();
    assert!(needs_read(&forced, NOW + 1.0));
    // the intervals of the reader are the ones used
    let quick = host::eval(
        "reader.new",
        &json!({"firstFetch": NOW, "timing": {"signInRetry": 5}}),
    )
    .unwrap();
    let quick = step(
        &quick["reader"],
        json!({"event": "tick", "now": NOW, "statusLine": null, "folderThere": true}),
    );
    let quick = step(
        &quick["reader"],
        json!({"event": "signInRead", "generation": 0, "now": NOW, "read": {"kind": "notFound"}}),
    );
    assert!(!needs_read(&quick["reader"], NOW + 4.0));
    assert!(needs_read(&quick["reader"], NOW + 5.0));

    // `now` and `reader` are required
    assert!(host::eval("reader.needs_sign_in_read", &json!({"reader": fresh})).is_err());
    assert!(host::eval("reader.needs_sign_in_read", &json!({"now": NOW})).is_err());
}

// -- the inner fields (tests and diagnostics) ---------------------------------------------------

fn inspect(reader: &Value) -> Value {
    host::eval("reader.inspect", &json!({"reader": reader})).unwrap()
}

#[test]
fn inspect_answers_the_inner_fields_the_check_programs_read() {
    let fresh = new_reader(json!({"account": "acct-1", "organization": "org-1",
                                  "email": "ann@example.com"}));
    let v = inspect(&fresh);
    let want = json!({
        "timing": view_at(&fresh, NOW)["timing"],
        "linked": {"provider": "claude", "account": "acct-1", "organization": "org-1",
                   "email": "ann@example.com"},
        "seen": null, "loginEmail": null, "loginAccount": null, "loginOrganization": null,
        "profileFor": null, "heldReads": 0, "ownerByKey": {}, "accountByKey": {},
        "organizationByKey": {}, "lookupFails": 0, "nextLookup": null, "planFacts": null,
        "planKey": null, "planCheckedAt": null, "claudeNoLimitsKey": null,
        "nextPlanCheck": null, "kept": null, "lastLoginRead": null, "expiredLineAt": null,
        "loginRejected": false, "forceLoginRead": false, "backoff": 0.0, "askedKey": null,
        "fallingBackFrom": null, "lastAsked": null, "rewriteDue": false,
        "signInChangedAt": null, "signInRetries": 0,
    });
    assert_eq!(v, want);
    // a reader linked to no account: `linked` is null
    let none = host::eval("reader.new", &json!({"firstFetch": NOW})).unwrap();
    assert_eq!(inspect(&none["reader"])["linked"], Value::Null);

    // every member is one of the snapshot's own (so a rename there cannot go unseen), and the
    // ones that are no times and no sign-in are the snapshot's values
    let asked = asking();
    let done = taken(
        &asked,
        host::eval(
            "usage.parse",
            &json!({"body": body(), "now": NOW + 1.0, "source": "endpoint"}),
        )
        .unwrap()["reading"]
            .clone(),
    );
    let v = inspect(&done["reader"]);
    let snapshot = done["reader"].as_object().unwrap();
    for (name, value) in v.as_object().unwrap() {
        let own = snapshot
            .get(name)
            .unwrap_or_else(|| panic!("{name} is not in the snapshot"));
        let is_time = own.is_string() && own.as_str().unwrap().starts_with("distant");
        let is_finite_time = name.ends_with("At") || name.ends_with("Read") || name == "nextLookup";
        if !is_time && !is_finite_time && name != "kept" && name != "timing" {
            assert_eq!(value, own, "{name}");
        }
    }
    assert_eq!(v["ownerByKey"], json!({"k1": "ann@example.com"}));
    assert_eq!(v["accountByKey"], json!({"k1": "acct-1"}));
    assert_eq!(v["organizationByKey"], json!({"k1": "org-1"}));
    assert_eq!(v["loginEmail"], "ann@example.com");
    assert_eq!(v["loginAccount"], "acct-1");
    assert_eq!(v["profileFor"], "k1");
    assert_eq!(v["kept"]["key"], "k1");
    assert_eq!(v["lastLoginRead"], NOW);

    // while a read is under way, the key it was asked with; a failure being fallen back from
    assert_eq!(inspect(&asked["reader"])["askedKey"], "k1");
    let first = step(
        &asked["reader"],
        json!({"event": "usageFailed", "failure": {"http": 500}, "asked": NOW,
               "generation": 0, "now": NOW + 1.0, "key": "k1"}),
    );
    let v = inspect(&first["reader"]);
    assert_eq!(v["fallingBackFrom"], json!({"http": 500}));
    assert_eq!(v["lastAsked"], NOW);

    // the plan facts of a profile reply, and the sign-in they are for
    let looked = step(
        &asked["reader"],
        json!({"event": "planLooked", "key": "k1", "asked": NOW, "generation": 0, "now": NOW + 2.0,
               "facts": {"orgType": "claude_max", "tier": null, "billing": null, "status": null,
                         "subscriptionCreatedAt": null, "hasMax": true, "hasPro": false}}),
    );
    let v = inspect(&looked["reader"]);
    assert_eq!(v["planFacts"]["orgType"], "claude_max");
    assert_eq!(v["planFacts"]["hasMax"], true);
    assert_eq!(v["planKey"], "k1");
    assert_eq!(v["planCheckedAt"], NOW + 2.0);

    // a sign-in the endpoint refused
    let refused = step(
        &asked["reader"],
        json!({"event": "usageFailed", "failure": "signInRejected", "asked": NOW,
               "generation": 0, "now": NOW + 1.0, "key": "k1"}),
    );
    let v = inspect(&refused["reader"]);
    assert_eq!(v["loginRejected"], true);
    assert_eq!(v["signInRetries"], 0);

    // it is for a reader: a snapshot is needed
    assert!(host::eval("reader.inspect", &json!({})).is_err());
    assert!(host::eval("reader.inspect", &json!({"reader": {"nope": 1}})).is_err());
}

// -- the renew rules ----------------------------------------------------------------------------

#[test]
fn the_renew_rules_are_host_ops() {
    let r = new_reader(json!({"account": "acct-1", "organization": "org-1"}));
    let renews = |folder: Value| {
        host::eval("reader.renews_in", &json!({"reader": r, "folder": folder})).unwrap()["renewsIn"]
            .clone()
    };
    assert_eq!(
        renews(json!({"account": "acct-1", "organization": "org-1"})),
        true
    );
    assert_eq!(
        renews(json!({"account": "acct-2", "organization": "org-1"})),
        false
    );
    let may = |auto: bool, folder: Value, last: Value, now: f64| {
        host::eval(
            "reader.may_renew_by_itself",
            &json!({"reader": r, "autoRenew": auto, "folder": folder, "lastAttempt": last, "now": now}),
        )
        .unwrap()["mayRenewByItself"]
            .clone()
    };
    let own = json!({"account": "acct-1", "organization": "org-1"});
    assert_eq!(may(true, own.clone(), Value::Null, NOW), true);
    assert_eq!(
        may(false, own.clone(), Value::Null, NOW),
        false,
        "Renew off"
    );
    assert_eq!(
        may(
            true,
            json!({"account": "acct-2", "organization": "org-1"}),
            Value::Null,
            NOW
        ),
        false,
        "another account in the folder"
    );
    assert_eq!(
        may(true, own.clone(), json!(NOW - 10.0), NOW),
        false,
        "tried a moment ago"
    );
    assert_eq!(
        may(true, own, json!(NOW - 86_400.0), NOW),
        true,
        "tried long ago"
    );
    assert!(host::eval("reader.renews_in", &json!({})).is_err());
}

// -- the profile --------------------------------------------------------------------------------

#[test]
fn profile_parse_names_the_organisation() {
    let reply = json!({"account": {"uuid": "acct-1", "email_address": "ann@example.com"},
                       "organization": {"uuid": "org-1", "name": "  Side Lab "}});
    let out = host::eval("profile.parse", &json!({"body": reply})).unwrap();
    assert_eq!(out["organizationName"], "Side Lab");
    let out = host::eval(
        "profile.parse",
        &json!({"body": {"organization": {"name": " "}}}),
    )
    .unwrap();
    assert_eq!(out["organizationName"], Value::Null);
}

#[test]
fn profile_parse_names_the_members_of_the_reply_and_never_their_values() {
    let reply = json!({"account": {"uuid": "secret-acct", "email_address": "ann@example.com",
                                   "has_claude_max": true, "full_name": "Ann Example"},
                       "organization": {"uuid": "secret-org", "name": "Side Lab",
                                        "organization_type": "claude_max"}});
    let out = host::eval("profile.parse", &json!({"body": reply})).unwrap();
    // sorted, in byte order
    assert_eq!(
        out["accountKeys"],
        json!(["email_address", "full_name", "has_claude_max", "uuid"])
    );
    assert_eq!(
        out["organizationKeys"],
        json!(["name", "organization_type", "uuid"])
    );
    // (the ids and the address are answered as their own members; the arrays hold names only)
    let keys = format!("{}{}", out["accountKeys"], out["organizationKeys"]);
    for value in [
        "secret-acct",
        "secret-org",
        "Ann Example",
        "ann@example.com",
    ] {
        assert!(!keys.contains(value), "{value} leaked into the key names");
    }
    assert_eq!(out["accountId"], "secret-acct");

    // a member that is missing, null, or not an object has no names
    for body in [
        json!({}),
        json!({"account": null, "organization": "none"}),
        json!({"account": [1, 2], "organization": 7}),
        json!({"account": {}, "organization": {}}),
    ] {
        let out = host::eval("profile.parse", &json!({"body": body})).unwrap();
        assert_eq!(out["accountKeys"], json!([]), "{body}");
        assert_eq!(out["organizationKeys"], json!([]), "{body}");
    }
    // a body that is not an object (text that is not JSON, an array) has none either
    let out = host::eval("profile.parse", &json!({"bodyText": "not json"})).unwrap();
    assert_eq!(out["accountKeys"], json!([]));
    assert_eq!(out["organizationKeys"], json!([]));
    let out = host::eval("profile.parse", &json!({"body": [1]})).unwrap();
    assert_eq!(out["organizationKeys"], json!([]));
    // no body at all answers null, as before
    assert_eq!(
        host::eval("profile.parse", &json!({})).unwrap(),
        Value::Null
    );
    // the key names are unicode-safe and sorted by code point
    let out = host::eval(
        "profile.parse",
        &json!({"body": {"account": {"b": 1, "B": 2, "é": 3, "a": 4}}}),
    )
    .unwrap();
    assert_eq!(out["accountKeys"], json!(["B", "a", "b", "é"]));
}

#[test]
fn the_contracts_profile_parse_does_not_carry_the_key_names() {
    let out = agent_usage_model::contract::eval(
        "profile.parse",
        &json!({"body": {"account": {"uuid": "a"}, "organization": {"uuid": "o"}}}),
    )
    .unwrap();
    assert!(out.get("accountKeys").is_none() && out.get("organizationKeys").is_none());
}

// -- restarting -----------------------------------------------------------------------------------

#[test]
fn a_reader_restored_mid_read_waits_for_nobody_after_resume() {
    let asked = asking();
    assert_eq!(asked["inFlight"], true);
    let kept = asked["reader"].clone();
    // restored as it was: the read is still "in flight", the next tick asks for nothing
    let mut stuck = ReaderHandle::restore(&kept).unwrap();
    let tick =
        json!({"event": "tick", "now": NOW + 86_400.0, "statusLine": null, "folderThere": true});
    let actions = stuck.handle_json(&tick).unwrap();
    assert!(
        actions
            .as_array()
            .unwrap()
            .iter()
            .all(|a| a["action"] == "save"),
        "{actions}"
    );
    // resumed: the read is forgotten, and the next tick starts again with the sign-in
    let mut resumed = ReaderHandle::resume(&kept).unwrap();
    assert!(!resumed.machine().in_flight());
    let actions = resumed.handle_json(&tick).unwrap();
    let first = &actions.as_array().unwrap()[0];
    assert_eq!(first["action"], "readSignIn", "{actions}");
    // the answer of the read that was under way is the old generation's and is dropped
    let before = ReaderHandle::resume(&kept).unwrap();
    let late = json!({"event": "usageFailed", "failure": "rateLimited", "asked": NOW,
                      "generation": 0, "now": NOW + 5.0, "key": "k1"});
    let mut after = before.clone();
    after.handle_json(&late).unwrap();
    assert_eq!(
        after.machine().backoff(),
        0.0,
        "an answer to a read that is gone counts for nothing"
    );
    // as an op
    let out = host::eval("reader.resume", &json!({"reader": kept})).unwrap();
    assert!(out["reader"].is_object());
}

// -- pace -------------------------------------------------------------------------------------------

#[test]
fn pace_in_a_host_call_refuses_a_snapshot_without_a_time() {
    let snaps = json!([{"five": 10.0, "fiveResetsAt": NOW + 3600.0}]);
    match host::eval(
        "pace.compute",
        &json!({"limit": "five_hour", "snapshots": snaps, "now": NOW}),
    ) {
        Err(Error::BadInput(why)) => assert!(why.contains("at"), "{why}"),
        other => panic!("{other:?}"),
    }
    let with_time = json!([{"at": NOW - 600.0, "five": 10.0, "fiveResetsAt": NOW + 3600.0},
                           {"at": NOW, "five": 20.0, "fiveResetsAt": NOW + 3600.0}]);
    assert!(host::eval(
        "pace.compute",
        &json!({"limit": "five_hour", "snapshots": with_time, "now": NOW})
    )
    .is_ok());
}
