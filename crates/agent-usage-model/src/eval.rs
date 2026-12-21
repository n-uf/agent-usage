//! The one boundary: `eval(op, input) -> output`, JSON in and JSON out.
//!
//! Every operation of the contract (`contract/README.md`, "Operations") is a name and an input
//! object, answered with an output value of the contract's shape. This is a thin layer over
//! the typed APIs of the other modules: it reads the input, calls them and writes the result.
//! It is what the C ABI and the WASM build expose, and what the contract tests drive.
//!
//! Money in the output is a JSON number (the contract's "whole units") and, beside it, the
//! exact decimal as text (`usedDecimal`, `capDecimal`) for callers that must not use floats.

use crate::headline::{self, Ages};
use crate::identity::{self, AccountIdentity, ProfileSeat, SeatMatch};
use crate::json::{self, epoch, num, Obj};
use crate::limits::{self, FullMode, LimitKind, RefusedOn};
use crate::model::{Credits, ScopedLimit, Seat, Usage};
use crate::pace::{self, LimitSnapshot, PaceMark};
use crate::plan::{PlanFacts, PlanSize};
use crate::reader::{Belongs, Clue, Event, Failure, ReaderMachine, SignInRead, Timing};
use crate::record::StatusRecord;
use crate::status::{self, ClaudeStatus};
use crate::time::{Epoch, CONTRACT_NOW, DISTANT_PAST};
use crate::usage;
use serde_json::{json, Value};
use std::fmt;

/// Why an operation could not be answered.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Error {
    /// No such operation.
    UnknownOp(String),
    /// The input is not what the operation takes (a word it does not know, a script step that
    /// goes back in time...). Never silently defaulted.
    BadInput(String),
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Error::UnknownOp(op) => write!(f, "unknown operation \"{op}\""),
            Error::BadInput(why) => write!(f, "bad input: {why}"),
        }
    }
}

impl std::error::Error for Error {}

/// Every operation `eval` answers.
pub const OPS: [&str; 22] = [
    "usage.parse",
    "usage.claude_code",
    "profile.parse",
    "plan.size",
    "seat.key",
    "seat.compare",
    "seat.group",
    "reader.belongs",
    "reader.script",
    "limit.current",
    "limit.full",
    "limit.blocker",
    "limit.has_five_hour",
    "age.thresholds",
    "record.decode",
    "record.shown",
    "credits.old",
    "pace.compute",
    "pace.holds",
    "claude_status.parse",
    "claude_status.backoff",
    "claude_status.service_side",
];

/// Run one operation of the contract.
///
/// `op` is the operation's name (see [`OPS`]); `input` its input object. Times are seconds
/// since 1970; where an operation needs a clock and the input names none, it is
/// 1800000000 (2027-01-15T08:00:00Z).
pub fn eval(op: &str, input: &Value) -> Result<Value, Error> {
    let empty = Obj::new();
    let i = input.as_object().unwrap_or(&empty);
    match op {
        "usage.parse" => Ok(op_usage_parse(i)),
        "usage.claude_code" => Ok(op_usage_claude_code(i)),
        "profile.parse" => Ok(op_profile_parse(i)),
        "plan.size" => Ok(op_plan_size(i)),
        "seat.key" => Ok(Value::from(identity::seat_key(
            json::string(i.get("account")).unwrap_or(""),
            json::string(i.get("organization")),
        ))),
        "seat.compare" => Ok(op_seat_compare(i)),
        "seat.group" => Ok(op_seat_group(i)),
        "reader.belongs" => Ok(op_reader_belongs(i)),
        "reader.script" => op_reader_script(i),
        "limit.current" => Ok(op_limit_current(i)),
        "limit.full" => op_limit_full(i),
        "limit.blocker" => Ok(op_limit_blocker(i)),
        "limit.has_five_hour" => op_limit_has_five_hour(i),
        "age.thresholds" => Ok(op_age_thresholds(i)),
        "record.decode" => Ok(op_record_decode(i)),
        "record.shown" => Ok(op_record_shown(i)),
        "credits.old" => Ok(op_credits_old(i)),
        "pace.compute" => op_pace_compute(i),
        "pace.holds" => Ok(op_pace_holds(i)),
        "claude_status.parse" => Ok(op_claude_status_parse(i)),
        "claude_status.backoff" => Ok(
            json!({ "seconds": status::poll_backoff(num(i.get("failures")).map_or(0, |x| x as i64)) }),
        ),
        "claude_status.service_side" => Ok(
            json!({ "serviceSide": status::service_side(json::string(i.get("state")).unwrap_or("")) }),
        ),
        other => Err(Error::UnknownOp(other.to_string())),
    }
}

// -- reading the input ---------------------------------------------------------------------

/// A case's raw JSON: `key` holds a JSON value, or `keyText` holds the bytes as a string (for
/// something that is not JSON, which reads as `null`). `None`: neither is there.
fn body(i: &Obj, key: &str) -> Option<Value> {
    if let Some(Value::String(t)) = i.get(&format!("{key}Text")) {
        return Some(serde_json::from_str(t).unwrap_or(Value::Null));
    }
    i.get(key).cloned()
}

fn seat_of(v: Option<&Value>) -> Option<Seat> {
    let d = json::obj(v)?;
    let account = json::string(d.get("account"))?;
    Some(Seat::claude(
        account,
        json::string(d.get("organization")).map(str::to_string),
        json::string(d.get("email")).map(str::to_string),
    ))
}

fn identity_of(v: Option<&Value>) -> AccountIdentity {
    let empty = Obj::new();
    let d = json::obj(v).unwrap_or(&empty);
    let s = |k: &str| json::string(d.get(k)).map(str::to_string);
    AccountIdentity {
        account: s("account"),
        email: s("email"),
        organization: s("organization"),
        organization_name: s("organizationName"),
    }
}

/// A plain number as a time (no milliseconds, no text): what the cases' `now`, `readAt`... are.
fn time_of(v: Option<&Value>) -> Option<Epoch> {
    num(v)
}

fn now_of(i: &Obj) -> Epoch {
    time_of(i.get("now")).unwrap_or(CONTRACT_NOW)
}

/// A profile's read interval in minutes as the app keeps it: 1 to 60.
fn poll_minutes(i: &Obj) -> i64 {
    num(i.get("pollMinutes")).map_or(5.0, |x| x.clamp(1.0, 60.0)) as i64
}

fn word<'a>(v: Option<&'a Value>, allowed: &[&str], what: &str) -> Result<Option<&'a str>, Error> {
    match json::string(v) {
        None => Ok(None),
        Some(w) if allowed.contains(&w) => Ok(Some(w)),
        Some(w) => Err(Error::BadInput(format!(
            "{what}: unknown word \"{w}\" (one of {})",
            allowed.join(", ")
        ))),
    }
}

// -- writing the output ----------------------------------------------------------------------

fn scoped_json(l: &ScopedLimit) -> Value {
    json!({ "name": l.name, "percent": json::opt(l.percent.filter(|x| x.is_finite())), "resetsAt": epoch(l.resets_at) })
}

fn credits_json(c: Option<&Credits>) -> Value {
    let Some(c) = c else { return Value::Null };
    json!({
        "enabled": c.enabled,
        "used": json::opt(c.used.map(|d| d.to_f64())),
        "cap": json::opt(c.cap.map(|d| d.to_f64())),
        "usedDecimal": json::opt(c.used.map(|d| d.to_string())),
        "capDecimal": json::opt(c.cap.map(|d| d.to_string())),
        "currency": json::opt(c.currency.clone()),
        "out": c.out,
    })
}

fn usage_json(u: Option<&Usage>) -> Value {
    let Some(u) = u else { return Value::Null };
    json!({
        "fiveHour": json::opt(u.five_hour),
        "fiveHourResetsAt": epoch(u.five_hour_resets),
        "weekly": json::opt(u.weekly),
        "weeklyResetsAt": epoch(u.weekly_resets),
        "noFiveHour": u.no_five_hour,
        "scoped": u.scoped.iter().map(scoped_json).collect::<Vec<_>>(),
        "credits": credits_json(u.credits.as_ref()),
    })
}

// -- the operations ----------------------------------------------------------------------------

fn op_usage_parse(i: &Obj) -> Value {
    let Some(b) = body(i, "body") else {
        return Value::Null;
    };
    usage_json(usage::from_api(&b, CONTRACT_NOW, "contract").as_ref())
}

fn op_usage_claude_code(i: &Obj) -> Value {
    let id = json::string(i.get("requestId")).unwrap_or("u1");
    let lines: Vec<Value> = match i.get("lines") {
        Some(Value::Array(a)) => a.clone(),
        _ => Vec::new(),
    };
    json!({
        "usage": usage_json(usage::from_claude_code(&lines, id, CONTRACT_NOW, "contract").as_ref()),
        "saidNoLimits": usage::claude_code_said_no_limits(&lines, id),
    })
}

fn op_profile_parse(i: &Obj) -> Value {
    let Some(b) = body(i, "body") else {
        return Value::Null;
    };
    let plan = PlanFacts::parse(&b).map_or(Value::Null, |f| {
        let verdict = f.verdict().as_str();
        json!({
            "orgType": json::opt(f.org_type),
            "tier": json::opt(f.tier),
            "billing": json::opt(f.billing),
            "status": json::opt(f.status),
            "subscriptionCreatedAt": epoch(f.subscription_created_at),
            "hasMax": json::opt(f.has_max),
            "hasPro": json::opt(f.has_pro),
            "verdict": verdict,
        })
    });
    json!({
        "plan": plan,
        "accountId": json::opt(usage::account_id(&b)),
        "organizationId": json::opt(usage::organization_id(&b)),
        "email": json::opt(usage::email(&b)),
    })
}

fn op_plan_size(i: &Obj) -> Value {
    let s = |k: &str| json::string(i.get(k)).map(str::to_string);
    let p = PlanSize {
        name: s("name"),
        organization_type: s("organizationType"),
        organization_tier: s("organizationTier"),
        user_tier: s("userTier"),
    };
    json!({ "weeklyMultiple": json::opt(p.weekly_multiple()), "isTeam": p.is_team(), "isShown": p.is_shown() })
}

fn op_seat_compare(i: &Obj) -> Value {
    let (a, b) = (identity_of(i.get("a")), identity_of(i.get("b")));
    let c: SeatMatch = a.compare(&b);
    json!({ "compare": c.as_str(), "sameAccount": a.same_account(&b) })
}

fn op_seat_group(i: &Obj) -> Value {
    let profiles: Vec<ProfileSeat> = match i.get("profiles") {
        Some(Value::Array(a)) => a
            .iter()
            .filter_map(Value::as_object)
            .map(|p| ProfileSeat {
                id: json::string(p.get("id")).unwrap_or("").to_string(),
                name: json::string(p.get("name")).unwrap_or("").to_string(),
                seat: seat_of(p.get("seat")),
            })
            .collect(),
        _ => Vec::new(),
    };
    let groups = identity::group_by_seat(&profiles);
    json!({
        "accounts": groups.iter().map(|g| json!({ "key": g.key, "profiles": g.profiles })).collect::<Vec<_>>(),
        "count": groups.len(),
    })
}

fn op_reader_belongs(i: &Obj) -> Value {
    let m = ReaderMachine::new(
        Timing::new(300.0, "endpoint"),
        seat_of(i.get("linked")),
        CONTRACT_NOW,
    );
    let empty = Obj::new();
    let c = json::obj(i.get("clue")).unwrap_or(&empty);
    let b: Belongs = if c.contains_key("address") || c.contains_key("expected") {
        m.belongs(
            &Clue::Address(json::string(c.get("address")).map(str::to_string)),
            json::string(c.get("expected")),
        )
    } else {
        m.belongs(&Clue::Seat(seat_of(c.get("seat"))), None)
    };
    Value::from(b.as_str())
}

/// The reader as a state machine, driven by a script of events. The script has one clock that
/// only moves forward: a step's `at` is seconds after the start (a step with none is at the
/// time of the step before, the first at the start), and an answer's `asked` (usage,
/// usage_failed, lookup; default `at`) is when its question was asked, never later than `at`.
/// A snapshot's `nextTryAfterSeconds` and `nextLookupAfterSeconds` count from the last step's
/// time.
fn op_reader_script(i: &Obj) -> Result<Value, Error> {
    let t0 = CONTRACT_NOW;
    let mut m = ReaderMachine::new(
        Timing::new(num(i.get("pollSeconds")).unwrap_or(300.0), "endpoint"),
        seat_of(i.get("linked")),
        t0,
    );
    let mut clock = t0;
    let mut observed: Vec<Value> = Vec::new();
    let snapshot = |m: &ReaderMachine, clock: Epoch| -> Value {
        let after = |t: Epoch| {
            if t == DISTANT_PAST {
                Value::Null
            } else {
                Value::from(t - clock)
            }
        };
        json!({
            "state": m.state.kind(),
            "failing": m.failing(),
            "inFlight": m.in_flight,
            "backoffSeconds": m.backoff,
            "nextTryAfterSeconds": after(m.next_fetch),
            "nextLookupAfterSeconds": after(m.next_lookup),
            "weekly": json::opt(m.usage.as_ref().and_then(|u| u.weekly)),
            "fiveHour": json::opt(m.usage.as_ref().and_then(|u| u.five_hour)),
            "held": m.held.is_some(),
            "unconfirmed": m.unconfirmed,
            "numbersOwner": json::opt(m.numbers_owner.clone()),
            "numbersAccount": json::opt(m.numbers_account.clone()),
            "numbersOrganization": json::opt(m.numbers_organization.clone()),
            "loginEmail": json::opt(m.login_email.clone()),
        })
    };
    let steps: Vec<&Obj> = match i.get("steps") {
        Some(Value::Array(a)) => a.iter().filter_map(Value::as_object).collect(),
        _ => Vec::new(),
    };
    for s in steps {
        let event_name = json::string(s.get("event")).unwrap_or("");
        let at = num(s.get("at")).map_or(clock, |x| t0 + x);
        if at < clock {
            return Err(Error::BadInput(format!(
                "reader.script: step {event_name} is at {} s, before the step before ({} s): time only moves forward",
                at - t0,
                clock - t0
            )));
        }
        clock = clock.max(at);
        let asked = num(s.get("asked")).map_or(at, |x| t0 + x);
        if asked > at {
            return Err(Error::BadInput(format!(
                "reader.script: step {event_name} was asked at {} s, after its answer at {} s",
                asked - t0,
                at - t0
            )));
        }
        let text = |k: &str| json::string(s.get(k)).map(str::to_string);
        let key = || text("key").unwrap_or_else(|| "k1".to_string());
        let generation = m.generation;
        match event_name {
            "tick" => {
                m.handle(Event::Tick {
                    now: at,
                    status_line: None,
                    folder_there: true,
                });
            }
            "sign_in" => {
                let expires = at + num(s.get("expiresInSeconds")).unwrap_or(8.0 * 3600.0);
                m.handle(Event::SignInRead {
                    read: SignInRead::Token {
                        key: key(),
                        expires_at: Some(expires),
                        plan: text("plan"),
                    },
                    generation,
                    now: at,
                });
            }
            "lookup" => {
                m.handle(Event::LookupAnswer {
                    email: text("email"),
                    key: key(),
                    asked,
                    generation,
                    expected: text("expected"),
                    now: at,
                    account: text("account"),
                    organization: text("organization"),
                });
            }
            "lookup_failed" => {
                m.handle(Event::LookupFailed { now: at });
            }
            "usage" => {
                let (five, week) = (num(s.get("fiveHour")), num(s.get("weekly")));
                let mut u = Usage::empty(at, "endpoint");
                u.five_hour = five;
                u.five_hour_resets = five.map(|_| at + 3600.0);
                u.weekly = week;
                u.weekly_resets = week.map(|_| at + 86400.0);
                m.handle(Event::UsageAnswer {
                    usage: Some(u),
                    key: text("key"),
                    asked,
                    generation,
                    now: at,
                });
            }
            "usage_failed" => {
                let failure = match json::string(s.get("failure")).unwrap_or("") {
                    "rate_limited" => Failure::RateLimited,
                    "sign_in_rejected" => Failure::SignInRejected,
                    "unexpected_reply" => Failure::UnexpectedReply,
                    "claude_code_no_numbers" => Failure::Network("Claude Code gave no numbers".to_string()),
                    w if w.starts_with("http:") && w[5..].parse::<i64>().is_ok() => Failure::Http(w[5..].parse().unwrap_or(0)),
                    w if w.starts_with("network:") => Failure::Network(w[8..].to_string()),
                    w => {
                        return Err(Error::BadInput(format!(
                            "reader.script: unknown failure \"{w}\" (rate_limited, sign_in_rejected, unexpected_reply, claude_code_no_numbers, http:<n>, network:<text>)"
                        )))
                    }
                };
                m.handle(Event::UsageFailed {
                    failure,
                    asked,
                    generation,
                    now: at,
                    key: None,
                });
            }
            "folder_signed_in" => {
                m.handle(Event::FolderLooked {
                    changed: true,
                    seen: seat_of(s.get("seat")),
                    now: at,
                });
            }
            other => {
                return Err(Error::BadInput(format!(
                    "reader.script: unknown event {other}"
                )))
            }
        }
        if json::flag(s.get("observe")) == Some(true) {
            observed.push(snapshot(&m, clock));
        }
    }
    Ok(json!({ "final": snapshot(&m, clock), "observed": observed }))
}

fn op_limit_current(i: &Obj) -> Value {
    let (p, r) = limits::current(num(i.get("percent")), time_of(i.get("resetsAt")), now_of(i));
    json!({ "percent": json::opt(p), "resetsAt": epoch(r) })
}

fn op_limit_full(i: &Obj) -> Result<Value, Error> {
    let mode = match word(i.get("mode"), &["acts", "display"], "limit.full mode")? {
        Some("display") => FullMode::Display,
        _ => FullMode::Acts {
            fresh_for: num(i.get("freshForSeconds")).unwrap_or(360.0),
        },
    };
    let p = num(i.get("percent"));
    Ok(json!({
        "full": limits::full(p, time_of(i.get("resetsAt")), time_of(i.get("readAt")), mode, now_of(i)),
        "rounded100": limits::is_full(p),
    }))
}

fn op_limit_blocker(i: &Obj) -> Value {
    let b = limits::blocker(
        num(i.get("fiveHour")),
        time_of(i.get("fiveHourResetsAt")),
        num(i.get("weekly")),
        time_of(i.get("weeklyResetsAt")),
        now_of(i),
    );
    let name = |k: Option<LimitKind>| k.map_or(Value::Null, |k| Value::from(k.as_str()));
    json!({
        "kind": name(b.map(|b| b.kind)),
        "resetsAt": epoch(b.and_then(|b| b.resets)),
        "alsoFull": name(b.and_then(|b| b.also_full)),
    })
}

fn op_limit_has_five_hour(i: &Obj) -> Result<Value, Error> {
    let refused = match word(
        i.get("refusedOn"),
        &["five_hour", "week", "unknown"],
        "limit.has_five_hour refusedOn",
    )? {
        Some("five_hour") => Some(RefusedOn::FiveHour),
        Some("week") => Some(RefusedOn::Week),
        Some("unknown") => Some(RefusedOn::Unknown),
        _ => None,
    };
    Ok(
        json!({ "hasFiveHour": limits::has_five_hour(num(i.get("fiveHour")), num(i.get("weekly")), refused, None) }),
    )
}

fn op_age_thresholds(i: &Obj) -> Value {
    let p = poll_minutes(i);
    json!({ "freshForSeconds": limits::fresh_for_seconds(p), "greyAfterSeconds": limits::grey_after_seconds(p) })
}

/// A record as a flat result (the fields a reader of the file uses).
fn record_json(r: &StatusRecord) -> Value {
    json!({
        "state": r.state,
        "fiveHour": json::opt(r.five_hour),
        "fiveHourResetsAt": epoch(r.five_hour_resets),
        "weekly": json::opt(r.weekly),
        "weeklyResetsAt": epoch(r.weekly_resets),
        "updatedAt": epoch(r.updated_at),
        "plan": json::opt(r.plan.clone()),
        "noFiveHour": json::opt(r.no_five_hour),
        "noPlanSince": epoch(r.no_plan_since),
        "scoped": r.scoped.as_deref().unwrap_or(&[]).iter().map(scoped_json).collect::<Vec<_>>(),
        "credits": credits_json(r.credits.as_ref()),
        "numbersOwner": json::opt(r.numbers_owner.clone()),
        "numbersAccount": json::opt(r.numbers_account.clone()),
        "numbersOrganization": json::opt(r.numbers_organization.clone()),
        "ownerUnconfirmed": json::opt(r.owner_unconfirmed),
        "nextTry": epoch(r.next_try),
        "source": json::opt(r.source.clone()),
    })
}

fn op_record_decode(i: &Obj) -> Value {
    body(i, "file")
        .and_then(|f| StatusRecord::decode(&f, CONTRACT_NOW))
        .map_or(Value::Null, |r| record_json(&r))
}

/// What a reader that draws the headline may show of the file now: the record as it is now (a
/// limit past its reset has no number; an expired or absent sign-in, or no plan, shows none),
/// then the headline's answer for the profile's read interval.
fn op_record_shown(i: &Obj) -> Value {
    let now = now_of(i);
    let Some(decoded) = body(i, "file").and_then(|f| StatusRecord::decode(&f, now)) else {
        return Value::Null;
    };
    let ages = Ages::of_poll_minutes(poll_minutes(i));
    let raw = decoded.current(now);
    let answer = raw.headline(now, &ages);
    let s = raw.shown(&answer, true, now);
    let mut out = record_json(&s);
    // the tier's read time: the numbers' own, which exist only with a number and a time
    let read_at = raw
        .usage("contract")
        .map(|u| u.fetched_at)
        .filter(|_| answer.read_time());
    let tier = headline::tier(&answer, read_at, now, &ages);
    if let Value::Object(m) = &mut out {
        m.insert("age".into(), Value::from(answer.age.as_str()));
        m.insert("numbersShown".into(), Value::from(answer.numbers(true)));
        m.insert("acts".into(), Value::from(answer.acts()));
        m.insert("grey".into(), Value::from(tier == headline::Tier::Stale));
    }
    out
}

fn op_credits_old(i: &Obj) -> Value {
    let mut r = StatusRecord::new("ok");
    r.credits = Some(Credits {
        enabled: true,
        used: crate::decimal::Decimal::new(1, 0),
        cap: None,
        currency: Some("USD".into()),
        out: false,
        spent_at: None,
    });
    r.credits_at = time_of(i.get("creditsAt"));
    json!({ "old": r.credits_old(poll_minutes(i), now_of(i)) })
}

fn snapshots(v: Option<&Value>) -> Vec<LimitSnapshot> {
    let Some(Value::Array(a)) = v else {
        return Vec::new();
    };
    a.iter()
        .filter_map(Value::as_object)
        .map(|s| LimitSnapshot {
            at: time_of(s.get("at")).unwrap_or(CONTRACT_NOW),
            five: num(s.get("five")),
            five_resets: time_of(s.get("fiveResetsAt")),
            week: num(s.get("week")),
            week_resets: time_of(s.get("weekResetsAt")),
            who: json::string(s.get("who")).map(str::to_string),
        })
        .collect()
}

fn op_pace_compute(i: &Obj) -> Result<Value, Error> {
    let kind = match word(i.get("limit"), &["five_hour", "week"], "pace.compute limit")? {
        Some("five_hour") => LimitKind::FiveHour,
        _ => LimitKind::Week,
    };
    let Some(p) = pace::pace(&snapshots(i.get("snapshots")), kind, now_of(i)) else {
        return Ok(Value::Null);
    };
    Ok(json!({
        "percentNow": p.percent_now,
        "perHour": p.per_hour,
        "points": p.points,
        "spanSeconds": p.span,
        "projectedAtReset": p.projected_at_reset,
        "resetsAt": p.resets,
        "reachesAt": epoch(p.reaches_at),
    }))
}

fn op_pace_holds(i: &Obj) -> Value {
    let m = PaceMark {
        projected: num(i.get("projected")).unwrap_or(0.0),
        reaches: time_of(i.get("reachesAt")),
        resets: time_of(i.get("resetsAt")),
    };
    json!({ "holds": m.holds(num(i.get("percent")), time_of(i.get("limitResetsAt")), now_of(i)), "over": m.over() })
}

fn op_claude_status_parse(i: &Obj) -> Value {
    let fetched = now_of(i);
    let Some(s) = body(i, "feed").and_then(|f| ClaudeStatus::parse(&f, fetched)) else {
        return Value::Null;
    };
    let at = time_of(i.get("at")).unwrap_or(fetched);
    let incident = s.incident.as_ref().map_or(
        Value::Null,
        |x| json!({ "name": x.name, "status": x.status, "startedAt": epoch(x.started_at) }),
    );
    // (cl_audit's own sentences are not pinned: only whether there is one)
    json!({
        "overall": s.overall.as_str(),
        "overallText": json::opt(s.overall_text.clone()),
        "claudeCode": s.claude_code.as_str(),
        "claudeAI": s.claude_ai.as_str(),
        "api": s.api.as_str(),
        "incident": incident,
        "hasProblem": s.has_problem(),
        "isOutage": s.is_outage(),
        "stale": s.is_stale(at),
        "hasProblemText": s.readers_problem(at).is_some(),
        "hasFailureReason": s.failure_reason(at).is_some(),
    })
}
