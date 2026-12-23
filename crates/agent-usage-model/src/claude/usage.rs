//! Anthropic's usage reply read into numbers (`/api/oauth/usage`, and Claude Code's own
//! `get_usage` answer, which carries the same body), and the profile reply's ids.
//!
//! Port of cl_audit's `UsageParser` and the credits half of ProfileCore's `Limits`.
//! A missing number is `None`, never 0; money is an exact [`Decimal`].

use crate::decimal::Decimal;
use crate::json::{self, Obj};
use crate::model::{Credits, QuotaWindow, ScopedLimit, Source, Usage, WindowState};
use crate::time::{parse_date, Epoch};
use crate::v2::{
    token_of, Cadence, CreditV2, MeterState, Quantities, Refusal, TimeBasis, Timestamp, WindowV2,
};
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
/// `now`: when it was read. `source`: where the numbers came from.
pub fn from_api(body: &Value, now: Epoch, source: Source) -> Option<Usage> {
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

/// Claude Code's output as its lines of JSON: split on `\n`, a line that is not JSON skipped
/// (the output may carry other text, and a half line at the end), as cl_audit does.
pub fn claude_code_lines(output: &str) -> Vec<Value> {
    output
        .split('\n')
        .filter_map(|line| serde_json::from_str::<Value>(line).ok())
        .collect()
}

/// [`from_claude_code`] over Claude Code's whole output text.
pub fn from_claude_code_output(
    output: &str,
    request_id: &str,
    now: Epoch,
    source: Source,
) -> Option<Usage> {
    from_claude_code(&claude_code_lines(output), request_id, now, source)
}

/// [`claude_code_said_no_limits`] over Claude Code's whole output text.
pub fn claude_code_output_said_no_limits(output: &str, request_id: &str) -> bool {
    claude_code_said_no_limits(&claude_code_lines(output), request_id)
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
    source: Source,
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

// -- refusals, and whether there are limits at all --------------------------------------------

/// A limit Claude refuses to go past right now (`locked_reason`), named as the v2 records name
/// meters. A full limit that is not locked still answers on credits; a locked one does not.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LockedWindow {
    /// `five_hour` or `weekly`.
    pub id: String,
    /// `all`, or `model:<name>` for a model's own week.
    pub scope: String,
    /// The reply's own word, when it gave one (`weekly_limit`).
    pub reason: Option<String>,
}

impl LockedWindow {
    fn new(id: &str, scope: &str, reason: Option<String>) -> LockedWindow {
        LockedWindow {
            id: id.to_string(),
            scope: scope.to_string(),
            reason,
        }
    }
}

/// A window's `locked_reason`: `Some(reason)` when it is locked. A text that is not empty is a
/// lock and its reason, `true` is a lock with none; `null`, `false` and `""` are no lock.
fn lock_of(w: &Obj) -> Option<Option<String>> {
    match w.get("locked_reason")? {
        Value::String(s) if !s.trim().is_empty() => Some(Some(s.trim().to_string())),
        Value::Bool(true) => Some(None),
        _ => None,
    }
}

/// The scope a model's display name has in the v2 records.
fn model_scope(name: &str) -> Option<String> {
    token_of(name).map(|t| format!("model:{t}"))
}

/// The locked windows of a usage reply's body: the two windows, then the models' own weeks.
pub fn locked_windows(limits: &Obj) -> Vec<LockedWindow> {
    let mut out: Vec<LockedWindow> = Vec::new();
    let mut add = |id: &str, scope: &str, w: &Obj| {
        if let Some(reason) = lock_of(w) {
            if !out.iter().any(|l| l.id == id && l.scope == scope) {
                out.push(LockedWindow::new(id, scope, reason));
            }
        }
    };
    for (key, id) in [("five_hour", "five_hour"), ("seven_day", "weekly")] {
        if let Some(w) = json::obj(limits.get(key)) {
            add(id, "all", w);
        }
    }
    for w in json::objects(limits.get("limits")).unwrap_or_default() {
        let model = json::obj(w.get("scope")).and_then(|s| json::obj(s.get("model")));
        let name = model.and_then(|m| {
            json::string(m.get("display_name")).or_else(|| json::string(m.get("id")))
        });
        match (json::string(w.get("kind")), name.and_then(model_scope)) {
            (Some("weekly_scoped"), Some(scope)) => add("weekly", &scope, w),
            (Some("session"), _) => add("five_hour", "all", w),
            (Some("weekly" | "weekly_all"), _) => add("weekly", "all", w),
            _ => {}
        }
    }
    for w in json::objects(limits.get("model_scoped")).unwrap_or_default() {
        if let Some(scope) = json::string(w.get("display_name")).and_then(model_scope) {
            add("weekly", &scope, w);
        }
    }
    out
}

/// The successful `get_usage` answer's own object.
fn claude_code_answer<'a>(lines: &'a [Value], request_id: &str) -> Option<&'a Obj> {
    let r = matching_response(lines, request_id)?;
    if json::string(r.get("subtype")) != Some("success") {
        return None;
    }
    json::obj(r.get("response"))
}

/// [`locked_windows`] of Claude Code's `get_usage` answer.
pub fn claude_code_locked_windows(lines: &[Value], request_id: &str) -> Vec<LockedWindow> {
    claude_code_answer(lines, request_id)
        .and_then(|a| json::obj(a.get("rate_limits")))
        .map(locked_windows)
        .unwrap_or_default()
}

/// `rate_limits_available` of Claude Code's `get_usage` answer: `false` when the account has no
/// limits to say, `true` when it has some even if this answer came without them (an empty
/// reply). `None`: not said.
pub fn claude_code_limits_available(lines: &[Value], request_id: &str) -> Option<bool> {
    json::flag(claude_code_answer(lines, request_id)?.get("rate_limits_available"))
}

/// What Claude Code says of the limits by itself after an answer.
#[derive(Clone, Debug, PartialEq)]
pub struct RateLimitEvent {
    /// The windows the event names, in percent like every other reading.
    pub usage: Usage,
    pub locked: Vec<LockedWindow>,
}

/// A `rate_limit_event` line. Its shares are **fractions** (`0.62`, from the API's headers) where
/// `get_usage` gives percents (`62`): they become percents here, once, in exact decimals, so
/// that `0.07` is `7` and not `7.000000000000001`. A window with the status `rejected` is locked.
/// `None`: not such a line, or one with no number for either window.
pub fn from_rate_limit_event(line: &Value, now: Epoch, source: Source) -> Option<RateLimitEvent> {
    let o = line.as_object()?;
    if json::string(o.get("type")) != Some("rate_limit_event") {
        return None;
    }
    let info = json::obj(o.get("rate_limit_info"))?;
    let named = json::string(info.get("rateLimitType"));
    let windows = json::obj(info.get("unifiedWindows"));
    let mut usage = Usage::empty(now, source);
    let mut locked = Vec::new();
    for (key, id) in [("five_hour", "five_hour"), ("seven_day", "weekly")] {
        // the window's own object, or the event's top level when the event is about this window
        let own = windows.and_then(|w| json::obj(w.get(key)));
        let top = (named == Some(key)).then_some(info);
        let of = |field: &str| {
            [own, top]
                .into_iter()
                .flatten()
                .find_map(|w| w.get(field).filter(|v| !v.is_null()))
        };
        let percent = json::num(of("utilization")).and_then(percent_of_fraction);
        let resets = parse_date(of("resetsAt"));
        if id == "weekly" {
            (usage.weekly, usage.weekly_resets) = (percent, resets);
        } else {
            (usage.five_hour, usage.five_hour_resets) = (percent, resets);
        }
        if json::string(of("status")) == Some("rejected") {
            locked.push(LockedWindow::new(id, "all", Some(format!("{id}_limit"))));
        }
    }
    let said = usage.five_hour.is_some() || usage.weekly.is_some() || !locked.is_empty();
    said.then_some(RateLimitEvent { usage, locked })
}

fn percent_of_fraction(x: f64) -> Option<f64> {
    if !x.is_finite() || x < 0.0 {
        return None;
    }
    Some(Decimal::parse(&format!("{x}"))?.shift_up(2)?.to_f64())
}

// -- the v2 records' form -----------------------------------------------------------------------

/// The lengths of Claude's windows (seconds).
const FIVE_HOURS: u64 = 5 * 3600;
const WEEK: u64 = 7 * 86_400;

/// A reading as v2 meters: `five_hour`, `weekly`, and `weekly` per model.
///
/// - a window with neither a number nor a reset is left out: nothing was said about it, and an
///   older observation keeps its own time;
/// - a 5-hour window that has not started is idle, with no reset rather than an unknown one;
/// - a plan without a 5-hour limit says so (`inapplicable`), which retires an older one.
///
/// Both windows are `fixed`: use only accumulates until the reset, so a later capture that shows
/// less (an old answer of Claude Code's) does not replace the provider's own figure.
///
/// `source` is a v2 source word (`claude_code`, `subscription_api`), and `basis` says whether
/// that source dated the numbers itself.
pub fn windows_v2(
    u: &Usage,
    locked: &[LockedWindow],
    source: &str,
    basis: TimeBasis,
) -> Vec<WindowV2> {
    let Some(observed_at) = Timestamp::from_epoch(u.fetched_at) else {
        return Vec::new();
    };
    let window = |id: &str, scope: &str, seconds: u64, w: QuotaWindow| {
        let locked = locked.iter().find(|l| l.id == id && l.scope == scope);
        let quantities = w
            .percent
            .filter(|p| p.is_finite() && *p >= 0.0)
            .and_then(|p| Decimal::parse(&format!("{p}")))
            .and_then(|used| Some(Quantities::of_limit(used, Decimal::new(100, 0)?)))
            .unwrap_or_default();
        let resets_at = w.resets_at.and_then(Timestamp::from_epoch);
        if w.state == WindowState::Active
            && !quantities.any()
            && resets_at.is_none()
            && locked.is_none()
        {
            return None;
        }
        Some(WindowV2 {
            id: id.to_string(),
            scope: scope.to_string(),
            cadence: Cadence::Fixed { seconds },
            state: match w.state {
                WindowState::IdleUnstarted => MeterState::Idle,
                WindowState::NotApplicable => MeterState::Inapplicable,
                _ => MeterState::Active,
            },
            unit: "percent".to_string(),
            currency: None,
            quantities,
            unlimited: false,
            refusal: locked.map(|l| {
                l.reason
                    .as_deref()
                    .and_then(Refusal::from_word)
                    .unwrap_or(Refusal::Other)
            }),
            resets_at,
            period_id: None,
            observed_at,
            time_basis: basis,
            source: source.to_string(),
        })
    };
    let mut out: Vec<WindowV2> = [
        window("five_hour", "all", FIVE_HOURS, u.five_hour_window()),
        window("weekly", "all", WEEK, u.weekly_window()),
    ]
    .into_iter()
    .flatten()
    .collect();
    for l in &u.scoped {
        let Some(scope) = model_scope(&l.name) else {
            continue;
        };
        let w = QuotaWindow {
            state: WindowState::Active,
            percent: l.percent,
            resets_at: l.resets_at,
        };
        if !out.iter().any(|w| w.scope == scope) {
            out.extend(window("weekly", &scope, WEEK, w));
        }
    }
    out
}

/// A reading's credits as a v2 balance (`extra_usage`): the amounts only with a currency to read
/// them in.
pub fn credits_v2(u: &Usage, source: &str, basis: TimeBasis) -> Vec<CreditV2> {
    let (Some(c), Some(observed_at)) = (&u.credits, Timestamp::from_epoch(u.fetched_at)) else {
        return Vec::new();
    };
    let currency = c
        .currency
        .as_deref()
        .map(str::to_ascii_uppercase)
        .filter(|s| s.len() == 3 && s.bytes().all(|b| b.is_ascii_uppercase()));
    let known = |d: Option<Decimal>| d.filter(|d| currency.is_some() && !d.is_negative());
    let quantities = match (known(c.used), known(c.cap)) {
        (Some(used), Some(cap)) => Quantities::of_limit(used, cap),
        (used, limit) => Quantities {
            used,
            limit,
            remaining: None,
        },
    };
    vec![CreditV2 {
        id: "extra_usage".to_string(),
        scope: "all".to_string(),
        unit: "money".to_string(),
        currency: currency.filter(|_| quantities.any()),
        quantities,
        unlimited: false,
        enabled: Some(c.enabled),
        exhausted: Some(c.out),
        expires_at: None,
        observed_at,
        time_basis: basis,
        source: source.to_string(),
    }]
}

/// v2 meters and balances projected back to the fixed two-window reading, for a consumer of the
/// older form. Only what that form can say: Claude's own meters, one observation time (the
/// oldest among them, so nothing looks newer than it is). `None`: no 5-hour or weekly number.
pub fn usage_from_v2(windows: &[WindowV2], credits: &[CreditV2], source: Source) -> Option<Usage> {
    let mut u = Usage::empty(0.0, source);
    let mut oldest: Option<Timestamp> = None;
    for w in windows.iter().filter(|w| w.unit == "percent") {
        let percent = w.quantities.used.map(Decimal::to_f64);
        let resets_at = w.resets_at.map(Timestamp::epoch);
        match (w.id.as_str(), w.scope.as_str()) {
            ("five_hour", "all") => {
                u.no_five_hour = w.state == MeterState::Inapplicable;
                (u.five_hour, u.five_hour_resets) = (percent, resets_at);
            }
            ("weekly", "all") => (u.weekly, u.weekly_resets) = (percent, resets_at),
            ("weekly", scope) => match scope.strip_prefix("model:") {
                Some(name) => u.scoped.push(ScopedLimit {
                    name: name.to_string(),
                    percent,
                    resets_at,
                }),
                None => continue,
            },
            _ => continue,
        }
        oldest = Some(oldest.map_or(w.observed_at, |t| t.min(w.observed_at)));
    }
    if u.five_hour.is_none() && u.weekly.is_none() {
        return None;
    }
    u.fetched_at = oldest?.epoch();
    u.credits = credits
        .iter()
        .find(|c| c.id == "extra_usage" && c.unit == "money")
        .map(|c| Credits {
            enabled: c.enabled.unwrap_or(false),
            used: c.quantities.used,
            cap: c.quantities.limit,
            currency: c.currency.clone(),
            out: c.exhausted.unwrap_or(false),
            spent_at: None,
        });
    Some(u)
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

/// An object's `{amount_minor, currency, exponent}`: a usable amount, and the currency the
/// object names.
struct Money {
    amount: Decimal,
    currency: Option<String>,
}

/// `{amount_minor, currency, exponent}` as whole units: `420` at exponent 2 is `4.20` (a
/// missing exponent is 2). `None` when there is no such object **or its amount is not usable**
/// (no number, or an exponent out of range): then the currency it names is not taken either,
/// as cl_audit's reader never did. Nothing is read as zero.
fn money(v: Option<&Value>) -> Option<Money> {
    let d = json::obj(v)?;
    let Some(Value::Number(minor)) = d.get("amount_minor") else {
        return None;
    };
    let exponent = json::num(d.get("exponent")).map_or(2, |x| x as i64);
    Some(Money {
        amount: Decimal::from_minor(minor, exponent)?,
        currency: json::string(d.get("currency")).map(str::to_string),
    })
}

/// `spend: {enabled, disabled_reason, used: {amount_minor, currency, exponent}, limit}` and
/// `extra_usage: {is_enabled, disabled_reason, spend_limit_reached}`.
pub fn credits(j: &Obj) -> Option<Credits> {
    let extra = json::obj(j.get("extra_usage"));
    let reached_cap = extra.and_then(|e| lenient_flag(e.get("spend_limit_reached"))) == Some(true);
    if let Some(s) = json::obj(j.get("spend")) {
        let used = money(s.get("used"));
        // the cap is `limit`, or `cap` where `limit` gave no usable amount
        let cap = money(s.get("limit")).or_else(|| money(s.get("cap")));
        let currency = used
            .as_ref()
            .and_then(|u| u.currency.clone())
            .or_else(|| cap.as_ref().and_then(|c| c.currency.clone()))
            .or_else(|| {
                extra
                    .and_then(|e| json::string(e.get("currency")))
                    .map(str::to_string)
            });
        return Some(Credits {
            enabled: lenient_flag(s.get("enabled")).unwrap_or(false),
            used: used.map(|u| u.amount),
            cap: cap.map(|c| c.amount),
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

/// The account's e-mail address in the profile reply: `account.email_address`, then
/// `account.email`, then the first one found anywhere (a key with "email" in its name whose
/// value is text with an `@`, in key order, then deeper). Swift searches in dictionary order,
/// which is not stable; the two keys the reply really uses go first so that the answer is.
pub fn email(reply: &Value) -> Option<String> {
    let account = json::obj(json::obj(Some(reply))?.get("account"));
    let named = |key: &str| {
        account
            .and_then(|a| json::string(a.get(key)))
            .filter(|s| s.contains('@'))
            .map(str::to_string)
    };
    named("email_address")
        .or_else(|| named("email"))
        .or_else(|| find_email(reply))
}

fn find_email(reply: &Value) -> Option<String> {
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
            d.values().find_map(find_email)
        }
        Value::Array(a) => a.iter().find_map(find_email),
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

/// The organisation's name (`organization.name`), trimmed; `None` when the reply names none or
/// an empty one. (cl_audit's `UsageReader.organizationName`.)
pub fn organization_name(reply: &Value) -> Option<String> {
    let name = json::string(json::obj(json::obj(Some(reply))?.get("organization"))?.get("name"))?;
    let t = name.trim();
    (!t.is_empty()).then(|| t.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn the_currency_is_taken_only_from_an_object_with_a_usable_amount() {
        let credits = |body: Value| {
            from_api(&body, 0.0, Source::Endpoint)
                .unwrap()
                .credits
                .unwrap()
        };
        // an amount that is no number, or an exponent out of range: neither the amount nor the
        // currency of that object (as cl_audit's reader had it)
        let c = credits(json!({
            "five_hour": {"utilization": 1.0},
            "spend": {
                "enabled": true,
                "used": {"amount_minor": "420", "currency": "EUR"},
                "limit": {"amount_minor": 5000, "currency": "EUR", "exponent": 99},
            },
        }));
        assert_eq!(c.used, None);
        assert_eq!(c.cap, None);
        assert_eq!(c.currency, None);
        // a usable amount beside an unusable one: the usable one's currency
        let c = credits(json!({
            "five_hour": {"utilization": 1.0},
            "spend": {"used": {"amount_minor": 420, "currency": "USD"},
                      "limit": {"currency": "GBP"}},
        }));
        assert_eq!(c.used.unwrap().to_string(), "4.20");
        assert_eq!(c.cap, None);
        assert_eq!(c.currency.as_deref(), Some("USD"));
        let c = credits(json!({
            "five_hour": {"utilization": 1.0},
            "spend": {"used": {"currency": "GBP"},
                      "limit": {"amount_minor": 5000, "currency": "USD"}},
        }));
        assert_eq!(c.used, None);
        assert_eq!(c.cap.unwrap().to_string(), "50.00");
        assert_eq!(c.currency.as_deref(), Some("USD"));
        // the unusable object's currency does not stand in for extra_usage's
        let c = credits(json!({
            "five_hour": {"utilization": 1.0},
            "spend": {"enabled": false, "limit": {"exponent": 2, "currency": "USD"}},
            "extra_usage": {"is_enabled": false, "decimal_places": 6, "used_credits": 0,
                            "monthly_limit": null, "currency": "EUR"},
        }));
        assert_eq!(c.used.unwrap().to_string(), "0.000000");
        assert_eq!(c.currency.as_deref(), Some("EUR"));
        // no currency from anywhere: none
        let c = credits(json!({
            "five_hour": {"utilization": 1.0},
            "spend": {"enabled": true, "used": {"currency": "USD"}, "limit": {"currency": "USD", "amount_minor": "x"}},
        }));
        assert_eq!(c.currency, None);
        assert_eq!((c.used, c.cap), (None, None));
        // a usable amount that names no currency has none (extra_usage's is the fallback)
        let c = credits(json!({
            "five_hour": {"utilization": 1.0},
            "spend": {"used": {"amount_minor": 100}, "limit": {"currency": "USD"}},
        }));
        assert_eq!(c.currency, None);
        assert_eq!(c.used.unwrap().to_string(), "1.00");
        // `cap` is used where `limit` has no amount
        let body = json!({
            "five_hour": {"utilization": 1.0},
            "spend": {"used": {"amount_minor": 420, "currency": "USD"}, "limit": {"currency": "USD"},
                      "cap": {"amount_minor": 5000}},
        });
        let c = from_api(&body, 0.0, Source::Endpoint)
            .unwrap()
            .credits
            .unwrap();
        assert_eq!(c.cap.unwrap().to_string(), "50.00");
    }

    fn answer(body: Value) -> Vec<Value> {
        vec![json!({"type": "control_response", "response":
            {"subtype": "success", "request_id": "u1", "response": body}})]
    }

    #[test]
    fn a_locked_reason_is_a_lock_only_when_it_says_something() {
        let lines = answer(json!({
            "rate_limits_available": true,
            "rate_limits": {
                "five_hour": {"utilization": 100, "locked_reason": ""},
                "seven_day": {"utilization": 100, "locked_reason": "weekly_limit"},
                "limits": [
                    {"kind": "session", "percent": 100, "locked_reason": null},
                    {"kind": "weekly_scoped", "percent": 100, "locked_reason": true,
                     "scope": {"model": {"display_name": "Sonnet 4.5"}}},
                ],
            },
        }));
        assert_eq!(
            claude_code_locked_windows(&lines, "u1"),
            vec![
                LockedWindow::new("weekly", "all", Some("weekly_limit".into())),
                LockedWindow::new("weekly", "model:sonnet-4-5", None),
            ]
        );
        assert_eq!(claude_code_limits_available(&lines, "u1"), Some(true));
        assert_eq!(claude_code_limits_available(&lines, "u2"), None);
        assert!(claude_code_locked_windows(&lines, "u2").is_empty());
        let none = answer(json!({"rate_limits_available": false, "rate_limits": null}));
        assert_eq!(claude_code_limits_available(&none, "u1"), Some(false));
        assert!(claude_code_said_no_limits(&none, "u1"));
    }

    #[test]
    fn an_events_fractions_become_percents_exactly() {
        let event = |info: Value| {
            from_rate_limit_event(
                &json!({"type": "rate_limit_event", "rate_limit_info": info}),
                9.0,
                Source::ClaudeCode,
            )
        };
        let e = event(
            json!({"status": "allowed", "rateLimitType": "seven_day", "unifiedWindows": {
                "seven_day": {"utilization": 0.07, "resetsAt": 1_800_259_200, "status": "allowed"},
                "five_hour": {"utilization": 1.05, "resetsAt": 1_800_007_200, "status": "rejected"},
            }}),
        )
        .unwrap();
        assert_eq!(e.usage.weekly, Some(7.0));
        assert_eq!(e.usage.weekly_resets, Some(1_800_259_200.0));
        assert_eq!(e.usage.five_hour, Some(105.0));
        assert_eq!(
            e.locked,
            vec![LockedWindow::new(
                "five_hour",
                "all",
                Some("five_hour_limit".into())
            )]
        );
        // an event that only has the top level is about the window it names
        let e = event(json!({"status": "allowed", "rateLimitType": "five_hour",
                             "utilization": 0.5, "resetsAt": 1_800_007_200}))
        .unwrap();
        assert_eq!((e.usage.five_hour, e.usage.weekly), (Some(50.0), None));
        assert!(event(json!({"status": "allowed"})).is_none());
        assert!(
            from_rate_limit_event(&json!({"type": "result"}), 9.0, Source::ClaudeCode).is_none()
        );
    }

    #[test]
    fn a_reading_goes_to_the_v2_meters_and_back() {
        let lines = answer(json!({
            "rate_limits": {
                "five_hour": null,
                "seven_day": {"utilization": 130.5, "resets_at": "2027-01-18T08:00:00Z",
                              "locked_reason": "a sentence nobody listed"},
                "limits": [{"kind": "session"}],
                "model_scoped": [{"display_name": "Opus", "utilization": 12,
                                  "resets_at": "2027-01-18T08:00:00Z"}],
                "spend": {"enabled": true, "used": {"amount_minor": 420, "currency": "usd"},
                          "limit": {"amount_minor": 5000, "currency": "usd"}},
            },
        }));
        let u = from_claude_code(&lines, "u1", 1_800_000_000.0, Source::ClaudeCode).unwrap();
        let locked = claude_code_locked_windows(&lines, "u1");
        let windows = windows_v2(&u, &locked, "claude_code", TimeBasis::Capture);
        let shown: Vec<_> = windows
            .iter()
            .map(|w| (w.id.as_str(), w.scope.as_str(), w.state))
            .collect();
        assert_eq!(
            shown,
            [
                ("five_hour", "all", MeterState::Idle),
                ("weekly", "all", MeterState::Active),
                ("weekly", "model:opus", MeterState::Active),
            ]
        );
        let cadences: Vec<_> = windows.iter().map(|w| w.cadence.clone()).collect();
        let week = Cadence::Fixed { seconds: 604_800 };
        assert_eq!(
            cadences,
            [Cadence::Fixed { seconds: 18_000 }, week.clone(), week]
        );
        // past the limit: the use is kept, and nothing is left
        let q = windows[1].quantities;
        assert_eq!(q.used.unwrap().to_string(), "130.5");
        assert_eq!(q.remaining.unwrap().to_string(), "0");
        // a refusal's own words are not passed on
        assert_eq!(windows[1].refusal, Some(Refusal::Other));
        let credits = credits_v2(&u, "claude_code", TimeBasis::Capture);
        assert_eq!(
            credits[0].quantities.remaining.unwrap().to_string(),
            "45.80"
        );
        assert_eq!(credits[0].currency.as_deref(), Some("USD"));

        let back = usage_from_v2(&windows, &credits, Source::ClaudeCode).unwrap();
        assert_eq!(back.five_hour, u.five_hour);
        assert_eq!(back.weekly, u.weekly);
        assert_eq!(back.weekly_resets, u.weekly_resets);
        assert_eq!(back.fetched_at, u.fetched_at);
        assert_eq!(back.five_hour_window().state, WindowState::IdleUnstarted);
        assert_eq!(back.scoped[0].name, "opus");
        assert_eq!(back.credits.unwrap().used, u.credits.unwrap().used);
    }

    #[test]
    fn a_plan_without_a_five_hour_limit_says_so_and_an_unsaid_window_stays_unsaid() {
        let mut u = Usage::empty(1_800_000_000.0, Source::Endpoint);
        u.weekly = Some(3.0);
        let ids = |u: &Usage| -> Vec<(String, MeterState)> {
            windows_v2(u, &[], "subscription_api", TimeBasis::Source)
                .into_iter()
                .map(|w| (w.id, w.state))
                .collect()
        };
        assert_eq!(ids(&u), [("weekly".to_string(), MeterState::Active)]);
        u.no_five_hour = true;
        assert_eq!(
            ids(&u)[0],
            ("five_hour".to_string(), MeterState::Inapplicable)
        );
    }

    #[test]
    fn email_prefers_the_accounts_own_address() {
        let reply = json!({
            "a_contact": {"email": "other@example.com"},
            "account": {"email": "second@example.com", "email_address": "ann@example.com"},
        });
        assert_eq!(email(&reply).as_deref(), Some("ann@example.com"));
        let reply = json!({
            "a_contact": {"email": "other@example.com"},
            "account": {"email": "second@example.com"},
        });
        assert_eq!(email(&reply).as_deref(), Some("second@example.com"));
        // no `@`: not an address, so the search goes on
        let reply =
            json!({"account": {"email_address": "none"}, "z": {"email": "last@example.com"}});
        assert_eq!(email(&reply).as_deref(), Some("last@example.com"));
        assert_eq!(email(&json!({"account": {}})), None);
    }

    #[test]
    fn claude_code_output_skips_lines_that_are_not_json() {
        let ok = r#"{"type":"control_response","response":{"request_id":"u1","subtype":"success","response":{"rate_limits":{"seven_day":{"utilization":12.5,"resets_at":"2027-01-20T00:00:00Z"}}}}}"#;
        let output = format!("starting up\n\n{{\"type\":\"system\"}}\n{ok}\n{{\"half\":");
        let u = from_claude_code_output(&output, "u1", 5.0, Source::ClaudeCode).unwrap();
        assert_eq!(u.weekly, Some(12.5));
        assert_eq!(u.fetched_at, 5.0);
        assert_eq!(u.source, Source::ClaudeCode);
        assert!(from_claude_code_output(&output, "other", 5.0, Source::StatusLine).is_none());
        let none = r#"{"type":"control_response","response":{"request_id":"u2","subtype":"success","response":{"rate_limits":null}}}"#;
        assert!(claude_code_output_said_no_limits(
            &format!("noise\n{none}"),
            "u2"
        ));
        assert!(!claude_code_output_said_no_limits(&output, "u2"));
    }
}
