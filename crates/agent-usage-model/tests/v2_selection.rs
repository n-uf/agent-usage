//! `contract/v2/fixtures/selection.json`: every case in every order of its records, against the
//! expected result and the schema.

mod v2_common;

use agent_usage_model::claude::usage::windows_v2;
use agent_usage_model::model::{Source, Usage};
use agent_usage_model::v2::{
    combine_pools, select_peek, select_peek_from, throttle_until, Conflict, Origin, PeekInput,
    PeekResultV1, RecordError, RecordV2, Refusal, SeatKey, TimeBasis, Timestamp, VerifiedIdentity,
};
use serde_json::{json, Value};
use v2_common::{fixture, list, orders, text, without_verdicts, Schemas};

/// Claude's own windows accumulate, so an old answer of Claude Code's that arrives more than a
/// minute after the provider's figure does not put the use back.
#[test]
fn a_stale_claude_code_answer_does_not_undo_the_providers_figure() {
    let seat = SeatKey::parse("anthropic/s-9de432187002a1d3").unwrap();
    let then = 1_798_016_400.0;
    let record = |at: f64, used: f64, source: &str, basis| {
        let mut u = Usage::empty(at, Source::Endpoint);
        u.five_hour = Some(used);
        u.five_hour_resets = Some(then + 3_600.0);
        u.weekly = Some(used);
        u.weekly_resets = Some(then + 86_400.0);
        let mut r = RecordV2::new(seat.clone(), "claude");
        r.windows = windows_v2(&u, &[], source, basis);
        r
    };
    let records = [
        record(then, 62.0, "subscription_api", TimeBasis::Source),
        record(then + 120.0, 54.0, "claude_code", TimeBasis::Capture),
    ];
    let as_of = Timestamp::from_epoch(then + 180.0).unwrap();
    let got = select_peek(&records, &seat, "claude", as_of, 300);
    let windows = got.snapshot.unwrap().windows;
    assert_eq!(windows.len(), 2);
    for w in windows {
        assert_eq!(w.window.source, "subscription_api", "{}", w.window.id);
        assert_eq!(
            w.conflict,
            Some(Conflict::CaptureRegression),
            "{}",
            w.window.id
        );
    }
}

#[test]
fn a_refusal_is_one_of_seven_words_and_the_schema_has_each() {
    let schemas = Schemas::load();
    let window = |refusal: &str| {
        json!({
            "schemaVersion": 2, "producerVersion": "0", "vendor": "anthropic", "product": "claude",
            "seatKey": "anthropic/s-9de432187002a1d3", "credits": [], "checks": [],
            "windows": [{
                "id": "weekly", "scope": "all", "cadence": {"kind": "fixed", "seconds": 604_800},
                "state": "active", "unit": "percent", "refusal": refusal,
                "observedAt": "2026-12-23T09:00:00Z", "timeBasis": "source",
                "source": "subscription_api",
            }],
        })
    };
    for word in [
        "limit_reached",
        "five_hour_limit",
        "weekly_limit",
        "out_of_credits",
        "spend_limit_reached",
        "plan_not_eligible",
        "other",
    ] {
        let r = RecordV2::from_value_strict(&window(word)).unwrap();
        assert_eq!(r.windows[0].refusal.map(Refusal::as_str), Some(word));
        let out = r.to_value();
        assert_eq!(out["windows"][0]["refusal"], word);
        assert_eq!(schemas.problems("record.schema.json#", &out), [""; 0]);
    }
    // a word from a newer writer is still a refusal
    let r = RecordV2::from_value(&window("something_new")).unwrap();
    assert_eq!(r.windows[0].refusal, Some(Refusal::Other));
    assert!(!schemas
        .problems("record.schema.json#", &window("something_new"))
        .is_empty());
}

#[test]
fn how_the_writer_knew_the_account_is_said_or_left_out() {
    let schemas = Schemas::load();
    let plain = json!({
        "schemaVersion": 2, "producerVersion": "0", "vendor": "anthropic", "product": "claude",
        "seatKey": "anthropic/s-9de432187002a1d3", "windows": [], "credits": [], "checks": [],
    });
    let saying = |word: Value| {
        let mut v = plain.clone();
        v["verifiedIdentity"] = word;
        v
    };
    for (word, meant) in [
        ("bracketed", VerifiedIdentity::Bracketed),
        ("claimed", VerifiedIdentity::Claimed),
    ] {
        let said = saying(json!(word));
        let r = RecordV2::from_value_strict(&said).unwrap();
        assert_eq!(r.verified_identity, Some(meant));
        assert_eq!(r.to_value(), said);
        assert_eq!(schemas.problems("record.schema.json#", &said), [""; 0]);
        assert_eq!(schemas.unlisted("record.schema.json#", &said), [""; 0]);
    }
    // a record from before it reads and is written as it was, without the member
    let r = RecordV2::from_value_strict(&plain).unwrap();
    assert_eq!((r.verified_identity, r.to_value()), (None, plain.clone()));
    let r = RecordV2::from_value_strict(&saying(Value::Null)).unwrap();
    assert_eq!(r.to_value(), plain);
    // a word from a newer writer is not said, and costs a reader nothing else; no host may write it
    for other in [json!("notarised"), json!(true)] {
        let r = RecordV2::from_value(&saying(other.clone())).unwrap();
        assert_eq!(r.to_value(), plain);
        assert_eq!(
            RecordV2::from_value_strict(&saying(other.clone())),
            Err(RecordError::Bad("verifiedIdentity"))
        );
        assert!(!schemas
            .problems("record.schema.json#", &saying(other))
            .is_empty());
    }
    // the order a merge relies on
    assert!(None < Some(VerifiedIdentity::Claimed));
    assert!(VerifiedIdentity::Claimed < VerifiedIdentity::Bracketed);
}

#[test]
fn a_result_says_the_weakest_word_of_the_records_it_is_from() {
    use VerifiedIdentity::{Bracketed, Claimed};
    let schemas = Schemas::load();
    let seat = SeatKey::parse("anthropic/s-9de432187002a1d3").unwrap();
    let then = 1_798_016_400.0;
    // one meter each, so that both records are in the result
    let record = |at: f64, weekly: bool, word| {
        let mut u = Usage::empty(at, Source::Endpoint);
        if weekly {
            u.weekly = Some(40.0);
            u.weekly_resets = Some(then + 86_400.0);
        } else {
            u.five_hour = Some(20.0);
            u.five_hour_resets = Some(then + 3_600.0);
        }
        let mut r = RecordV2::new(seat.clone(), "claude");
        r.windows = windows_v2(&u, &[], "claude_code", TimeBasis::Capture);
        r.windows.retain(|w| (w.id == "weekly") == weekly);
        assert_eq!(r.windows.len(), 1);
        r.verified_identity = word;
        r
    };
    let as_of = Timestamp::from_epoch(then + 60.0).unwrap();
    let word_of = |records: &[RecordV2]| {
        let mut words: Vec<_> = orders(records)
            .iter()
            .map(|order| {
                let got = select_peek(order, &seat, "claude", as_of, 300);
                let v = got.to_value();
                assert_eq!(schemas.problems("result.schema.json#", &v), [""; 0]);
                assert_eq!(schemas.unlisted("result.schema.json#", &v), [""; 0]);
                let word = got.verified_identity.map(VerifiedIdentity::as_str);
                assert_eq!(v.get("verifiedIdentity").and_then(Value::as_str), word);
                got.verified_identity
            })
            .collect();
        words.dedup();
        assert_eq!(words.len(), 1, "the order of the records changed it");
        words[0]
    };
    let five = |word| record(then, false, word);
    let week = |word| record(then, true, word);
    assert_eq!(word_of(&[five(Some(Bracketed))]), Some(Bracketed));
    assert_eq!(word_of(&[five(None)]), None);
    for (a, b, weakest) in [
        (Some(Bracketed), Some(Bracketed), Some(Bracketed)),
        (Some(Bracketed), Some(Claimed), Some(Claimed)),
        (Some(Bracketed), None, None),
    ] {
        assert_eq!(word_of(&[five(a), week(b)]), weakest);
    }
    // a record that nothing was taken from has no say, whichever way it would go
    let older = |word| record(then - 60.0, false, word);
    assert_eq!(
        word_of(&[five(Some(Bracketed)), older(None)]),
        Some(Bracketed)
    );
    assert_eq!(word_of(&[five(None), older(Some(Bracketed))]), None);
    // and with nothing to show there is nothing to say it of
    let mut empty = RecordV2::new(seat.clone(), "claude");
    empty.verified_identity = Some(Bracketed);
    assert_eq!(word_of(&[empty]), None);
}

struct Case {
    seat: SeatKey,
    product: String,
    as_of: Timestamp,
    max_age: u64,
    /// The records a reader could use at all.
    inputs: Vec<(Origin, RecordV2)>,
}

impl Case {
    fn read(c: &Value) -> Case {
        Case {
            seat: SeatKey::parse(text(c, "seatKey")).unwrap(),
            product: text(c, "product").to_string(),
            as_of: Timestamp::parse(text(c, "asOf")).unwrap(),
            max_age: c["maxAgeSeconds"].as_u64().unwrap(),
            inputs: list(c, "inputs")
                .iter()
                .filter_map(|i| {
                    let origin = match text(i, "origin") {
                        "own" => Origin::Own,
                        "peer" => Origin::Peer,
                        o => panic!("origin {o}"),
                    };
                    Some((origin, RecordV2::from_value(&i["record"]).ok()?))
                })
                .collect(),
        }
    }

    fn select(&self, inputs: &[(Origin, RecordV2)]) -> PeekResultV1 {
        let inputs: Vec<PeekInput> = inputs
            .iter()
            .map(|(origin, record)| PeekInput {
                origin: *origin,
                record,
            })
            .collect();
        select_peek_from(&inputs, &self.seat, &self.product, self.as_of, self.max_age)
    }
}

#[test]
fn every_case_gives_its_result_in_every_order() {
    let f = fixture("selection.json");
    let schemas = Schemas::load();
    let mut failed = Vec::new();
    for c in list(&f, "cases") {
        let case = Case::read(c);
        for (n, order) in orders(&case.inputs).into_iter().enumerate() {
            let whole = case.select(&order).to_value();
            let got = without_verdicts(whole.clone());
            if got != c["expected"] {
                failed.push(format!(
                    "{} (order {n})\n  expected {}\n  got      {got}",
                    c["name"], c["expected"]
                ));
                break;
            }
            // the result as it is, and as an older library gives it
            for v in [&whole, &got] {
                let problems = schemas.problems("result.schema.json#", v);
                assert!(problems.is_empty(), "{}: {problems:?}", c["name"]);
            }
        }
        if case.inputs.iter().all(|(o, _)| *o == Origin::Peer) {
            let records: Vec<RecordV2> = case.inputs.iter().map(|(_, r)| r.clone()).collect();
            let plain = select_peek(
                &records,
                &case.seat,
                &case.product,
                case.as_of,
                case.max_age,
            );
            assert_eq!(plain, case.select(&case.inputs));
        }
    }
    assert!(failed.is_empty(), "{}", failed.join("\n"));
}

#[test]
fn the_records_that_are_read_go_out_as_the_schema_has_them() {
    let f = fixture("selection.json");
    let schemas = Schemas::load();
    for c in list(&f, "cases") {
        for (_, r) in Case::read(c).inputs {
            let out = r.to_value();
            assert_eq!(schemas.problems("record.schema.json#", &out), [""; 0]);
            assert_eq!(schemas.unlisted("record.schema.json#", &out), [""; 0]);
            for (list, at) in [
                ("windows", "window"),
                ("credits", "credit"),
                ("checks", "check"),
            ] {
                for entry in out[list].as_array().unwrap() {
                    let at = format!("record.schema.json#/$defs/{at}");
                    assert_eq!(schemas.unlisted(&at, entry), [""; 0]);
                }
            }
            assert_eq!(RecordV2::from_value_strict(&out).as_ref(), Ok(&r));
        }
    }
}

#[test]
fn a_shared_allowance_is_counted_once() {
    let f = fixture("selection.json");
    for c in list(&f, "pools") {
        let results: Vec<PeekResultV1> = list(c, "results").iter().map(result).collect();
        for order in orders(&results) {
            assert_eq!(
                without_verdicts(combine_pools(&order).to_value()),
                c["expected"],
                "{}",
                c["name"]
            );
        }
    }
}

/// A result from its JSON: the selection over a record with the same entries.
fn result(v: &Value) -> PeekResultV1 {
    let part = |key: &str| v["snapshot"].get(key).cloned().unwrap_or(json!([]));
    let mut record = json!({
        "schemaVersion": 2, "producerVersion": "0",
        "vendor": text(v, "seatKey").split('/').next(),
        "product": v["product"], "seatKey": v["seatKey"],
        "windows": part("windows"), "credits": part("credits"), "checks": v["checks"],
    });
    if let Some(p) = v.get("pool") {
        record["pool"] = p.clone();
    }
    let r = RecordV2::from_value(&record).unwrap();
    let as_of = Timestamp::parse(text(v, "asOf")).unwrap();
    let out = select_peek(
        &[r],
        &SeatKey::parse(text(v, "seatKey")).unwrap(),
        text(v, "product"),
        as_of,
        300,
    );
    let same = without_verdicts(out.to_value());
    assert_eq!(same, *v, "the fixture's own result");
    out
}

#[test]
fn a_deadline_stops_its_source_or_the_whole_domain() {
    let f = fixture("selection.json");
    let until = |name: &str, source: &str| {
        let c = list(&f, "cases")
            .iter()
            .find(|c| c["name"] == name)
            .unwrap_or_else(|| panic!("no case {name}"));
        let case = Case::read(c);
        let inputs: Vec<PeekInput> = case
            .inputs
            .iter()
            .map(|(origin, record)| PeekInput {
                origin: *origin,
                record,
            })
            .collect();
        throttle_until(&inputs, &case.seat, &case.product, source, case.as_of)
            .map(|t| t.to_string())
    };
    let peer = "A peer's deadline counts for ten minutes from its check";
    let ten = Some("2026-12-23T09:10:00Z".to_string());
    assert_eq!(until(peer, "subscription_api"), ten);
    assert_eq!(until(peer, "claude_code"), None);
    let domain = "A deadline of the whole quota domain says so";
    assert!(until(domain, "claude_code").is_some());
    assert_eq!(until("A later success ends it", "subscription_api"), None);
}
