//! What must hold of the selection for any records, not only the fixtures': made up at random,
//! the same on every run.

mod v2_common;

use agent_usage_model::v2::{
    select_peek_from, CheckOutcome, Origin, PeekInput, PeekResultV1, RecordError, RecordV2,
    SeatKey, Timestamp,
};
use serde_json::{json, Value};
use v2_common::{Random, Schemas};

const SEAT: &str = "anthropic/s-9de432187002a1d3";
const NOW: i64 = 1_800_000_000;

fn at(secs: i64) -> String {
    Timestamp::from_secs(secs).unwrap().to_string()
}

fn record(r: &mut Random) -> Value {
    let window = |r: &mut Random| {
        let used = r.below(101);
        let mut w = json!({
            "id": r.pick(&["weekly", "five_hour"]), "scope": "all",
            "cadence": {"kind": r.pick(&["rolling", "fixed"]), "seconds": 604_800},
            "state": "active", "unit": "percent",
            "used": used.to_string(), "limit": "100", "remaining": (100 - used).to_string(),
            "observedAt": at(NOW + 20 - r.below(400) as i64),
            "timeBasis": r.pick(&["source", "capture"]),
            "source": r.pick(&["subscription_api", "claude_code", "status_line"]),
        });
        if r.below(5) > 0 {
            w["resetsAt"] = json!(at(NOW - 10 + r.below(30) as i64));
        }
        if r.below(8) == 0 {
            w["refusal"] = json!("limit_reached");
        }
        w
    };
    let check = |r: &mut Random| {
        let mut c = json!({
            "source": r.pick(&["subscription_api", "claude_code"]),
            "outcome": r.pick(&["ok", "empty", "busy", "offline", "no_sign_in"]),
            "checkedAt": at(NOW + 10 - r.below(30) as i64),
        });
        if r.below(3) == 0 {
            c["nextTryAt"] = json!(at(NOW + r.below(100_000) as i64));
        }
        c
    };
    let (windows, checks) = (r.below(4), r.below(3));
    json!({
        "schemaVersion": 2, "producerVersion": "0.2.0", "vendor": "anthropic", "product": "claude",
        "seatKey": SEAT,
        "windows": (0..windows).map(|_| window(r)).collect::<Vec<_>>(),
        "credits": [],
        "checks": (0..checks).map(|_| check(r)).collect::<Vec<_>>(),
    })
}

fn select(records: &[(Origin, RecordV2)], as_of: i64, max_age: u64) -> PeekResultV1 {
    let inputs: Vec<PeekInput> = records
        .iter()
        .map(|(origin, record)| PeekInput {
            origin: *origin,
            record,
        })
        .collect();
    let seat = SeatKey::parse(SEAT).unwrap();
    select_peek_from(
        &inputs,
        &seat,
        "claude",
        Timestamp::from_secs(as_of).unwrap(),
        max_age,
    )
}

fn some_records(r: &mut Random) -> Vec<(Origin, RecordV2)> {
    (0..1 + r.below(4))
        .map(|_| {
            let origin = *r.pick(&[Origin::Own, Origin::Peer]);
            (origin, RecordV2::from_value(&record(r)).unwrap())
        })
        .collect()
}

#[test]
fn the_order_of_the_records_never_matters() {
    let mut r = Random(11);
    for _ in 0..4_000 {
        let mut records = some_records(&mut r);
        let first = select(&records, NOW, 120);
        for _ in 0..4 {
            let i = r.below(records.len() as u64) as usize;
            records.rotate_left(i);
            let j = r.below(records.len() as u64) as usize;
            records.swap(0, j);
            for (_, rec) in &mut records {
                rec.windows.reverse();
                rec.checks.reverse();
            }
            assert_eq!(select(&records, NOW, 120), first);
        }
    }
}

#[test]
fn what_is_selected_was_observed_and_can_be_current() {
    let schemas = Schemas::load();
    let mut r = Random(12);
    for _ in 0..4_000 {
        let records = some_records(&mut r);
        let got = select(&records, NOW, 120);
        let problems = schemas.problems("result.schema.json#", &got.to_value());
        assert!(problems.is_empty(), "{problems:?}");
        for v in got.snapshot.iter().flat_map(|s| &s.windows) {
            let w = &v.window;
            assert!(
                records.iter().any(|(_, rec)| rec.windows.contains(w)),
                "made up"
            );
            assert!(w.observed_at.secs() <= NOW + 5);
            assert!(w.resets_at.map_or(v.display_only, |t| t.secs() > NOW));
            assert_eq!(v.age_seconds, (NOW - w.observed_at.secs()).max(0) as u64);
            if v.display_only {
                assert!(v.age_seconds < 120 && got.withhold_automation);
            }
        }
        for c in &got.checks {
            assert!(c.checked_at.secs() <= NOW + 5);
            if let Some(t) = c.next_try_at {
                assert!(t.secs() > NOW);
            }
        }
    }
}

#[test]
fn a_writer_with_a_wrong_clock_changes_nothing() {
    let mut r = Random(13);
    for _ in 0..2_000 {
        let records = some_records(&mut r);
        let before = select(&records, NOW, 120);
        let mut wrong = RecordV2::from_value(&record(&mut r)).unwrap();
        let ahead = 6 + r.below(1_000_000) as i64;
        for w in &mut wrong.windows {
            w.observed_at = Timestamp::from_secs(NOW + ahead).unwrap();
        }
        for c in &mut wrong.checks {
            c.checked_at = Timestamp::from_secs(NOW + ahead).unwrap();
        }
        let mut with = records.clone();
        with.push((Origin::Peer, wrong));
        assert_eq!(select(&with, NOW, 120), before);
    }
}

#[test]
fn a_peer_never_stops_collection_for_more_than_ten_minutes() {
    let mut r = Random(14);
    for _ in 0..2_000 {
        let records: Vec<_> = some_records(&mut r)
            .into_iter()
            .map(|(_, rec)| (Origin::Peer, rec))
            .collect();
        for c in select(&records, NOW, 120).checks {
            assert!(c.next_try_at.map_or(true, |t| t.secs() <= NOW + 605));
        }
    }
}

/// Text that must never pass: an address, names, paths, tokens, prompts. (The token has capitals
/// as real ones do: a lower-case word is what a meter is named by, and no grammar tells the two
/// apart.)
const PRIVATE: [&str; 9] = [
    "ann@example.com",
    "Ann Example",
    "/home/ann/.claude-work",
    "~/.claude",
    "sk-Sample0Token-NotReal",
    "Bearer abc.def",
    "write me a poem",
    "C:\\Users\\ann",
    "https://example.com/?u=ann",
];

/// Replaces one text at random, or adds a member, somewhere in the record.
fn taint(v: &mut Value, r: &mut Random, private: &str) {
    match v {
        Value::Object(m) => {
            if r.below(3) == 0 {
                m.insert("detail".into(), json!(private));
                m.insert(private.into(), json!(1));
                return;
            }
            let n = r.below(m.len().max(1) as u64) as usize;
            if let Some((k, x)) = m.iter_mut().nth(n) {
                // the four that make a record what it is stay, so that it is still read
                if !["schemaVersion", "vendor", "seatKey", "product"].contains(&k.as_str()) {
                    taint(x, r, private);
                }
            }
        }
        Value::Array(a) => {
            let n = r.below(a.len().max(1) as u64) as usize;
            match a.get_mut(n) {
                Some(x) => taint(x, r, private),
                None => a.push(json!(private)),
            }
        }
        x => *x = json!(private),
    }
}

#[test]
fn no_private_text_gets_through_a_record() {
    let mut r = Random(15);
    let mut read = 0;
    for i in 0..20_000 {
        let private = PRIVATE[i % PRIVATE.len()];
        let mut v = record(&mut r);
        v["pool"] = json!({"id": "pool-example", "basis": "verified"});
        taint(&mut v, &mut r, private);
        let Ok(rec) = RecordV2::from_value(&v) else {
            continue;
        };
        read += 1;
        let result = select(&[(Origin::Own, rec.clone())], NOW, 120);
        for out in [rec.to_value().to_string(), result.to_value().to_string()] {
            assert!(!out.contains(private), "{private:?} in {out}");
        }
    }
    assert!(read > 5_000, "only {read} records were read at all");
}

#[test]
fn an_error_never_repeats_what_it_refused() {
    for private in PRIVATE {
        for key in ["producerVersion", "vendor", "product", "seatKey", "pool"] {
            let mut v = record(&mut Random(16));
            v[key] = json!(private);
            let e = RecordV2::from_value(&v).unwrap_err();
            assert!(!e.to_string().contains(private), "{e}");
        }
    }
}

#[test]
fn a_writer_is_held_to_what_a_reader_forgives() {
    let mut r = Random(17);
    let mut v = record(&mut r);
    v["windows"] = json!([{"id": "weekly"}]);
    assert!(RecordV2::from_value(&v).unwrap().windows.is_empty());
    assert_eq!(
        RecordV2::from_value_strict(&v),
        Err(RecordError::Bad("scope"))
    );
    v["schemaVersion"] = json!(3);
    assert_eq!(RecordV2::from_value(&v), Err(RecordError::NewerVersion));
    v["schemaVersion"] = json!("2");
    assert_eq!(
        RecordV2::from_value(&v),
        Err(RecordError::UnsupportedVersion)
    );
    // one source has one latest check
    let mut v = record(&mut r);
    v["windows"] = json!([]);
    let c = json!({"source": "claude_code", "outcome": "ok", "checkedAt": at(NOW)});
    v["checks"] = json!([c, c]);
    assert_eq!(
        RecordV2::from_value_strict(&v),
        Err(RecordError::Bad("checks"))
    );
}

#[test]
fn an_outcome_about_ones_own_access_is_marked_local() {
    let words = [
        "ok",
        "empty",
        "no_plan",
        "no_sign_in",
        "access_denied",
        "invalid_response",
        "offline",
        "busy",
        "unsupported",
        "unavailable",
        "in_progress",
    ];
    let local: Vec<_> = words
        .into_iter()
        .filter(|w| CheckOutcome::from_word(w).unwrap().is_local())
        .collect();
    assert_eq!(local, ["no_sign_in", "access_denied"]);
}
