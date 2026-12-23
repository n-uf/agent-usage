//! What the selected meters mean: `contract/v2/fixtures/verdicts.json`, and what must hold of
//! level, pace and blocker for any reading.

mod v2_common;

use agent_usage_model::decimal::Decimal;
use agent_usage_model::v2::{
    select_peek_from, Freshness, Level, Origin, PeekInput, PeekResultV1, RecordV2, SeatKey,
    Timestamp, Verdict,
};
use serde_json::{json, Map, Value};
use v2_common::{fixture, list, orders, text, Random, Schemas};

const SEAT: &str = "anthropic/s-9de432187002a1d3";
const NOW: i64 = 1_800_000_000;
const MAX_AGE: u64 = 300;
const HOUR: i64 = 3_600;

fn at(secs: i64) -> String {
    Timestamp::from_secs(secs).unwrap().to_string()
}

fn record(windows: &[Value]) -> RecordV2 {
    RecordV2::from_value_strict(&json!({
        "schemaVersion": 2, "producerVersion": "0", "vendor": "anthropic", "product": "claude",
        "seatKey": SEAT, "windows": windows, "credits": [], "checks": [],
    }))
    .unwrap()
}

fn select(windows: &[Value], as_of: Timestamp, max_age: u64) -> PeekResultV1 {
    let record = record(windows);
    let own = PeekInput {
        origin: Origin::Own,
        record: &record,
    };
    let seat = SeatKey::parse(SEAT).unwrap();
    select_peek_from(&[own], &seat, "claude", as_of, max_age)
}

fn select_at(windows: &[Value], now: i64) -> PeekResultV1 {
    select(windows, Timestamp::from_secs(now).unwrap(), MAX_AGE)
}

/// One of the two main limits, `used` percent, ending at `resets` and seen at `seen`.
fn limit(id: &str, used: &str, resets: i64, seen: i64) -> Value {
    let seconds = if id == "weekly" { 604_800 } else { 18_000 };
    json!({
        "id": id, "scope": "all", "cadence": {"kind": "fixed", "seconds": seconds},
        "state": "active", "unit": "percent", "used": used, "limit": "100",
        "resetsAt": at(resets), "observedAt": at(seen), "timeBasis": "source",
        "source": "subscription_api",
    })
}

fn level(r: &PeekResultV1, id: &str) -> Option<Level> {
    let windows = &r.snapshot.as_ref()?.windows;
    windows.iter().find(|w| w.window.id == id).map(|w| w.level)
}

fn verdict(r: &PeekResultV1, id: &str) -> Option<Verdict> {
    let windows = &r.snapshot.as_ref()?.windows;
    let w = windows.iter().find(|w| w.window.id == id)?;
    w.pace?.verdict()
}

#[test]
fn every_case_has_its_verdicts() {
    let f = fixture("verdicts.json");
    let schemas = Schemas::load();
    for c in list(&f, "cases") {
        let name = text(c, "name");
        let as_of = Timestamp::parse(text(c, "asOf")).unwrap();
        let max_age = c["maxAgeSeconds"].as_u64().unwrap();
        for windows in orders(list(c, "windows")) {
            let got = select(&windows, as_of, max_age).to_value();
            let problems = schemas.problems("result.schema.json#", &got);
            assert!(problems.is_empty(), "{name}: {problems:?}");
            let shown = got["snapshot"]["windows"].as_array();
            let verdicts: Vec<Value> = shown
                .into_iter()
                .flatten()
                .map(|w| {
                    let extra = schemas.unlisted("result.schema.json#/$defs/windowView", w);
                    assert_eq!(extra, [""; 0], "{name}");
                    let members = ["id", "scope", "level", "pace"];
                    let of = |k: &str| Some((k.to_string(), w.get(k)?.clone()));
                    Value::Object(members.into_iter().filter_map(of).collect::<Map<_, _>>())
                })
                .collect();
            assert_eq!(Value::Array(verdicts), c["expected"]["windows"], "{name}");
            assert_eq!(got["blocker"], c["expected"]["blocker"], "{name}");
            if got["blocker"].is_object() {
                let extra = schemas.unlisted("result.schema.json#/$defs/blocker", &got["blocker"]);
                assert_eq!(extra, [""; 0], "{name}");
            }
        }
    }
}

/// The five hours with these quantities, `gone` of them gone at `NOW`, fresh.
fn metered(quantities: &[(&str, String)], gone: i64) -> PeekResultV1 {
    let mut w = limit("five_hour", "0", NOW + 5 * HOUR - gone, NOW);
    let m = w.as_object_mut().unwrap();
    m.insert("unit".into(), json!("requests"));
    m.remove("used");
    m.remove("limit");
    for (k, v) in quantities {
        m.insert((*k).into(), json!(v));
    }
    select_at(&[w], NOW)
}

/// `mantissa / 10^scale` as the wire writes it.
fn decimal(mantissa: i128, scale: u32) -> String {
    Decimal::new(mantissa, scale).unwrap().to_string()
}

/// A share is compared as the decimals it is made of, not as the float nearest to it.
#[test]
fn a_share_at_a_threshold_is_not_rounded() {
    use Level::{Amber, Crimson, Green, Red};
    use Verdict::{Ahead, OnPace, Spare};
    // used, limit, percent of the period gone, level, and the verdict: none for a full limit
    for (used, limit, gone, level_is, pace) in [
        ("9.95", "10", 60, Crimson, None),
        ("0.199", "0.2", 60, Crimson, None),
        ("99.5", "100", 60, Crimson, None),
        ("9.45", "10", 60, Crimson, Some(Ahead)),
        ("0.16", "0.2", 60, Red, Some(Ahead)),
        ("5", "10", 60, Amber, Some(OnPace)),
        ("2.30", "10", 33, Green, Some(OnPace)),
        ("4.30", "10", 33, Green, Some(OnPace)),
        // the other side of each
        ("9.9499999999999999999", "10", 60, Crimson, Some(Ahead)),
        ("0.1989999999999999999", "0.2", 60, Crimson, Some(Ahead)),
        ("99.4999999999999999", "100", 60, Crimson, Some(Ahead)),
        ("9.4499999999999999999", "10", 60, Red, Some(Ahead)),
        ("0.1599999999999999999", "0.2", 60, Amber, Some(Ahead)),
        ("49.9999999999999999", "100", 60, Green, Some(Spare)),
        ("49.9999999999999999", "100", 50, Green, Some(OnPace)),
        ("2.2999999999999999999", "10", 33, Green, Some(Spare)),
        ("4.3000000000000000001", "10", 33, Green, Some(Ahead)),
    ] {
        let quantities = [("used", used.to_string()), ("limit", limit.to_string())];
        let got = metered(&quantities, gone * 180);
        let name = format!("{used} of {limit}, {gone} percent gone");
        assert_eq!(level(&got, "five_hour"), Some(level_is), "{name}");
        assert_eq!(verdict(&got, "five_hour"), pace, "{name}");
        assert_eq!(got.blocker.is_some(), pace.is_none(), "{name}");
    }
}

/// Any limit at any scale, at a threshold and beside it by one in the last place that fits: level,
/// blocker and pace follow whole-number arithmetic, whether the use or the remainder is given.
#[test]
fn any_limit_has_the_same_thresholds() {
    let mut r = Random(27);
    let (mut full, mut on_edge) = (0, 0);
    for _ in 0..20_000 {
        // the limit is `whole` / 10^`scale`
        let digits = r.below(12) as u32;
        let whole = 1 + i128::from(r.below(10u64.pow(1 + digits)));
        let scale = r.below(16) as u32;
        // of the period (18000 s) so many tenths of a percent have gone, 18 s each; not all of it,
        // or it would be over
        let gone = r.below(1_000) as i128;
        // used: so many tenths of a percent, at a threshold more often than not
        let tenths = match r.below(8) {
            0 => 995,
            1 => 945,
            2 => 800,
            3 => 500,
            4 => gone + 100,
            5 => (gone - 100).max(0),
            _ => i128::from(r.below(1_300)),
        };
        // `whole` * `tenths` at 3 places more, then finer still, and there one more or less
        let finer = r.below(11) as u32;
        let off = i128::from(r.below(3)) - 1;
        let unit = 10i128.pow(finer);
        let used = (whole * tenths * unit + off).max(0);
        let all = whole * 1_000 * unit;
        let places = scale + 3 + finer;

        let name = format!("{used} of {all}, {gone} gone");
        let given = if r.below(2) == 0 {
            ("used", decimal(used, places))
        } else {
            ("remaining", decimal(all - used, places))
        };
        let got = metered(&[("limit", decimal(whole, scale)), given], gone as i64 * 18);

        let at_least = |tenths: i128| used * 1_000 >= all * tenths;
        let level_is = match () {
            () if at_least(945) => Level::Crimson,
            () if at_least(800) => Level::Red,
            () if at_least(500) => Level::Amber,
            () => Level::Green,
        };
        assert_eq!(level(&got, "five_hour"), Some(level_is), "{name}");
        assert_eq!(got.blocker.is_some(), at_least(995), "{name}");
        // (used / all - gone / 1000) against a tenth
        let ahead_by = used * 1_000 - all * gone;
        let pace = match () {
            () if gone < 10 || at_least(995) => None,
            () if ahead_by > all * 100 => Some(Verdict::Ahead),
            () if ahead_by < -all * 100 => Some(Verdict::Spare),
            () => Some(Verdict::OnPace),
        };
        assert_eq!(verdict(&got, "five_hour"), pace, "{name}");
        full += i32::from(at_least(995));
        on_edge += i32::from(pace.is_some() && ahead_by.abs() == all * 100);
    }
    assert!(
        full > 1_000 && on_edge > 1_000,
        "{full} full, {on_edge} on the edge"
    );
}

/// The numbers a record can hold at their largest and finest: nothing overflows.
#[test]
fn the_largest_and_the_finest_numbers_are_compared() {
    // 38 digits, thirty of them after the point
    let half = "50000000.000000000000000000000000000000";
    let more = "50000000.000000000000000000000000000001";
    let tiny = "0.000000000000000000000000000001";
    let huge = "99999999999999999999999999999999999999";
    for (quantities, level_is, full) in [
        (
            [("limit", "10000000000"), ("remaining", half)],
            Level::Crimson,
            true,
        ),
        (
            [("limit", "10000000000"), ("remaining", more)],
            Level::Crimson,
            false,
        ),
        (
            [("limit", "100000000"), ("remaining", half)],
            Level::Amber,
            false,
        ),
        (
            [("limit", "100000000"), ("remaining", more)],
            Level::Green,
            false,
        ),
        (
            [("limit", "100000000"), ("used", more)],
            Level::Amber,
            false,
        ),
        ([("limit", huge), ("used", tiny)], Level::Green, false),
        ([("limit", tiny), ("used", huge)], Level::Crimson, true),
        ([("limit", huge), ("remaining", tiny)], Level::Crimson, true),
        ([("limit", tiny), ("remaining", huge)], Level::Green, false),
        ([("limit", huge), ("used", huge)], Level::Crimson, true),
        ([("limit", tiny), ("used", tiny)], Level::Crimson, true),
    ] {
        let given = quantities.map(|(k, v)| (k, v.to_string()));
        let got = metered(&given, 2 * HOUR);
        assert_eq!(level(&got, "five_hour"), Some(level_is), "{quantities:?}");
        assert_eq!(got.blocker.is_some(), full, "{quantities:?}");
        let w = &got.snapshot.unwrap().windows[0].window;
        assert!(w.percent_used().is_some_and(|p| p.is_finite() && p >= 0.0));
    }
}

/// A reset counts to the nanosecond: a moment too short for a float in seconds is still before it,
/// and of two resets that far apart one is the later.
#[test]
fn a_reset_is_compared_to_the_nanosecond() {
    let now = Timestamp::from_secs(NOW).unwrap();
    // `nanos` after NOW
    let after = |nanos: u32| {
        let secs = at(NOW);
        Timestamp::parse(&format!("{}.{nanos:09}Z", secs.trim_end_matches('Z'))).unwrap()
    };
    let full = |id: &str, resets: Timestamp| {
        let mut w = limit(id, "100", NOW + 1, NOW - 1);
        w["resetsAt"] = json!(resets.to_string());
        w
    };
    assert_eq!(
        after(50).epoch(),
        now.epoch(),
        "a float cannot tell them apart"
    );

    let five = [full("five_hour", after(50))];
    let before = select(&five, now, MAX_AGE);
    let b = before.blocker.as_ref().expect("fifty nanoseconds to go");
    assert_eq!((b.resets_at, b.also), (Some(after(50)), None));
    let gone = before.snapshot.unwrap().windows[0].pace.unwrap().elapsed();
    assert!(gone < 100.0, "{gone}");
    assert!(select(&five, after(49), MAX_AGE).blocker.is_some());
    for over in [50, 51] {
        let got = select(&five, after(over), MAX_AGE);
        assert_eq!((got.snapshot, got.blocker), (None, None), "{over}");
    }

    for (five, week, first) in [
        (51, 50, "five_hour"),
        (50, 51, "weekly"),
        (50, 50, "weekly"),
    ] {
        let both = [full("five_hour", after(five)), full("weekly", after(week))];
        let b = select(&both, now, MAX_AGE).blocker.unwrap();
        assert_eq!(b.resets_at, Some(after(five.max(week))));
        assert_eq!(b.to_value()["window"], first, "{five} and {week}");
        assert!(b.also.is_some());
    }
}

/// At its reset, and ever after, a limit has no number, no verdict and stops nobody, whatever it
/// said and however fresh the reading is.
#[test]
fn a_limit_that_has_reset_says_nothing() {
    let mut r = Random(21);
    for _ in 0..3_000 {
        let resets = NOW + r.below(5 * HOUR as u64) as i64;
        let used = (r.below(1_300) as f64 / 10.0).to_string();
        let mut w = limit("five_hour", &used, resets, resets - 1 - r.below(200) as i64);
        if r.below(3) == 0 {
            w["refusal"] = json!("five_hour_limit");
        }
        let before = select_at(&[w.clone()], resets - 1);
        assert!(level(&before, "five_hour").is_some());
        for later in [0, 1, r.below(1_000_000) as i64] {
            let after = select_at(&[w.clone()], resets + later);
            assert_eq!((after.snapshot, after.blocker), (None, None));
        }
    }
}

/// From the caller's maximum age on a value has no level and no pace. What stops the seat may
/// still be told from it, and says that it is old.
#[test]
fn a_stale_value_loses_its_verdicts() {
    let mut r = Random(22);
    for _ in 0..3_000 {
        let resets = NOW + HOUR + r.below(3 * HOUR as u64) as i64;
        let used = r.below(131);
        let w = [limit("five_hour", &used.to_string(), resets, NOW)];
        let fresh = select_at(&w, NOW + MAX_AGE as i64 - 1);
        assert_ne!(level(&fresh, "five_hour"), Some(Level::None));
        let stale = select_at(&w, NOW + MAX_AGE as i64 + r.below(HOUR as u64 / 2) as i64);
        let view = &stale.snapshot.as_ref().unwrap().windows[0];
        assert_eq!((view.level, view.pace), (Level::None, None));
        assert_eq!(view.window.quantities.used.unwrap().to_f64(), used as f64);
        let (then, now) = (fresh.blocker, stale.blocker);
        assert_eq!(then.is_some(), used >= 100);
        assert_eq!(
            now.as_ref().map(|b| b.freshness),
            then.as_ref().map(|_| Freshness::Stale)
        );
        assert_eq!(now.map(|b| b.resets_at), then.map(|b| b.resets_at));
    }
}

/// Another writer's clock may be up to five seconds ahead: its reading then counts as made now.
/// Further ahead it does not count at all.
#[test]
fn a_reading_from_up_to_five_seconds_ahead_is_of_now() {
    let mut r = Random(23);
    for _ in 0..2_000 {
        let used = r.below(131).to_string();
        let resets = NOW + 10 + r.below(100 * HOUR as u64) as i64;
        let of = |seen: &str| {
            let mut w = limit("weekly", &used, resets, NOW);
            w["observedAt"] = json!(seen);
            select_at(&[w], NOW)
        };
        let now = of(&at(NOW));
        let millis = r.below(5_001);
        let ahead = Timestamp::from_epoch(NOW as f64 + millis as f64 / 1e3).unwrap();
        let got = of(&ahead.to_string());
        let views = |r: &PeekResultV1| {
            let w = &r.snapshot.as_ref().unwrap().windows[0];
            (w.age_seconds, w.freshness, w.level, w.pace)
        };
        assert_eq!(views(&got), views(&now), "{millis} ms ahead");
        assert_eq!(views(&got).0, 0);
        assert_eq!(got.blocker, now.blocker);
        let beyond = Timestamp::from_epoch(NOW as f64 + (5_001 + r.below(1_000_000)) as f64 / 1e3);
        let got = of(&beyond.unwrap().to_string());
        assert_eq!((got.snapshot, got.blocker), (None, None));
    }
}

/// More use is never a lower level, never a slower pace, and never frees the seat.
#[test]
fn more_use_never_looks_better() {
    let mut r = Random(24);
    for _ in 0..3_000 {
        let (five, week) = (
            NOW + 1 + r.below(5 * HOUR as u64) as i64,
            NOW + 1 + r.below(168 * HOUR as u64) as i64,
        );
        let seen = NOW - r.below(400) as i64;
        let other = r.below(1_100) as f64 / 10.0;
        let (a, b) = (r.below(1_300), r.below(1_300));
        let (less, more) = (a.min(b) as f64 / 10.0, a.max(b) as f64 / 10.0);
        let of = |used: f64| {
            let week = limit("weekly", &other.to_string(), week, seen);
            select_at(
                &[limit("five_hour", &used.to_string(), five, seen), week],
                NOW,
            )
        };
        let (less, more) = (of(less), of(more));
        assert!(level(&less, "five_hour") <= level(&more, "five_hour"));
        let (slow, fast) = (verdict(&less, "five_hour"), verdict(&more, "five_hour"));
        if let (Some(slow), Some(fast)) = (slow, fast) {
            assert!(slow <= fast);
        }
        // a full limit alone has no verdict where less use had one
        let full = level(&more, "five_hour") == Some(Level::Crimson);
        assert!(slow.is_none() || fast.is_some() || full);
        assert_eq!(level(&less, "weekly"), level(&more, "weekly"), "apart");
        assert!(less.blocker.is_none() || more.blocker.is_some());
        // and the seat is stopped for no shorter a time
        if let (Some(l), Some(m)) = (&less.blocker, &more.blocker) {
            assert!(l.resets_at <= m.resets_at);
        }
    }
}

/// With no new reading, time only carries the period on: more of it is gone, the same use looks
/// slower, and what does not stop the seat now does not later.
#[test]
fn time_alone_never_makes_it_worse() {
    let mut r = Random(25);
    for _ in 0..3_000 {
        let used = |r: &mut Random| (r.below(1_300) as f64 / 10.0).to_string();
        let mut windows = [
            limit(
                "five_hour",
                &used(&mut r),
                NOW + 1 + r.below(900) as i64,
                NOW,
            ),
            limit("weekly", &used(&mut r), NOW + 1 + r.below(900) as i64, NOW),
        ];
        if r.below(4) == 0 {
            windows[1]["refusal"] = json!("weekly_limit");
        }
        let (a, b) = (r.below(1_000) as i64, r.below(1_000) as i64);
        let sooner = select_at(&windows, NOW + a.min(b));
        let later = select_at(&windows, NOW + a.max(b));
        for id in ["five_hour", "weekly"] {
            let gone = |r: &PeekResultV1| {
                let windows = &r.snapshot.as_ref()?.windows;
                let w = windows.iter().find(|w| w.window.id == id)?;
                Some(w.pace?.elapsed())
            };
            if let (Some(s), Some(l)) = (gone(&sooner), gone(&later)) {
                assert!(s <= l && (0.0..=100.0).contains(&s) && l <= 100.0);
            }
            if let (Some(s), Some(l)) = (verdict(&sooner, id), verdict(&later, id)) {
                assert!(s >= l);
            }
        }
        if let Some(l) = &later.blocker {
            let s = sooner.blocker.as_ref().expect("it stopped the seat before");
            assert!(s.resets_at >= l.resets_at);
        }
    }
}

/// The blocker is one of the limits the result shows, and one that the result shows as full or
/// refused.
#[test]
fn a_blocker_is_a_limit_that_is_shown() {
    let mut r = Random(26);
    let mut blocked = 0;
    for _ in 0..4_000 {
        let windows: Vec<Value> = (0..r.below(4))
            .map(|_| {
                let used = r.pick(&["12", "94", "99.4", "99.5", "100", "120"]);
                let (id, seen) = (*r.pick(&["five_hour", "weekly"]), r.below(700) as i64);
                let mut w = limit(id, used, NOW - 5 + r.below(100) as i64, NOW - seen);
                w["scope"] = json!(r.pick(&["all", "all", "all", "model:sonnet"]));
                w["cadence"]["kind"] = json!(r.pick(&["fixed", "fixed", "rolling"]));
                w["source"] = json!(r.pick(&["subscription_api", "claude_code", "status_line"]));
                if r.below(4) == 0 {
                    w["refusal"] = json!("limit_reached");
                }
                w
            })
            .collect();
        // (two of one source and period are no record)
        let v = json!({
            "schemaVersion": 2, "producerVersion": "0", "vendor": "anthropic", "product": "claude",
            "seatKey": SEAT, "windows": windows, "credits": [], "checks": [],
        });
        if RecordV2::from_value_strict(&v).is_err() {
            continue;
        }
        let got = select_at(&windows, NOW);
        let Some(b) = &got.blocker else { continue };
        blocked += 1;
        let id = b.to_value()["window"].as_str().unwrap().to_string();
        let shown = &got.snapshot.as_ref().unwrap().windows;
        assert!(shown.iter().any(|v| {
            let w = &v.window;
            let full = w.percent_used().is_some_and(|p| p.round() >= 100.0);
            (w.id == id && w.scope == "all" && w.resets_at == b.resets_at)
                && (v.freshness == b.freshness && (full || w.refusal.is_some()))
        }));
        assert!(b.resets_at.unwrap().secs() > NOW);
    }
    assert!(blocked > 500, "only {blocked}");
}
