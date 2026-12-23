//! Shared by the `contract/v2/` tests: the fixtures, a check against the JSON schemas, and a
//! small deterministic random source.
#![allow(dead_code)]

use serde_json::Value;
use std::path::PathBuf;

fn read(path: &str) -> Value {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../contract/v2")
        .join(path);
    let text = std::fs::read_to_string(&path).unwrap_or_else(|e| panic!("{}: {e}", path.display()));
    serde_json::from_str(&text).unwrap_or_else(|e| panic!("{}: {e}", path.display()))
}

/// A fixture file of the format this suite knows.
pub fn fixture(name: &str) -> Value {
    let v = read(&format!("fixtures/{name}"));
    assert_eq!(v["format"], 1, "{name}: unknown format");
    v
}

pub fn list<'a>(v: &'a Value, key: &str) -> &'a Vec<Value> {
    v[key].as_array().unwrap_or_else(|| panic!("no {key}"))
}

pub fn text<'a>(v: &'a Value, key: &str) -> &'a str {
    v[key].as_str().unwrap_or_else(|| panic!("no {key} in {v}"))
}

/// A result, or pool totals, without the members that say what a meter means (`level`, `pace`,
/// `blocker`): the form of `selection.json`, which is older than they are. Each must be there to
/// be taken out, and the rest must be exactly what it was. `verdicts.json` has their own cases.
pub fn without_verdicts(mut v: Value) -> Value {
    fn window(w: &mut Value) {
        let w = w.as_object_mut().unwrap();
        assert!(w.remove("level").is_some_and(|l| l.is_string()));
        w.remove("pace");
    }
    if let Some(meters) = v.get_mut("meters") {
        for m in meters.as_array_mut().unwrap() {
            window(&mut m["window"]);
        }
        return v;
    }
    let blocker = v.as_object_mut().unwrap().remove("blocker");
    assert!(blocker.is_some_and(|b| b.is_null() || b.is_object()));
    if let Some(windows) = v.pointer_mut("/snapshot/windows") {
        windows.as_array_mut().unwrap().iter_mut().for_each(window);
    }
    v
}

/// The schemas, by file.
pub struct Schemas(Vec<(&'static str, Value)>);

impl Schemas {
    pub fn load() -> Schemas {
        Schemas(
            [
                "record.schema.json",
                "result.schema.json",
                "subscription.schema.json",
            ]
            .map(|f| (f, read(f)))
            .to_vec(),
        )
    }

    /// What `value` breaks in the schema at `reference` (`file#/pointer`). Knows the keywords
    /// the three schemas use, except `pattern`: the grammar is the parser's, tested apart. A
    /// keyword it does not know fails.
    pub fn problems(&self, reference: &str, value: &Value) -> Vec<String> {
        let mut out = Vec::new();
        self.at("", reference, value, "$", &mut out);
        out
    }

    /// As [`Schemas::problems`], and members no schema names are problems too: what a writer
    /// must keep to.
    pub fn unlisted(&self, reference: &str, value: &Value) -> Vec<String> {
        let mut allowed = Vec::new();
        self.names("", reference, &mut allowed);
        value
            .as_object()
            .into_iter()
            .flatten()
            .filter(|(k, _)| !allowed.contains(k))
            .map(|(k, _)| k.clone())
            .collect()
    }

    fn find(&self, file: &str, reference: &str) -> (&'static str, &Value) {
        let (named, pointer) = reference.split_once('#').unwrap_or((reference, ""));
        let wanted = if named.is_empty() { file } else { named };
        let (name, root) = self
            .0
            .iter()
            .find(|(n, _)| *n == wanted)
            .unwrap_or_else(|| panic!("no schema {wanted}"));
        let found = root
            .pointer(pointer)
            .unwrap_or_else(|| panic!("no {pointer} in {wanted}"));
        (name, found)
    }

    fn names(&self, file: &str, reference: &str, out: &mut Vec<String>) {
        let (file, schema) = self.find(file, reference);
        self.names_in(file, schema, out);
    }

    fn names_in(&self, file: &str, schema: &Value, out: &mut Vec<String>) {
        if let Some(p) = schema["properties"].as_object() {
            out.extend(p.keys().cloned());
        }
        if let Some(r) = schema["$ref"].as_str() {
            self.names(file, r, out);
        }
        for key in ["allOf", "oneOf", "anyOf"] {
            for s in schema[key].as_array().into_iter().flatten() {
                self.names_in(file, s, out);
            }
        }
    }

    fn at(&self, file: &str, reference: &str, v: &Value, path: &str, out: &mut Vec<String>) {
        let (file, schema) = self.find(file, reference);
        self.check(file, schema, v, path, out);
    }

    fn check(&self, file: &str, schema: &Value, v: &Value, path: &str, out: &mut Vec<String>) {
        let schema = schema.as_object().expect("a schema is an object");
        let fails = |s: &Value| {
            let mut p = Vec::new();
            self.check(file, s, v, path, &mut p);
            !p.is_empty()
        };
        for (key, rule) in schema {
            let good = match key.as_str() {
                "$schema" | "$id" | "$defs" | "title" | "description" | "pattern" => true,
                "$ref" => {
                    self.at(file, rule.as_str().unwrap(), v, path, out);
                    true
                }
                "type" => match rule.as_str().unwrap() {
                    "object" => v.is_object(),
                    "array" => v.is_array(),
                    "string" => v.is_string(),
                    "boolean" => v.is_boolean(),
                    "integer" => v.is_i64() || v.is_u64(),
                    "number" => v.is_number(),
                    "null" => v.is_null(),
                    other => panic!("type {other}"),
                },
                "const" => v == rule,
                "enum" => rule.as_array().unwrap().contains(v),
                "required" => rule
                    .as_array()
                    .unwrap()
                    .iter()
                    .all(|k| v.get(k.as_str().unwrap()).is_some()),
                "properties" => {
                    for (name, s) in rule.as_object().unwrap() {
                        if let Some(x) = v.get(name) {
                            self.check(file, s, x, &format!("{path}.{name}"), out);
                        }
                    }
                    true
                }
                "items" => {
                    for (i, x) in v.as_array().into_iter().flatten().enumerate() {
                        self.check(file, rule, x, &format!("{path}[{i}]"), out);
                    }
                    true
                }
                "oneOf" => {
                    let all = rule.as_array().unwrap();
                    let n = all.iter().filter(|s| !fails(s)).count();
                    // two forms told apart by `pattern` alone both match here
                    n == 1 || (n > 1 && all.iter().any(|s| s["$ref"].is_string()))
                }
                "anyOf" => rule.as_array().unwrap().iter().any(|s| !fails(s)),
                "allOf" => {
                    for s in rule.as_array().unwrap() {
                        self.check(file, s, v, path, out);
                    }
                    true
                }
                "minimum" => v.as_f64().map_or(true, |x| x >= rule.as_f64().unwrap()),
                "maximum" => v.as_f64().map_or(true, |x| x <= rule.as_f64().unwrap()),
                "minLength" => v
                    .as_str()
                    .map_or(true, |s| s.chars().count() as u64 >= rule.as_u64().unwrap()),
                "maxLength" => v
                    .as_str()
                    .map_or(true, |s| s.chars().count() as u64 <= rule.as_u64().unwrap()),
                "maxItems" => v
                    .as_array()
                    .map_or(true, |a| a.len() as u64 <= rule.as_u64().unwrap()),
                other => panic!("the check knows no keyword {other}"),
            };
            if !good {
                out.push(format!("{path}: {key}"));
            }
        }
    }
}

/// Every order of a few items; of many, every rotation and its reverse.
pub fn orders<T: Clone>(items: &[T]) -> Vec<Vec<T>> {
    if items.len() > 4 {
        return (0..items.len())
            .flat_map(|i| {
                let mut a = items.to_vec();
                a.rotate_left(i);
                let mut b = a.clone();
                b.reverse();
                [a, b]
            })
            .collect();
    }
    if items.is_empty() {
        return vec![Vec::new()];
    }
    let mut out = Vec::new();
    for i in 0..items.len() {
        let mut rest = items.to_vec();
        let first = rest.remove(i);
        for mut tail in orders(&rest) {
            tail.insert(0, first.clone());
            out.push(tail);
        }
    }
    out
}

/// xorshift64*: the same numbers on every run.
pub struct Random(pub u64);

impl Random {
    pub fn next(&mut self) -> u64 {
        self.0 ^= self.0 >> 12;
        self.0 ^= self.0 << 25;
        self.0 ^= self.0 >> 27;
        self.0.wrapping_mul(0x2545_F491_4F6C_DD1D)
    }

    pub fn below(&mut self, n: u64) -> u64 {
        self.next() % n
    }

    pub fn pick<'a, T>(&mut self, items: &'a [T]) -> &'a T {
        &items[self.below(items.len() as u64) as usize]
    }
}
