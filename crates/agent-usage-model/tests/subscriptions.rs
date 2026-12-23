//! `contract/v2/fixtures/subscription.json` (feature `subscriptions`).
#![cfg(feature = "subscriptions")]

mod v2_common;

use agent_usage_model::subscriptions::{
    combine_coverage, legacy_facts, resolve_json, resolve_value,
};
use agent_usage_model::v2::{SeatKey, Timestamp};
use serde_json::{json, Value};
use v2_common::{fixture, list, orders, text, Schemas};

#[test]
fn every_case_resolves_as_written_in_every_order() {
    let f = fixture("subscription.json");
    let schemas = Schemas::load();
    let mut failed = Vec::new();
    for c in list(&f, "cases") {
        for grants in orders(list(&c["input"], "grants")) {
            for facts in orders(list(&c["input"], "facts")) {
                let mut input = c["input"].clone();
                input["grants"] = json!(grants);
                input["facts"] = json!(facts);
                let (got, expected) = match resolve_json(&input) {
                    Ok(v) => {
                        let at = "subscription.schema.json#/$defs/result";
                        let problems = schemas.problems(at, &v);
                        assert!(problems.is_empty(), "{}: {problems:?}", c["name"]);
                        assert_eq!(schemas.unlisted(at, &v), [""; 0]);
                        (v, &c["expected"])
                    }
                    Err(e) => (json!(e.code()), &c["error"]),
                };
                if got != *expected {
                    failed.push(format!(
                        "{}\n  expected {expected}\n  got      {got}",
                        c["name"]
                    ));
                }
            }
        }
        if c.get("expected").is_some() {
            let problems = schemas.problems("subscription.schema.json#", &c["input"]);
            assert!(problems.is_empty(), "{}: {problems:?}", c["name"]);
        }
    }
    failed.dedup();
    assert!(failed.is_empty(), "{}", failed.join("\n"));
}

#[test]
fn a_seats_coverage_over_several_purchases() {
    let f = fixture("subscription.json");
    for c in list(&f, "combined") {
        let resolved: Vec<_> = list(c, "inputs")
            .iter()
            .map(|i| resolve_value(i).unwrap())
            .collect();
        let seat = SeatKey::parse(text(c, "seatKey")).unwrap();
        for order in orders(&resolved) {
            let got = combine_coverage(&order, &seat, text(c, "product"));
            let mut v = json!({"projectedCoverage": got.coverage.as_str()});
            if let Some(t) = got.until {
                v["coveredUntilExclusive"] = json!(t.to_string());
            }
            assert_eq!(v, c["expected"], "{}", c["name"]);
        }
    }
}

#[test]
fn old_settings_say_no_more_than_they_did() {
    let f = fixture("subscription.json");
    for c in list(&f, "legacy") {
        let id = text(c, "subscriptionId");
        let at = Timestamp::parse(text(c, "recordedAt")).unwrap();
        let got = legacy_facts(id, &c["settings"], at).unwrap();
        assert_eq!(Value::Array(got.facts.clone()), c["facts"], "{}", c["name"]);
        assert_eq!(got.excluded, c["excluded"] == true, "{}", c["name"]);
        if let Some(expected) = c.get("resolved") {
            let register = json!({
                "registerVersion": 1,
                "subscription": {"id": id, "vendor": "anthropic", "product": "claude"},
                "grants": [], "facts": got.facts, "asOf": c["asOf"], "purpose": c["purpose"],
            });
            assert_eq!(resolve_json(&register).unwrap(), *expected, "{}", c["name"]);
        }
    }
    let at = Timestamp::parse("2026-12-23T09:00:00Z").unwrap();
    for bad in [
        json!([]),
        json!({"price": 20}),
        json!({"cancelled": "yes"}),
        json!({"renewal": "soon"}),
    ] {
        assert!(legacy_facts("p", &bad, at).is_err(), "{bad}");
    }
}

#[test]
fn a_meters_reset_changes_nothing_here() {
    // the example has no member a measurement could come in by: one that is added is not read
    let f = fixture("subscription.json");
    let c = &list(&f, "cases")[0];
    let mut input = c["input"].clone();
    input["windows"] = json!([{"id": "weekly", "resetsAt": "2026-12-27T00:00:00Z"}]);
    assert_eq!(resolve_json(&input).unwrap(), c["expected"]);
}
