//! `contract/v2/fixtures/selection.json`: every case in every order of its records, against the
//! expected result and the schema.

mod v2_common;

use agent_usage_model::v2::{
    combine_pools, select_peek, select_peek_from, throttle_until, Origin, PeekInput, PeekResultV1,
    RecordV2, SeatKey, Timestamp,
};
use serde_json::{json, Value};
use v2_common::{fixture, list, orders, text, Schemas};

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
            let got = case.select(&order).to_value();
            if got != c["expected"] {
                failed.push(format!(
                    "{} (order {n})\n  expected {}\n  got      {got}",
                    c["name"], c["expected"]
                ));
                break;
            }
            let problems = schemas.problems("result.schema.json#", &got);
            assert!(problems.is_empty(), "{}: {problems:?}", c["name"]);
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
                combine_pools(&order).to_value(),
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
    assert_eq!(out.to_value(), *v, "the fixture's own result");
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
