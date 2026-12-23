//! Older account settings taken over as facts, without making them say more than they did.
//!
//! The old form is one flat object per account: a price, a cancellation switch with its date,
//! one date that means "renews" or "ends" depending on the rest, and a switch that leaves the
//! account out of totals. Every fact made from it has the origin `legacy` (or `estimate`), so an
//! explicit statement always replaces it and nothing is upgraded to confirmed on the way.

use super::{Date, Field, RegisterError};
use crate::json::Obj;
use crate::v2::Timestamp;
use serde_json::{json, Value};

/// What an old account's settings come to.
#[derive(Clone, Debug, PartialEq)]
pub struct LegacyImport {
    /// Facts in the register's JSON, ready for [`super::resolve_json`].
    pub facts: Vec<Value>,
    /// Left out of capacity totals. The owner's local policy, not a commercial fact: it never
    /// becomes one.
    pub excluded: bool,
}

/// Reads old settings: `{price, currency, notBilled, gift, cancelled, cancelledAt, renewal,
/// renewalEstimated, excluded, zone}`, every member optional.
///
/// - an absent price stays absent, and `"0"` stays an explicit zero;
/// - `cancelled: false` is the switch's default and says nothing about renewal;
/// - `renewal` is the end of a canceled or gifted plan and the renewal date of any other; one
///   that was worked out from the plan's start stays an estimate.
pub fn legacy_facts(
    subscription_id: &str,
    old: &Value,
    recorded_at: Timestamp,
) -> Result<LegacyImport, RegisterError> {
    let m = old.as_object().ok_or(RegisterError::Bad("legacy"))?;
    let flag = |key: &'static str| super::optional(m, key, Value::as_bool);
    let date = |key: &'static str| super::optional(m, key, |v| Date::parse(v.as_str()?));
    let cancelled = flag("cancelled")?.unwrap_or(false);
    let gift = flag("gift")?.unwrap_or(false);
    let estimated = flag("renewalEstimated")?.unwrap_or(false);

    let mut facts = Vec::new();
    let mut add = |field: Field, value: Value, origin: &str| {
        let mut f = Obj::new();
        f.insert("subscriptionId".into(), json!(subscription_id));
        f.insert("field".into(), json!(field.as_str()));
        f.insert("value".into(), value);
        f.insert("origin".into(), json!(origin));
        f.insert("recordedAt".into(), json!(recorded_at.to_string()));
        f.insert("revision".into(), json!(1));
        if let Some(zone) = m.get("zone").filter(|z| z.is_string()) {
            f.insert("zone".into(), zone.clone());
        }
        facts.push(Value::Object(f));
    };
    if flag("notBilled")?.unwrap_or(false) {
        add(Field::Price, json!({"notBilled": true}), "legacy");
    } else if let Some(price) = m.get("price").filter(|v| !v.is_null()) {
        let mut value = Obj::new();
        value.insert("amount".into(), price.clone());
        if let Some(c) = m.get("currency").filter(|v| !v.is_null()) {
            value.insert("currency".into(), c.clone());
        }
        super::read_price(&value)?;
        add(Field::Price, Value::Object(value), "legacy");
    }
    if gift {
        add(Field::Payer, json!("sponsor"), "legacy");
    }
    if cancelled || gift {
        let renewal = if cancelled {
            "will_not_renew"
        } else {
            "fixed_term"
        };
        add(Field::Renewal, json!(renewal), "legacy");
    }
    if cancelled {
        if let Some(on) = date("cancelledAt")? {
            add(
                Field::CancellationRequested,
                json!(on.to_string()),
                "legacy",
            );
        }
    }
    if let Some(on) = date("renewal")? {
        let origin = if estimated { "estimate" } else { "legacy" };
        if cancelled || gift {
            add(
                Field::EffectiveEnd,
                json!({"endsOn": on.to_string()}),
                origin,
            );
        } else {
            add(Field::NextRenewal, json!(on.to_string()), origin);
        }
    }
    Ok(LegacyImport {
        facts,
        excluded: flag("excluded")?.unwrap_or(false),
    })
}
