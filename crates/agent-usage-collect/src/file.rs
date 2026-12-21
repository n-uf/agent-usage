//! The cache file's shape: the usage-file contract's record (`contract/usage-file.md`), plus
//! one `cache` object.
//!
//! The cache file is a *status record*: the same JSON cl_audit's agent writes for other tools
//! (`state`, `updatedAt`, `fiveHour`, `fiveHourResets`, `weekly`, `weeklyResets`, `noFiveHour`,
//! `scoped`, `credits`, `creditsAt`, `source`, `plan`, `nextTry`, `numbersAccount`,
//! `numbersOrganization`, `numbersOwner`, `ownerUnconfirmed`), so any reader of that contract,
//! and the model's own `record.decode`, reads it. It holds **no secret**: never a token.
//! `cache` is the one addition, ignored by contract readers:
//!
//! ```json
//! "cache": { "version": 1, "key": "<cache key>", "writtenAt": 1800000000.25 }
//! ```
//!
//! `writtenAt` is when the file was written (an attempt, good or failed); `updatedAt` is when
//! the numbers were read; `nextTry` is the earliest time anyone should ask again (the
//! reader's backoff after a busy answer, shared so the other processes honour it).

use agent_usage_model::record::StatusRecord;
use agent_usage_model::time::Epoch;
use agent_usage_model::{Credits, ScopedLimit, Source, Usage};
use serde_json::{json, Map, Value};

/// The `cache.version` this build writes and reads.
pub const VERSION: u64 = 1;

/// One cache file's content.
#[derive(Clone, Debug, PartialEq)]
pub struct Entry {
    /// The key it is filed under.
    pub key: String,
    /// What was read: state, numbers, whose they are, when to try again.
    pub record: StatusRecord,
    /// When the file was written.
    pub written_at: Epoch,
}

impl Entry {
    /// An entry for a read that ended in `state` (the reader's word: `ok`, `rateLimited`,
    /// `failed("offline")`, ...), with the numbers when it has some.
    pub fn new(
        key: impl Into<String>,
        state: impl Into<String>,
        usage: Option<&Usage>,
        written_at: Epoch,
    ) -> Entry {
        let mut record = StatusRecord::new(state);
        if let Some(u) = usage {
            record.five_hour = u.five_hour;
            record.five_hour_resets = u.five_hour_resets;
            record.weekly = u.weekly;
            record.weekly_resets = u.weekly_resets;
            record.updated_at = Some(u.fetched_at);
            record.source = Some(u.source.clone());
            record.scoped = Some(u.scoped.clone());
            record.credits = u.credits.clone();
            record.no_five_hour = Some(u.no_five_hour);
        }
        Entry {
            key: key.into(),
            record,
            written_at,
        }
    }

    /// The numbers the entry holds, as the model's [`Usage`].
    pub fn usage(&self) -> Option<Usage> {
        self.record.usage(Source::Other("cache".to_string()))
    }

    /// The entry says the last read was good.
    pub fn is_ok(&self) -> bool {
        self.record.state == "ok"
    }
}

fn put(m: &mut Map<String, Value>, key: &str, v: Option<f64>) {
    if let Some(x) = v.filter(|x| x.is_finite()) {
        m.insert(key.into(), json!(x));
    }
}

fn put_str(m: &mut Map<String, Value>, key: &str, v: &Option<String>) {
    if let Some(s) = v {
        m.insert(key.into(), json!(s));
    }
}

fn credits_value(c: &Credits) -> Value {
    let mut m = Map::new();
    m.insert("enabled".into(), json!(c.enabled));
    m.insert("out".into(), json!(c.out));
    put(&mut m, "used", c.used.map(|d| d.to_f64()));
    put(&mut m, "cap", c.cap.map(|d| d.to_f64()));
    put_str(&mut m, "currency", &c.currency);
    put(&mut m, "spentAt", c.spent_at);
    Value::Object(m)
}

fn scoped_value(l: &ScopedLimit) -> Value {
    let mut m = Map::new();
    m.insert("name".into(), json!(l.name));
    put(&mut m, "percent", l.percent);
    put(&mut m, "resets", l.resets_at);
    Value::Object(m)
}

/// The entry as the file's JSON (keys sorted, absent values left out, no secret).
pub fn encode(e: &Entry) -> Value {
    let r = &e.record;
    let mut m = Map::new();
    m.insert("state".into(), json!(r.state));
    put(&mut m, "updatedAt", r.updated_at);
    put(&mut m, "fiveHour", r.five_hour);
    put(&mut m, "fiveHourResets", r.five_hour_resets);
    put(&mut m, "weekly", r.weekly);
    put(&mut m, "weeklyResets", r.weekly_resets);
    if let Some(b) = r.no_five_hour {
        m.insert("noFiveHour".into(), json!(b));
    }
    if let Some(list) = &r.scoped {
        m.insert(
            "scoped".into(),
            Value::Array(list.iter().map(scoped_value).collect()),
        );
    }
    if let Some(c) = &r.credits {
        m.insert("credits".into(), credits_value(c));
    }
    put(&mut m, "creditsAt", r.credits_at);
    put_str(
        &mut m,
        "source",
        &r.source.as_ref().map(|s| s.as_str().to_string()),
    );
    put_str(&mut m, "plan", &r.plan);
    put(&mut m, "nextTry", r.next_try);
    put(&mut m, "noPlanSince", r.no_plan_since);
    put_str(&mut m, "numbersAccount", &r.numbers_account);
    put_str(&mut m, "numbersOrganization", &r.numbers_organization);
    put_str(&mut m, "numbersOwner", &r.numbers_owner);
    if let Some(b) = r.owner_unconfirmed {
        m.insert("ownerUnconfirmed".into(), json!(b));
    }
    m.insert(
        "cache".into(),
        json!({ "version": VERSION, "key": e.key, "writtenAt": e.written_at }),
    );
    Value::Object(m)
}

/// The entry in a file's JSON. `None`: not a status record, a `cache.version` this build does
/// not know, or a known key of the wrong type. A plain status record with no `cache` object
/// reads as an entry written when its numbers were read.
pub fn decode(file: &Value, now: Epoch) -> Option<Entry> {
    let record = StatusRecord::decode(file, now)?;
    let cache = file.get("cache");
    if let Some(c) = cache {
        if c.get("version").and_then(Value::as_u64) != Some(VERSION) {
            return None;
        }
    }
    let written_at = cache
        .and_then(|c| c.get("writtenAt"))
        .and_then(Value::as_f64)
        .or(record.updated_at)?;
    let key = cache
        .and_then(|c| c.get("key"))
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();
    Some(Entry {
        key,
        record,
        written_at,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use agent_usage_model::decimal::Decimal;

    fn usage() -> Usage {
        let mut u = Usage::empty(1_800_000_000.5, Source::Endpoint);
        u.five_hour = Some(41.0);
        u.five_hour_resets = Some(1_800_003_000.0);
        u.weekly = Some(12.5);
        u.weekly_resets = Some(1_800_400_000.0);
        u.scoped = vec![ScopedLimit {
            name: "Lab".into(),
            percent: Some(7.0),
            resets_at: Some(1_800_400_000.0),
        }];
        u.credits = Some(Credits {
            enabled: true,
            used: Decimal::parse("4.20"),
            cap: Decimal::parse("50"),
            currency: Some("USD".into()),
            out: false,
            spent_at: None,
        });
        u
    }

    #[test]
    fn an_entry_round_trips_through_the_contract_record() {
        let mut e = Entry::new("ann", "ok", Some(&usage()), 1_800_000_001.0);
        e.record.next_try = Some(1_800_000_300.0);
        e.record.numbers_account = Some("acct-1".into());
        let file = encode(&e);
        let back = decode(&file, 1_800_000_002.0).expect("decodes");
        assert_eq!(back.record.state, "ok");
        assert_eq!(back.key, "ann");
        assert_eq!(back.written_at, 1_800_000_001.0);
        assert_eq!(back.record.next_try, Some(1_800_000_300.0));
        let u = back.usage().expect("numbers");
        assert_eq!(u.five_hour, Some(41.0));
        assert_eq!(u.weekly_resets, Some(1_800_400_000.0));
        assert_eq!(u.fetched_at, 1_800_000_000.5);
        assert_eq!(u.source, Source::Endpoint);
        assert_eq!(u.scoped[0].name, "Lab");
        let c = u.credits.expect("credits");
        assert_eq!(c.used.map(|d| d.to_string()), Some("4.2".into()));
        assert_eq!(c.cap.map(|d| d.to_string()), Some("50".into()));
    }

    #[test]
    fn no_secret_and_no_unknown_key_shapes() {
        let file = encode(&Entry::new("ann", "rateLimited", None, 1.0));
        let text = file.to_string();
        assert!(!text.to_lowercase().contains("token"));
        assert_eq!(file["state"], "rateLimited");
        assert!(file.get("fiveHour").is_none());
    }

    #[test]
    fn an_unknown_version_is_absent() {
        let mut file = encode(&Entry::new("ann", "ok", Some(&usage()), 1_800_000_001.0));
        file["cache"]["version"] = json!(2);
        assert!(decode(&file, 1_800_000_002.0).is_none());
    }

    #[test]
    fn a_plain_contract_record_reads_too() {
        let file = json!({"state": "ok", "updatedAt": 1_800_000_000.0, "weekly": 3.0});
        let e = decode(&file, 1_800_000_010.0).expect("plain record");
        assert_eq!(e.written_at, 1_800_000_000.0);
        assert_eq!(e.key, "");
    }

    #[test]
    fn garbage_is_absent() {
        assert!(decode(&json!([1, 2]), 1.0).is_none());
        assert!(decode(&json!({"state": 3}), 1.0).is_none());
    }
}
