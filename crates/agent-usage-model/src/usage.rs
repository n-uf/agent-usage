//! Anthropic's usage reply read into numbers (`/api/oauth/usage`, and Claude Code's own
//! `get_usage` answer, which carries the same body), and the profile reply's ids.
//!
//! Port of cl_audit's `UsageParser` and the credits half of ProfileCore's `Limits`.
//! A missing number is `None`, never 0; money is an exact [`Decimal`].

use crate::decimal::Decimal;
use crate::json::{self, Obj};
use crate::model::{Credits, ScopedLimit, Usage};
use crate::time::{parse_date, Epoch};
use serde_json::Value;

/// The percent of a window: its `utilization`, `used_percentage` or `percent`, whichever is a
/// number first.
pub fn percent(w: &Obj) -> Option<f64> {
    ["utilization", "used_percentage", "percent"]
        .iter()
        .find_map(|k| json::num(w.get(*k)))
}

/// The usage endpoint's reply. Accepts `{five_hour: {utilization, resets_at}, seven_day: {..}}`
/// and the `{limits: [{type, percent, resets_at}]}` variant (any kind naming "seven" or "week"
/// is the week). `None` when the reply holds no window number at all.
///
/// `now`: when it was read. `source`: how the caller names where the numbers came from.
pub fn from_api(body: &Value, now: Epoch, source: &str) -> Option<Usage> {
    let j = body.as_object()?;
    let mut u = Usage::empty(now, source);
    if let Some(w) = json::obj(j.get("five_hour")) {
        u.five_hour = percent(w);
        u.five_hour_resets = parse_date(w.get("resets_at"));
    }
    if let Some(w) = json::obj(j.get("seven_day")) {
        u.weekly = percent(w);
        u.weekly_resets = parse_date(w.get("resets_at"));
    }
    if u.five_hour.is_none() && u.weekly.is_none() {
        if let Some(limits) = json::objects(j.get("limits")) {
            for w in limits {
                // the first of type / name / window that is there, even when it is not text
                let kind = ["type", "name", "window"]
                    .iter()
                    .find_map(|k| w.get(*k))
                    .and_then(|v| v.as_str())
                    .unwrap_or("")
                    .to_lowercase();
                if kind.contains("five") || kind.contains("5h") || kind.contains("session") {
                    u.five_hour = percent(w);
                    u.five_hour_resets = parse_date(w.get("resets_at"));
                } else if kind.contains("seven") || kind.contains("week") {
                    u.weekly = percent(w);
                    u.weekly_resets = parse_date(w.get("resets_at"));
                }
            }
        }
    }
    if u.five_hour.is_none() && u.weekly.is_none() {
        return None;
    }
    u.scoped = scoped(j);
    u.credits = credits(j).map(|c| credit_amounts(c, j));
    u.no_five_hour = no_five_hour(j);
    Some(u)
}

/// Claude Code's answer to a `get_usage` control request, from its output lines (stream-json
/// objects): the `control_response` for `request_id`, whose `response.response.rate_limits` is
/// the usage endpoint's own body. Where it differs from the endpoint's body:
///
/// - an idle 5-hour window (no 5-hour number while `limits[]` lists a session limit: the plan
///   has one) is 0% with no reset; a plan whose `limits[]` list no session limit has none;
/// - the model limits come from `model_scoped` when `limits` named none.
///
/// `None`: no such answer, an error answer, `rate_limits` null or empty of numbers.
pub fn from_claude_code(
    lines: &[Value],
    request_id: &str,
    now: Epoch,
    source: &str,
) -> Option<Usage> {
    let r = matching_response(lines, request_id)?;
    if json::string(r.get("subtype")) != Some("success") {
        return None;
    }
    let limits = json::obj(json::obj(r.get("response"))?.get("rate_limits"))?;
    let mut u = from_api(&Value::Object(limits.clone()), now, source)?;
    let lists_limits = matches!(limits.get("limits"), Some(Value::Array(a)) if !a.is_empty());
    if u.five_hour.is_none() && !u.no_five_hour && lists_limits {
        u.five_hour = Some(0.0);
    }
    if u.scoped.is_empty() {
        if let Some(rows) = json::objects(limits.get("model_scoped")) {
            u.scoped = rows
                .into_iter()
                .filter_map(|w| {
                    let name = json::string(w.get("display_name")).filter(|n| !n.is_empty())?;
                    Some(ScopedLimit {
                        name: name.to_string(),
                        percent: percent(w),
                        resets_at: parse_date(w.get("resets_at")),
                    })
                })
                .collect();
        }
    }
    Some(u)
}

/// Claude Code answered the `get_usage` request successfully with `rate_limits` null or absent:
/// what it says for a folder with no plan, and for one with no sign-in at all. Never for an
/// error answer, no answer, or limits with no numbers in them.
pub fn claude_code_said_no_limits(lines: &[Value], request_id: &str) -> bool {
    let Some(r) = matching_response(lines, request_id) else {
        return false;
    };
    if json::string(r.get("subtype")) != Some("success") {
        return false;
    }
    match json::obj(r.get("response")) {
        Some(body) => matches!(body.get("rate_limits"), None | Some(Value::Null)),
        None => false,
    }
}

fn matching_response<'a>(lines: &'a [Value], request_id: &str) -> Option<&'a Obj> {
    lines.iter().find_map(|line| {
        let o = line.as_object()?;
        if json::string(o.get("type")) != Some("control_response") {
            return None;
        }
        let r = json::obj(o.get("response"))?;
        (json::string(r.get("request_id")) == Some(request_id)).then_some(r)
    })
}

// -- credits -------------------------------------------------------------------------------

/// What a JSON value says as a flag the way `NSNumber.boolValue` does: a boolean, or a number
/// that is not zero.
fn lenient_flag(v: Option<&Value>) -> Option<bool> {
    match v {
        Some(Value::Bool(b)) => Some(*b),
        Some(Value::Number(n)) => n.as_f64().map(|x| x != 0.0),
        _ => None,
    }
}

/// `{amount_minor, currency, exponent}` as whole units: `420` at exponent 2 is `4.20`. An
/// amount is taken only where the unit is given (a missing exponent is 2).
fn money(v: Option<&Value>) -> Option<(Decimal, Option<String>)> {
    let d = json::obj(v)?;
    let Value::Number(minor) = d.get("amount_minor")? else {
        return None;
    };
    let exponent = json::num(d.get("exponent")).map_or(2, |x| x as i64);
    let amount = Decimal::from_minor(minor, exponent)?;
    Some((amount, json::string(d.get("currency")).map(str::to_string)))
}

/// `spend: {enabled, disabled_reason, used: {amount_minor, currency, exponent}, limit}` and
/// `extra_usage: {is_enabled, disabled_reason, spend_limit_reached}`.
pub fn credits(j: &Obj) -> Option<Credits> {
    let extra = json::obj(j.get("extra_usage"));
    let reached_cap = extra.and_then(|e| lenient_flag(e.get("spend_limit_reached"))) == Some(true);
    if let Some(s) = json::obj(j.get("spend")) {
        let used = money(s.get("used"));
        let cap = money(s.get("limit")).or_else(|| money(s.get("cap")));
        let currency = used
            .as_ref()
            .and_then(|u| u.1.clone())
            .or_else(|| cap.as_ref().and_then(|c| c.1.clone()))
            .or_else(|| {
                extra
                    .and_then(|e| json::string(e.get("currency")))
                    .map(str::to_string)
            });
        return Some(Credits {
            enabled: lenient_flag(s.get("enabled")).unwrap_or(false),
            used: used.map(|u| u.0),
            cap: cap.map(|c| c.0),
            currency,
            out: json::string(s.get("disabled_reason")) == Some("out_of_credits") || reached_cap,
            spent_at: None,
        });
    }
    let e = extra?;
    Some(Credits {
        enabled: lenient_flag(e.get("is_enabled")).unwrap_or(false),
        used: None,
        cap: None,
        currency: json::string(e.get("currency")).map(str::to_string),
        out: json::string(e.get("disabled_reason")) == Some("out_of_credits") || reached_cap,
        spent_at: None,
    })
}

/// What `extra_usage` adds where `spend` gave nothing:
///
/// - on or off: `extra_usage.is_enabled`, when `spend` is there without its own `enabled`;
/// - each amount on its own (the amount spent `used_credits`, the cap `monthly_limit`), in
///   units of 10^-`decimal_places`. Taken only where `decimal_places` is a whole number from 0
///   to 6, each amount is a plain number of 0 or more, and `extra_usage` names a currency that
///   agrees with `spend`'s (or `spend` named none): amounts in two currencies are never put
///   side by side.
pub fn credit_amounts(c: Credits, j: &Obj) -> Credits {
    let Some(e) = json::obj(j.get("extra_usage")) else {
        return c;
    };
    let mut out = c.clone();
    if let Some(s) = json::obj(j.get("spend")) {
        if json::flag(s.get("enabled")).is_none() {
            if let Some(on) = json::flag(e.get("is_enabled")) {
                out.enabled = on;
            }
        }
    }
    if !(c.used.is_none() || c.cap.is_none()) {
        return out;
    }
    let Some(d) = json::num(e.get("decimal_places")) else {
        return out;
    };
    if d != d.round() || !(0.0..=6.0).contains(&d) {
        return out;
    }
    let places = d as u32;
    let Some(code) = json::string(e.get("currency"))
        .map(str::to_uppercase)
        .filter(|s| !s.is_empty())
    else {
        return out;
    };
    if let Some(have) = &c.currency {
        if have.to_uppercase() != code {
            return out;
        }
    }
    let amount = |key: &str| -> Option<Decimal> {
        let Some(Value::Number(n)) = e.get(key) else {
            return None;
        };
        let x = Decimal::from_json(n)?;
        if x.is_negative() {
            return None;
        }
        x.shift_down(places)
    };
    if out.used.is_none() {
        out.used = amount("used_credits");
    }
    if out.cap.is_none() {
        out.cap = amount("monthly_limit");
    }
    if out.currency.is_none() && (out.used.is_some() || out.cap.is_some()) {
        out.currency = Some(code);
    }
    out
}

/// The plan has no 5-hour limit at all (Ultra): no `five_hour` window and no "session" kind in
/// `limits[]`. A plan that has one but no session open (Max) still lists the session limit.
pub fn no_five_hour(j: &Obj) -> bool {
    if json::obj(j.get("five_hour")).is_some() {
        return false;
    }
    let Some(limits) = json::objects(j.get("limits")) else {
        return false;
    };
    if limits.is_empty() {
        return false;
    }
    !limits.iter().any(|l| {
        json::string(l.get("kind")) == Some("session")
            || json::string(l.get("group")) == Some("session")
    })
}

/// The model limits in `limits[]`: `{kind: "weekly_scoped", percent, resets_at, scope: {model: {display_name}}}`.
pub fn scoped(j: &Obj) -> Vec<ScopedLimit> {
    let Some(limits) = json::objects(j.get("limits")) else {
        return Vec::new();
    };
    limits
        .into_iter()
        .filter_map(|w| {
            if json::string(w.get("kind")) != Some("weekly_scoped") {
                return None;
            }
            let model = json::obj(json::obj(w.get("scope"))?.get("model"))?;
            let name = json::string(model.get("display_name"))
                .or_else(|| json::string(model.get("id")))?;
            if name.is_empty() {
                return None;
            }
            Some(ScopedLimit {
                name: name.to_string(),
                percent: percent(w),
                resets_at: parse_date(w.get("resets_at")),
            })
        })
        .collect()
}

// -- the profile reply's ids ----------------------------------------------------------------

/// The first e-mail address anywhere in the profile reply (it sits under `account.email_address`
/// or `email`): a key with "email" in its name whose value is text with an `@`, else the first
/// found deeper.
pub fn email(reply: &Value) -> Option<String> {
    match reply {
        Value::Object(d) => {
            for (k, x) in d {
                if k.to_lowercase().contains("email") {
                    if let Value::String(s) = x {
                        if s.contains('@') {
                            return Some(s.clone());
                        }
                    }
                }
            }
            d.values().find_map(email)
        }
        Value::Array(a) => a.iter().find_map(email),
        _ => None,
    }
}

fn uuid_of(reply: &Value, section: &str) -> Option<String> {
    let id =
        json::string(json::obj(json::obj(Some(reply))?.get(section)).and_then(|a| a.get("uuid")))?;
    (!id.is_empty()).then(|| id.to_string())
}

/// The account's id in the profile reply (`account.uuid`), or `None` when it names none (or an
/// empty one).
pub fn account_id(reply: &Value) -> Option<String> {
    uuid_of(reply, "account")
}

/// The account's organisation id (`organization.uuid`), or `None` when it names none.
pub fn organization_id(reply: &Value) -> Option<String> {
    uuid_of(reply, "organization")
}
