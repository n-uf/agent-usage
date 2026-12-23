//! What must hold of the selection for any records, not only the fixtures': made up at random,
//! the same on every run.

mod v2_common;

use agent_usage_model::v2::{
    select_peek_from, CheckOutcome, CreditV2, Origin, PeekInput, PeekResultV1, RecordError,
    RecordV2, SeatKey, Timestamp, WindowV2,
};
use serde_json::{json, Value};
use v2_common::{orders, Random, Schemas};

const SEAT: &str = "anthropic/s-9de432187002a1d3";
const NOW: i64 = 1_800_000_000;

fn at(secs: i64) -> String {
    Timestamp::from_secs(secs).unwrap().to_string()
}

/// What a source may say of an amount: all of it, any part of it, that there is no cap, nothing.
/// Few values, some of them equal in another spelling, so that ties are common.
fn put_quantities(entry: &mut Value, r: &mut Random) {
    let entry = entry.as_object_mut().unwrap();
    for key in ["used", "limit", "remaining", "unlimited"] {
        entry.remove(key);
    }
    let used = *r.pick(&["0", "10", "10.0", "20", "90"]);
    let limit = *r.pick(&["100", "100.0", "50"]);
    let remaining = *r.pick(&["-5", "0", "10", "80", "90", "90.0"]);
    let members: &[(&str, Value)] = &match r.below(9) {
        0 => vec![],
        1 => vec![("unlimited", json!(true))],
        2 => vec![("unlimited", json!(true)), ("used", json!(used))],
        3 => vec![("used", json!(used))],
        4 => vec![("remaining", json!(remaining))],
        5 => vec![("limit", json!(limit))],
        6 => vec![("used", json!(used)), ("limit", json!(limit))],
        7 => vec![("limit", json!(limit)), ("remaining", json!(remaining))],
        _ => {
            let used = r.below(4) * 10;
            let left = (100 - used).to_string();
            vec![
                ("used", json!(used.to_string())),
                ("limit", json!("100")),
                ("remaining", json!(left)),
            ]
        }
    };
    for (key, value) in members {
        entry.insert(key.to_string(), value.clone());
    }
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
        if r.below(2) == 0 {
            put_quantities(&mut w, r);
        }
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
        let records = some_records(&mut r);
        let first = select(&records, NOW, 120);
        for mut records in orders(&records) {
            assert_eq!(select(&records, NOW, 120), first);
            for (_, rec) in &mut records {
                rec.windows.reverse();
                rec.checks.reverse();
            }
            assert_eq!(select(&records, NOW, 120), first);
        }
    }
}

/// What is selected of `windows` and `credits`, each entry a record of its own in that order.
fn chosen_of(entries: &[&Entry]) -> Entry {
    let records: Vec<_> = entries
        .iter()
        .map(|e| {
            let mut rec = RecordV2::new(SeatKey::parse(SEAT).unwrap(), "claude");
            match e {
                Entry::Window(w) => rec.windows.push(w.clone()),
                Entry::Credit(c) => rec.credits.push(c.clone()),
            }
            (Origin::Peer, rec)
        })
        .collect();
    let s = select(&records, NOW, 3600).snapshot.expect("a snapshot");
    assert_eq!(s.windows.len() + s.credits.len(), 1, "one meter");
    let window = s.windows.first().map(|w| Entry::Window(w.window.clone()));
    window.unwrap_or_else(|| Entry::Credit(s.credits[0].credit.clone()))
}

#[derive(Clone, Debug, PartialEq)]
enum Entry {
    Window(WindowV2),
    Credit(CreditV2),
}

impl Entry {
    /// The text: two that say one amount in two spellings are two entries.
    fn text(&self) -> String {
        match self {
            Entry::Window(w) => w.to_value().to_string(),
            Entry::Credit(c) => c.to_value().to_string(),
        }
    }
}

fn entry(window: bool, v: Value) -> Entry {
    let mut rec = json!({
        "schemaVersion": 2, "producerVersion": "0.2.0", "vendor": "anthropic", "product": "claude",
        "seatKey": SEAT, "windows": [], "credits": [], "checks": [],
    });
    rec[if window { "windows" } else { "credits" }] = json!([v]);
    let mut rec = RecordV2::from_value_strict(&rec).unwrap();
    match rec.windows.pop() {
        Some(w) => Entry::Window(w),
        None => Entry::Credit(rec.credits.remove(0)),
    }
}

/// Observations of one meter in one period, all captured, or of one balance, at one of two
/// moments: which of two is taken is then their order alone.
fn some_entry(r: &mut Random, window: bool) -> Entry {
    let mut v = json!({
        "id": "weekly", "scope": "all", "unit": "percent",
        "observedAt": at(NOW - 10 * r.below(2) as i64), "timeBasis": "capture",
        "source": r.pick(&["claude_code", "claude_code", "status_line"]),
    });
    put_quantities(&mut v, r);
    if window {
        v["cadence"] = json!({"kind": "rolling", "seconds": 604_800});
        v["state"] = json!("active");
        v["resetsAt"] = json!(at(NOW + 1000));
        if r.below(3) == 0 {
            v["refusal"] = json!(r.pick(&["limit_reached", "other"]));
        }
    } else {
        for flag in ["enabled", "exhausted"] {
            if r.below(3) == 0 {
                v[flag] = json!(r.below(2) == 0);
            }
        }
    }
    entry(window, v)
}

/// The entries' order is total and strict, and what is selected of any of them in any order is
/// the first of it.
fn assert_ordered(entries: &[Entry]) {
    // `before[a][b]`: of the two, `a` is taken
    let before: Vec<Vec<bool>> = entries
        .iter()
        .map(|a| {
            let is_first = |b| chosen_of(&[a, b]).text() == a.text();
            entries.iter().map(is_first).collect()
        })
        .collect();
    let all = 0..entries.len();
    for a in all.clone() {
        for b in all.clone() {
            // one of the two is first, and both are only when they are the same
            assert!(before[a][b] || before[b][a]);
            let same = entries[a].text() == entries[b].text();
            assert_eq!(before[a][b] && before[b][a], same, "{entries:?}");
            for c in all.clone() {
                let circle = before[a][b] && before[b][c] && !before[a][c];
                assert!(!circle, "{a}, {b} and {c} of {entries:?}");
            }
        }
    }
    let mut first = all.clone().filter(|a| all.clone().all(|b| before[*a][b]));
    let first = entries[first.next().expect("a first one")].text();
    for order in orders(entries) {
        let order: Vec<&Entry> = order.iter().collect();
        assert_eq!(chosen_of(&order).text(), first);
    }
}

#[test]
fn any_observations_of_one_moment_have_one_order() {
    let mut r = Random(18);
    for i in 0..3_000 {
        let n = 3 + r.below(2);
        let entries: Vec<_> = (0..n).map(|_| some_entry(&mut r, i % 3 > 0)).collect();
        assert_ordered(&entries);
    }
}

#[test]
fn full_partial_and_unlimited_do_not_go_round_in_a_circle() {
    let window = |more: Value| {
        let mut v = json!({
            "id": "weekly", "scope": "all", "unit": "percent", "state": "active",
            "cadence": {"kind": "fixed", "seconds": 604_800}, "resetsAt": at(NOW + 1000),
            "observedAt": at(NOW), "timeBasis": "capture", "source": "claude_code",
        });
        let more = more.as_object().unwrap().clone();
        v.as_object_mut().unwrap().extend(more);
        entry(true, v)
    };
    let full = window(json!({"used": "10", "limit": "100", "remaining": "90"}));
    let unlimited = window(json!({"unlimited": true}));
    let partial = window(json!({"used": "20"}));
    let all = [full, unlimited, partial.clone()];
    assert_ordered(&all);
    let six = orders(&all);
    assert_eq!(six.len(), 6);
    for order in six {
        let order: Vec<&Entry> = order.iter().collect();
        assert_eq!(chosen_of(&order), partial, "more use goes first");
    }
    // known only by what is left: less of it goes first, and something before nothing
    let left = |n: &str| window(json!({"remaining": n}));
    let all = [left("80"), left("5"), window(json!({}))];
    assert_ordered(&all);
    let order: Vec<&Entry> = all.iter().collect();
    assert_eq!(chosen_of(&order), left("5"));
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
