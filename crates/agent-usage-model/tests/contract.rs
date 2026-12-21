//! The contract cases (`contract/cases/*.json`, copied from cl_audit) run through `eval`.
//!
//! Same rules as cl_audit's reference harness (`Checks/contract/main.swift`):
//! every file is `{format: 1, describes, cases: [...]}`; each case is `{id, rule, source, op,
//! input, expected}`. `expected` names only the keys that are asserted (a key the answer has
//! and `expected` does not name is not looked at); an absent key and `null` are the same;
//! arrays match in length and per element; numbers match within 1e-6 (relative above 1);
//! booleans and strings exactly. Fails on any mismatch, and on the structural checks: ids
//! unique, all required keys there, every operation of `OPS` used by at least one case, every
//! case's operation implemented.

use agent_usage_model::contract::{eval, OPS};
use serde_json::Value;
use std::collections::BTreeSet;
use std::fs;
use std::path::PathBuf;

fn contract_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../contract")
}

fn cases_dir() -> PathBuf {
    contract_dir().join("cases")
}

/// The number of cases the contract holds, from the `cases:` line of `contract/SOURCE` (taking
/// a newer contract means updating that file, and nothing here).
fn expected_cases() -> usize {
    let source = fs::read_to_string(contract_dir().join("SOURCE"))
        .unwrap_or_else(|e| panic!("cannot read contract/SOURCE: {e}"));
    source
        .lines()
        .find_map(|l| l.strip_prefix("cases:"))
        .and_then(|n| n.trim().parse().ok())
        .unwrap_or_else(|| panic!("contract/SOURCE has no \"cases: <number>\" line"))
}

fn describe(v: &Value) -> String {
    serde_json::to_string(v).unwrap_or_else(|_| "<unprintable>".into())
}

/// What `expected` says must hold of `actual`; every mismatch is added to `out`.
fn diff(expected: &Value, actual: &Value, path: &str, out: &mut Vec<String>) {
    match expected {
        Value::Null => {
            if !actual.is_null() {
                out.push(format!("{path}: expected null, got {}", describe(actual)));
            }
        }
        Value::Object(e) => {
            let Value::Object(a) = actual else {
                out.push(format!(
                    "{path}: expected an object, got {}",
                    describe(actual)
                ));
                return;
            };
            for (k, v) in e {
                diff(
                    v,
                    a.get(k).unwrap_or(&Value::Null),
                    &format!("{path}.{k}"),
                    out,
                );
            }
        }
        Value::Array(e) => {
            let Value::Array(a) = actual else {
                out.push(format!(
                    "{path}: expected an array, got {}",
                    describe(actual)
                ));
                return;
            };
            if e.len() != a.len() {
                out.push(format!(
                    "{path}: expected {} items, got {}: {}",
                    e.len(),
                    a.len(),
                    describe(actual)
                ));
                return;
            }
            for (n, (x, y)) in e.iter().zip(a).enumerate() {
                diff(x, y, &format!("{path}[{n}]"), out);
            }
        }
        Value::Bool(b) => {
            if actual != &Value::Bool(*b) {
                out.push(format!("{path}: expected {b}, got {}", describe(actual)));
            }
        }
        Value::Number(n) => {
            let e = n.as_f64().unwrap_or(f64::NAN);
            let ok = matches!(actual, Value::Number(a) if a.as_f64().is_some_and(|a| (e - a).abs() <= 1e-6 * e.abs().max(1.0)));
            if !ok {
                out.push(format!("{path}: expected {e}, got {}", describe(actual)));
            }
        }
        Value::String(s) => {
            if actual.as_str() != Some(s.as_str()) {
                out.push(format!(
                    "{path}: expected {}, got {}",
                    describe(expected),
                    describe(actual)
                ));
            }
        }
    }
}

#[test]
fn every_contract_case_passes() {
    let dir = cases_dir();
    let mut files: Vec<_> = fs::read_dir(&dir)
        .unwrap_or_else(|e| panic!("cannot read {}: {e}", dir.display()))
        .filter_map(Result::ok)
        .map(|e| e.path())
        .filter(|p| p.extension().is_some_and(|x| x == "json"))
        .collect();
    files.sort();
    assert!(!files.is_empty(), "no case files in {}", dir.display());

    let mut structural: Vec<String> = Vec::new();
    let mut ids = BTreeSet::new();
    let mut used_ops = BTreeSet::new();
    let (mut passed, mut failed, mut total) = (0usize, 0usize, 0usize);
    let mut report: Vec<String> = Vec::new();
    let mut per_file: Vec<(String, usize, usize)> = Vec::new();

    for path in &files {
        let name = path
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default();
        let text = fs::read_to_string(path).unwrap_or_else(|e| panic!("cannot read {name}: {e}"));
        let root: Value =
            serde_json::from_str(&text).unwrap_or_else(|e| panic!("{name}: not JSON: {e}"));
        let Some(cases) = root.get("cases").and_then(Value::as_array) else {
            structural.push(format!(
                "{name}: not a case file (an object with a \"cases\" array)"
            ));
            continue;
        };
        if root.get("format").and_then(Value::as_f64) != Some(1.0) {
            structural.push(format!("{name}: \"format\" must be 1"));
        }
        if root
            .get("describes")
            .and_then(Value::as_str)
            .unwrap_or("")
            .is_empty()
        {
            structural.push(format!("{name}: \"describes\" is missing"));
        }
        let (mut file_passed, mut file_failed) = (0usize, 0usize);
        for c in cases {
            let id = c
                .get("id")
                .and_then(Value::as_str)
                .unwrap_or("?")
                .to_string();
            let tag = format!("{name} {id}");
            for k in ["id", "rule", "source", "op", "input", "expected"] {
                if c.get(k).is_none() {
                    structural.push(format!("{tag}: \"{k}\" is missing"));
                }
            }
            if !ids.insert(id.clone()) {
                structural.push(format!("{tag}: the id is used twice"));
            }
            // the source is `<file>:<line>` into cl_audit's own checks (not in this repository)
            let source_ok = c
                .get("source")
                .and_then(Value::as_str)
                .and_then(|s| s.rsplit_once(':'))
                .is_some_and(|(file, line)| {
                    !file.is_empty() && line.parse::<u32>().is_ok_and(|n| n > 0)
                });
            if !source_ok {
                structural.push(format!("{tag}: source must be <file>:<line>"));
            }
            total += 1;
            let Some(op) = c.get("op").and_then(Value::as_str) else {
                structural.push(format!("{tag}: no op"));
                failed += 1;
                file_failed += 1;
                continue;
            };
            used_ops.insert(op.to_string());
            let input = c.get("input").cloned().unwrap_or(Value::Null);
            let expected = c.get("expected").cloned().unwrap_or(Value::Null);
            let mut problems = Vec::new();
            match eval(op, &input) {
                Ok(actual) => diff(&expected, &actual, "expected", &mut problems),
                Err(e) => problems.push(format!("eval failed: {e}")),
            }
            if problems.is_empty() {
                passed += 1;
                file_passed += 1;
            } else {
                failed += 1;
                file_failed += 1;
                let rule = c.get("rule").and_then(Value::as_str).unwrap_or("");
                report.push(format!("FAIL {tag} ({rule}):"));
                report.extend(problems.into_iter().map(|p| format!("    {p}")));
            }
        }
        per_file.push((name, file_passed, file_passed + file_failed));
    }

    // every operation of the contract is implemented and used by some case
    let implemented: BTreeSet<String> = OPS.iter().map(|s| s.to_string()).collect();
    let unused: Vec<_> = implemented.difference(&used_ops).collect();
    if !unused.is_empty() {
        structural.push(format!("operations no case uses: {unused:?}"));
    }
    let unknown: Vec<_> = used_ops.difference(&implemented).collect();
    if !unknown.is_empty() {
        structural.push(format!(
            "operations a case uses that eval does not implement: {unknown:?}"
        ));
    }
    let expected = expected_cases();
    if total != expected {
        structural.push(format!(
            "expected {expected} cases (contract/SOURCE), found {total}"
        ));
    }

    for (name, ok, n) in &per_file {
        println!("  {name}: {ok} of {n} cases passed");
    }
    println!(
        "contract: {passed} of {total} cases passed, {failed} failed, in {} files; structural problems: {}",
        per_file.len(),
        structural.len()
    );
    for line in report.iter().chain(structural.iter()) {
        println!("{line}");
    }
    assert!(
        failed == 0 && structural.is_empty(),
        "contract: {failed} case(s) failed, {} structural problem(s)",
        structural.len()
    );
    assert_eq!(passed, expected);
}

#[test]
fn unknown_operation_is_an_error_not_a_default() {
    assert!(eval("nope.nothing", &Value::Null).is_err());
}

#[test]
fn words_the_contract_does_not_know_fail_instead_of_defaulting() {
    let bad = serde_json::json!({"percent": 100, "mode": "sometimes"});
    assert!(eval("limit.full", &bad).is_err());
    let back =
        serde_json::json!({"steps": [{"event": "tick", "at": 10}, {"event": "tick", "at": 5}]});
    assert!(eval("reader.script", &back).is_err());
}
