//! The exchange contract, version 2 (`contract/v2/`): what a writer publishes about one seat
//! and product, and how a reader picks among several writers.
//!
//! - [`RecordV2`]: meters ([`WindowV2`]), balances ([`CreditV2`]) and the latest check per
//!   source ([`CheckV2`]). Every member is on an allow-list; quantities are exact decimal text.
//! - [`seat`]: the opaque key a record is filed under.
//! - [`select::select_peek`]: the selection, a pure function of the records, the seat, the
//!   product, the time and the caller's maximum age. The order of the records never matters.
//! - [`verdict`]: what each selected meter means: its level, its pace, and what stops the seat.
//! - [`pool`]: adding up products that share an allowance, once.
//!
//! Reading is lenient per entry and strict per record: an entry that is not usable is left out
//! and its neighbours stay, while a record of another version, or one that does not say whose it
//! is, is refused whole. Writing is strict throughout ([`RecordV2::validate`]).

pub mod pool;
pub mod seat;
pub mod select;
pub mod timestamp;
pub mod verdict;

pub use crate::claude::oauth_account::{
    bracket_verify_claude, bracket_verify_claude_among, parse_claude_oauth_account,
};
pub use pool::{combine_pools, PoolCoverage, PoolTotals};
pub use seat::{
    local_seat_key, named_seat_key, seat_key, seat_key_verified, SeatKey, SeatKeyError, SeatKind,
};
pub use select::{
    select_peek, select_peek_from, throttle_until, Conflict, Freshness, Origin, PeekInput,
    PeekResultV1, RefreshDisposition, SnapshotV1, WindowView,
};
pub use timestamp::Timestamp;
pub use verdict::{BlockReason, Blocker, Level, Verdict, WindowPace};

use crate::decimal::Decimal;
use crate::json::{self, Obj};
use serde_json::{json, Map, Value};
use std::fmt;

/// The record format this build writes, and the newest it reads.
pub const SCHEMA_VERSION: i64 = 2;
/// The result format of [`select::select_peek`].
pub const RESULT_VERSION: i64 = 1;
/// The largest record read or written (bytes).
pub const MAX_RECORD_BYTES: usize = 256 * 1024;
/// How far ahead of the reader's clock another writer's may be (seconds).
pub const CLOCK_SKEW_SECS: i64 = 5;

/// Why a record was refused. The words name the member, never its value.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum RecordError {
    /// Not a JSON object.
    NotARecord,
    /// `schemaVersion` is missing, or an older format than 2.
    UnsupportedVersion,
    /// A newer format: never read, never overwritten.
    NewerVersion,
    /// A member that is missing or not what the contract says.
    Bad(&'static str),
}

impl fmt::Display for RecordError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            RecordError::NotARecord => f.write_str("not a record"),
            RecordError::UnsupportedVersion => f.write_str("unsupported schemaVersion"),
            RecordError::NewerVersion => f.write_str("newer schemaVersion"),
            RecordError::Bad(what) => write!(f, "bad {what}"),
        }
    }
}

impl std::error::Error for RecordError {}

// -- words -----------------------------------------------------------------------------------

/// Makes a fieldless enum with its wire words.
macro_rules! words {
    ($(#[$meta:meta])* $name:ident { $($(#[$vmeta:meta])* $variant:ident = $word:literal),+ $(,)? }) => {
        $(#[$meta])*
        #[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
        pub enum $name { $($(#[$vmeta])* $variant),+ }

        impl $name {
            /// The word on the wire.
            pub fn as_str(self) -> &'static str {
                match self { $($name::$variant => $word),+ }
            }

            /// The value a wire word names.
            pub fn from_word(word: &str) -> Option<$name> {
                match word { $($word => Some($name::$variant),)+ _ => None }
            }
        }
    };
}
pub(crate) use words;

words! {
    /// What an observation's time says.
    TimeBasis {
        /// The producer dated the measurement.
        Source = "source",
        /// Only the time it was received is known.
        Capture = "capture",
    }
}

words! {
    /// How a meter stands.
    MeterState {
        Active = "active",
        /// The plan has it and nothing was used since the last reset, so no period runs.
        Idle = "idle",
        /// The source says this plan has no such meter.
        Inapplicable = "inapplicable",
    }
}

words! {
    /// What asking a source came to. The order is the order in which two results of the same
    /// moment are preferred: a failure says more than a success.
    CheckOutcome {
        /// The provider asked to be left alone for a while.
        Busy = "busy",
        /// This user's machine or settings refused access. Local: never shared.
        AccessDenied = "access_denied",
        /// No sign-in on this machine. Local: never shared.
        NoSignIn = "no_sign_in",
        /// The account has no plan with limits.
        NoPlan = "no_plan",
        InvalidResponse = "invalid_response",
        Offline = "offline",
        /// This build or account type has no such source.
        Unsupported = "unsupported",
        /// The source could not be used: missing, crashed, timed out.
        Unavailable = "unavailable",
        /// A well-formed answer with no measurement in it.
        Empty = "empty",
        InProgress = "in_progress",
        Ok = "ok",
    }
}

impl CheckOutcome {
    /// The outcome is about one user's own access, so it is no statement about the seat and
    /// stays out of the exchange.
    pub fn is_local(self) -> bool {
        matches!(self, CheckOutcome::AccessDenied | CheckOutcome::NoSignIn)
    }
}

words! {
    /// How far a busy answer reaches.
    ThrottleScope {
        /// The source that was asked.
        Source = "source",
        /// The whole shared allowance, whichever source asks.
        QuotaDomain = "quota_domain",
    }
}

words! {
    /// What is known about a common allowance.
    PoolBasis {
        /// The provider identifies the pool.
        Verified = "verified",
        /// The products may overlap; nothing proves it.
        Suspected = "suspected",
    }
}

words! {
    /// How the writer knew whose a record's measurements are. The order is by how much it says,
    /// and a record that does not say (`None`) comes before both. It is the writer's own word: no
    /// reader can check it, and no selection depends on it.
    VerifiedIdentity {
        /// The writer was told, or read it once: nothing shows that the account was the same
        /// while the measurement was made.
        Claimed = "claimed",
        /// The account's stable ids were read before and after the measurement and were the same.
        Bracketed = "bracketed",
    }
}

words! {
    /// Why a provider refuses a meter's use now. Its own words are reduced to these.
    Refusal {
        LimitReached = "limit_reached",
        FiveHourLimit = "five_hour_limit",
        WeeklyLimit = "weekly_limit",
        OutOfCredits = "out_of_credits",
        SpendLimitReached = "spend_limit_reached",
        PlanNotEligible = "plan_not_eligible",
        Other = "other",
    }
}

/// How a meter comes round again.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Cadence {
    /// A window of that length. Its use may go down as old use leaves it.
    Rolling { seconds: u64 },
    /// An interval in which use only accumulates until the reset.
    Fixed { seconds: u64 },
    /// Whole months in a known time zone, accumulating.
    CalendarMonth { months: u32, zone: String },
    /// A balance or a cap that does not reset.
    Steady,
}

impl Cadence {
    fn resets(&self) -> bool {
        !matches!(self, Cadence::Steady)
    }

    fn accumulates(&self) -> bool {
        matches!(self, Cadence::Fixed { .. } | Cadence::CalendarMonth { .. })
    }

    /// The cadence as the wire writes it.
    pub fn to_value(&self) -> Value {
        match self {
            Cadence::Rolling { seconds } => json!({"kind": "rolling", "seconds": seconds}),
            Cadence::Fixed { seconds } => json!({"kind": "fixed", "seconds": seconds}),
            Cadence::CalendarMonth { months, zone } => {
                json!({"kind": "calendar_month", "months": months, "zone": zone})
            }
            Cadence::Steady => json!({"kind": "steady"}),
        }
    }

    fn from_value(v: Option<&Value>) -> Option<Cadence> {
        let m = json::obj(v)?;
        let seconds = || {
            m.get("seconds")
                .and_then(Value::as_u64)
                .filter(|s| (1..=MAX_CADENCE_SECS).contains(s))
        };
        match json::string(m.get("kind"))? {
            "rolling" => Some(Cadence::Rolling {
                seconds: seconds()?,
            }),
            "fixed" => Some(Cadence::Fixed {
                seconds: seconds()?,
            }),
            "calendar_month" => Some(Cadence::CalendarMonth {
                months: m
                    .get("months")
                    .and_then(Value::as_u64)
                    .filter(|n| (1..=120).contains(n))? as u32,
                zone: json::string(m.get("zone"))
                    .filter(|z| is_zone(z))?
                    .to_string(),
            }),
            "steady" => Some(Cadence::Steady),
            _ => None,
        }
    }
}

/// Ten years.
const MAX_CADENCE_SECS: u64 = 316_224_000;

// -- grammar ---------------------------------------------------------------------------------

/// `^[a-z0-9][a-z0-9_.:-]*$`, at most `max` bytes: meter ids, scopes, units, pool ids.
fn is_token(s: &str, max: usize) -> bool {
    let b = s.as_bytes();
    (1..=max).contains(&b.len())
        && (b[0].is_ascii_lowercase() || b[0].is_ascii_digit())
        && b.iter().all(|c| {
            c.is_ascii_lowercase() || c.is_ascii_digit() || matches!(c, b'_' | b'.' | b':' | b'-')
        })
}

/// `^[a-z0-9][a-z0-9_]{0,47}$`: a source, a stage.
pub fn is_source_word(s: &str) -> bool {
    is_token(s, 48) && !s.contains(['.', ':', '-'])
}

/// `^[0-9][0-9A-Za-z.+-]{0,63}$`.
fn is_version(s: &str) -> bool {
    let b = s.as_bytes();
    (1..=64).contains(&b.len())
        && b[0].is_ascii_digit()
        && b.iter()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'.' | b'+' | b'-'))
}

/// The form of a tz database name (`Area/Location`), not whether there is such a zone.
pub(crate) fn is_zone(s: &str) -> bool {
    (1..=64).contains(&s.len())
        && !s.contains("..")
        && s.split('/').count() <= 3
        && s.split('/').all(|p| {
            !p.is_empty()
                && p.bytes()
                    .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'_' | b'+' | b'-'))
        })
}

fn is_currency(s: &str) -> bool {
    s.len() == 3 && s.bytes().all(|c| c.is_ascii_uppercase())
}

/// A quantity's text: `^-?(0|[1-9][0-9]*)(\.[0-9]{1,30})?$`, and one this crate can hold.
pub(crate) fn parse_quantity(s: &str) -> Option<Decimal> {
    let unsigned = s.strip_prefix('-').unwrap_or(s);
    let whole = unsigned.split('.').next().unwrap_or("");
    if s.len() > 48 || unsigned.ends_with('.') || (whole.len() > 1 && whole.starts_with('0')) {
        return None;
    }
    Decimal::parse(s)
}

/// Any text as the token closest to it: `Sonnet 4.5` is `sonnet-4-5`. `None` when no letter or
/// digit is left. For a provider's display names, which are data and not on the allow-list.
pub fn token_of(text: &str) -> Option<String> {
    let mut out = String::new();
    for c in text.chars() {
        if c.is_ascii_alphanumeric() {
            out.push(c.to_ascii_lowercase());
        } else if !out.is_empty() && !out.ends_with('-') {
            out.push('-');
        }
        if out.len() >= 40 {
            break;
        }
    }
    let t = out.trim_end_matches('-');
    (!t.is_empty()).then(|| t.to_string())
}

// -- reading members ---------------------------------------------------------------------------

type Read<T> = Result<T, RecordError>;

fn required<T>(v: Option<T>, what: &'static str) -> Read<T> {
    v.ok_or(RecordError::Bad(what))
}

/// A member that may be absent or `null` and otherwise must read as `f` reads it.
fn optional<T>(m: &Obj, key: &'static str, f: impl FnOnce(&Value) -> Option<T>) -> Read<Option<T>> {
    match m.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(v) => f(v).map(Some).ok_or(RecordError::Bad(key)),
    }
}

fn text_if(good: impl Fn(&str) -> bool) -> impl Fn(&Value) -> Option<String> {
    move |v| v.as_str().filter(|s| good(s)).map(str::to_string)
}

fn instant(v: &Value) -> Option<Timestamp> {
    Timestamp::parse(v.as_str()?)
}

fn put<T: Into<Value>>(m: &mut Obj, key: &str, v: Option<T>) {
    if let Some(x) = v {
        m.insert(key.into(), x.into());
    }
}

// -- quantities ----------------------------------------------------------------------------------

/// How much, in exact decimals. A quantity that is not known is `None`, never zero.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Quantities {
    pub used: Option<Decimal>,
    pub limit: Option<Decimal>,
    /// Below zero when a source counts past its limit.
    pub remaining: Option<Decimal>,
}

impl Quantities {
    /// Out of `limit`, with the remaining amount worked out (never below zero).
    pub fn of_limit(used: Decimal, limit: Decimal) -> Quantities {
        let left = limit.checked_sub(used).map(|r| {
            if r.is_negative() {
                Decimal::new(0, 0).unwrap_or(r)
            } else {
                r
            }
        });
        Quantities {
            used: Some(used),
            limit: Some(limit),
            remaining: left,
        }
    }

    /// Something is known.
    pub fn any(&self) -> bool {
        self.used.is_some() || self.limit.is_some() || self.remaining.is_some()
    }

    fn read(m: &Obj) -> Read<Quantities> {
        let q = |v: &Value| v.as_str().and_then(parse_quantity);
        let out = Quantities {
            used: optional(m, "used", q)?,
            limit: optional(m, "limit", q)?,
            remaining: optional(m, "remaining", q)?,
        };
        out.check()?;
        Ok(out)
    }

    /// Nothing impossible, and three known quantities agree: `used + remaining` is the limit,
    /// or the limit is exceeded and nothing remains.
    fn check(&self) -> Read<()> {
        if self.used.is_some_and(|x| x.is_negative()) {
            return Err(RecordError::Bad("used"));
        }
        if self.limit.is_some_and(|x| x.is_negative()) {
            return Err(RecordError::Bad("limit"));
        }
        if let (Some(used), Some(limit), Some(remaining)) = (self.used, self.limit, self.remaining)
        {
            let exact = used.checked_add(remaining) == Some(limit);
            let zero = !remaining.is_negative() && remaining == Decimal::new(0, 0).unwrap_or(used);
            if !(exact || (used > limit && zero)) {
                return Err(RecordError::Bad("remaining"));
            }
        }
        Ok(())
    }

    fn write(&self, m: &mut Obj) {
        put(m, "used", self.used.map(|d| d.to_string()));
        put(m, "limit", self.limit.map(|d| d.to_string()));
        put(m, "remaining", self.remaining.map(|d| d.to_string()));
    }

    /// How much is used, from `used` or from a known limit and remainder.
    fn use_of(&self) -> Option<Decimal> {
        self.used
            .or_else(|| self.limit?.checked_sub(self.remaining?))
    }

    /// Whether this shows more or less use than `other`; `None` when they cannot be compared.
    fn compare_use(&self, other: &Quantities) -> Option<std::cmp::Ordering> {
        match (self.use_of(), other.use_of()) {
            (Some(a), Some(b)) => Some(a.cmp(&b)),
            _ => Some(other.remaining?.cmp(&self.remaining?)),
        }
    }
}

// -- windows -------------------------------------------------------------------------------------

/// One meter as one source saw it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WindowV2 {
    /// The meter: `five_hour`, `weekly`, `monthly`.
    pub id: String,
    /// What it covers: `all`, `model:sonnet`, `group:gemini`.
    pub scope: String,
    pub cadence: Cadence,
    pub state: MeterState,
    /// `percent`, `money`, `hours`, `tokens`, `requests`, or the source's own word.
    pub unit: String,
    /// ISO 4217, with the unit `money` only.
    pub currency: Option<String>,
    pub quantities: Quantities,
    /// The provider says there is no cap. Then neither a limit nor a remainder is given.
    pub unlimited: bool,
    /// The provider refuses use on this meter now, and why.
    pub refusal: Option<Refusal>,
    pub resets_at: Option<Timestamp>,
    /// The issuer's own id of the period.
    pub period_id: Option<String>,
    pub observed_at: Timestamp,
    pub time_basis: TimeBasis,
    pub source: String,
}

impl WindowV2 {
    fn from_value(v: &Value) -> Read<WindowV2> {
        let m = required(v.as_object(), "windows[]")?;
        let w = WindowV2 {
            id: required(optional(m, "id", text_if(|s| is_token(s, 64)))?, "id")?,
            scope: required(optional(m, "scope", text_if(|s| is_token(s, 96)))?, "scope")?,
            cadence: required(Cadence::from_value(m.get("cadence")), "cadence")?,
            state: required(
                json::string(m.get("state")).and_then(MeterState::from_word),
                "state",
            )?,
            unit: required(optional(m, "unit", text_if(|s| is_token(s, 32)))?, "unit")?,
            currency: optional(m, "currency", text_if(is_currency))?,
            quantities: Quantities::read(m)?,
            unlimited: optional(m, "unlimited", Value::as_bool)?.unwrap_or(false),
            refusal: optional(m, "refusal", |v| {
                v.as_str()
                    .map(|w| Refusal::from_word(w).unwrap_or(Refusal::Other))
            })?,
            resets_at: optional(m, "resetsAt", instant)?,
            period_id: optional(m, "periodId", text_if(|s| is_token(s, 64)))?,
            observed_at: required(optional(m, "observedAt", instant)?, "observedAt")?,
            time_basis: required(
                json::string(m.get("timeBasis")).and_then(TimeBasis::from_word),
                "timeBasis",
            )?,
            source: required(optional(m, "source", text_if(is_source_word))?, "source")?,
        };
        w.check()?;
        Ok(w)
    }

    /// The rules between members.
    fn check(&self) -> Read<()> {
        self.quantities.check()?;
        if (self.unit == "money") != self.currency.is_some() {
            return Err(RecordError::Bad("currency"));
        }
        if self.unlimited
            && (self.quantities.limit.is_some() || self.quantities.remaining.is_some())
        {
            return Err(RecordError::Bad("unlimited"));
        }
        // only a running period has a reset, and a steady meter never does
        if self.resets_at.is_some() && (self.state != MeterState::Active || !self.cadence.resets())
        {
            return Err(RecordError::Bad("resetsAt"));
        }
        if self.state == MeterState::Inapplicable && (self.quantities.any() || self.unlimited) {
            return Err(RecordError::Bad("state"));
        }
        Ok(())
    }

    /// The window as the wire writes it: known members only, and an idle meter's reset as an
    /// explicit `null` (it has none, as opposed to none being known).
    pub fn to_value(&self) -> Value {
        Value::Object(self.to_object())
    }

    fn to_object(&self) -> Obj {
        let mut m = Map::new();
        m.insert("id".into(), json!(self.id));
        m.insert("scope".into(), json!(self.scope));
        m.insert("cadence".into(), self.cadence.to_value());
        m.insert("state".into(), json!(self.state.as_str()));
        m.insert("unit".into(), json!(self.unit));
        put(&mut m, "currency", self.currency.clone());
        self.quantities.write(&mut m);
        put(&mut m, "unlimited", self.unlimited.then_some(true));
        put(&mut m, "refusal", self.refusal.map(Refusal::as_str));
        match self.resets_at {
            Some(t) => {
                m.insert("resetsAt".into(), json!(t.to_string()));
            }
            None if self.state == MeterState::Idle => {
                m.insert("resetsAt".into(), Value::Null);
            }
            None => {}
        }
        put(&mut m, "periodId", self.period_id.clone());
        m.insert("observedAt".into(), json!(self.observed_at.to_string()));
        m.insert("timeBasis".into(), json!(self.time_basis.as_str()));
        m.insert("source".into(), json!(self.source));
        m
    }
}

// -- credits -------------------------------------------------------------------------------------

/// One balance as one source saw it. Neither flag says that anything was charged.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CreditV2 {
    pub id: String,
    pub scope: String,
    pub unit: String,
    pub currency: Option<String>,
    pub quantities: Quantities,
    pub unlimited: bool,
    /// Whether the balance may be drawn on, when the source said.
    pub enabled: Option<bool>,
    /// Whether it is used up, when the source said.
    pub exhausted: Option<bool>,
    pub expires_at: Option<Timestamp>,
    pub observed_at: Timestamp,
    pub time_basis: TimeBasis,
    pub source: String,
}

impl CreditV2 {
    fn from_value(v: &Value) -> Read<CreditV2> {
        let m = required(v.as_object(), "credits[]")?;
        let c = CreditV2 {
            id: required(optional(m, "id", text_if(|s| is_token(s, 64)))?, "id")?,
            scope: required(optional(m, "scope", text_if(|s| is_token(s, 96)))?, "scope")?,
            unit: required(optional(m, "unit", text_if(|s| is_token(s, 32)))?, "unit")?,
            currency: optional(m, "currency", text_if(is_currency))?,
            quantities: Quantities::read(m)?,
            unlimited: optional(m, "unlimited", Value::as_bool)?.unwrap_or(false),
            enabled: optional(m, "enabled", Value::as_bool)?,
            exhausted: optional(m, "exhausted", Value::as_bool)?,
            expires_at: optional(m, "expiresAt", instant)?,
            observed_at: required(optional(m, "observedAt", instant)?, "observedAt")?,
            time_basis: required(
                json::string(m.get("timeBasis")).and_then(TimeBasis::from_word),
                "timeBasis",
            )?,
            source: required(optional(m, "source", text_if(is_source_word))?, "source")?,
        };
        c.check()?;
        Ok(c)
    }

    fn check(&self) -> Read<()> {
        self.quantities.check()?;
        // an amount of money needs its currency; a balance known only by its flags does not
        let money = self.unit == "money";
        if (!money && self.currency.is_some())
            || (money && self.quantities.any() && self.currency.is_none())
        {
            return Err(RecordError::Bad("currency"));
        }
        if self.unlimited
            && (self.quantities.limit.is_some() || self.quantities.remaining.is_some())
        {
            return Err(RecordError::Bad("unlimited"));
        }
        Ok(())
    }

    /// The balance as the wire writes it.
    pub fn to_value(&self) -> Value {
        Value::Object(self.to_object())
    }

    fn to_object(&self) -> Obj {
        let mut m = Map::new();
        m.insert("id".into(), json!(self.id));
        m.insert("scope".into(), json!(self.scope));
        m.insert("unit".into(), json!(self.unit));
        put(&mut m, "currency", self.currency.clone());
        self.quantities.write(&mut m);
        put(&mut m, "unlimited", self.unlimited.then_some(true));
        put(&mut m, "enabled", self.enabled);
        put(&mut m, "exhausted", self.exhausted);
        put(&mut m, "expiresAt", self.expires_at.map(|t| t.to_string()));
        m.insert("observedAt".into(), json!(self.observed_at.to_string()));
        m.insert("timeBasis".into(), json!(self.time_basis.as_str()));
        m.insert("source".into(), json!(self.source));
        m
    }
}

// -- checks --------------------------------------------------------------------------------------

/// What asking one source last came to.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CheckV2 {
    pub source: String,
    pub outcome: CheckOutcome,
    pub checked_at: Timestamp,
    /// Where it failed: `start`, `timeout`, `parse`, `identity`.
    pub failure_stage: Option<String>,
    /// The provider's own busy deadline. Never an app's schedule.
    pub next_try_at: Option<Timestamp>,
    /// How far that deadline reaches; `Source` when nothing was said.
    pub throttle_scope: ThrottleScope,
}

impl CheckV2 {
    /// A check with nothing but its outcome.
    pub fn new(source: impl Into<String>, outcome: CheckOutcome, checked_at: Timestamp) -> CheckV2 {
        CheckV2 {
            source: source.into(),
            outcome,
            checked_at,
            failure_stage: None,
            next_try_at: None,
            throttle_scope: ThrottleScope::Source,
        }
    }

    /// The same check with the stage it failed at.
    pub fn at_stage(mut self, stage: &str) -> CheckV2 {
        self.failure_stage = Some(stage.to_string());
        self
    }

    fn from_value(v: &Value) -> Read<CheckV2> {
        let m = required(v.as_object(), "checks[]")?;
        Ok(CheckV2 {
            source: required(optional(m, "source", text_if(is_source_word))?, "source")?,
            outcome: required(
                json::string(m.get("outcome")).and_then(CheckOutcome::from_word),
                "outcome",
            )?,
            checked_at: required(optional(m, "checkedAt", instant)?, "checkedAt")?,
            failure_stage: optional(m, "failureStage", text_if(is_source_word))?,
            next_try_at: optional(m, "nextTryAt", instant)?,
            throttle_scope: optional(m, "throttleScope", |v| {
                ThrottleScope::from_word(v.as_str()?)
            })?
            .unwrap_or(ThrottleScope::Source),
        })
    }

    /// The check as the wire writes it.
    pub fn to_value(&self) -> Value {
        let mut m = Map::new();
        m.insert("source".into(), json!(self.source));
        m.insert("outcome".into(), json!(self.outcome.as_str()));
        m.insert("checkedAt".into(), json!(self.checked_at.to_string()));
        put(&mut m, "failureStage", self.failure_stage.clone());
        put(&mut m, "nextTryAt", self.next_try_at.map(|t| t.to_string()));
        if self.throttle_scope == ThrottleScope::QuotaDomain {
            m.insert("throttleScope".into(), json!("quota_domain"));
        }
        Value::Object(m)
    }
}

// -- the record ----------------------------------------------------------------------------------

/// A shared allowance that this record's product draws on.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct PoolRef {
    pub id: String,
    pub basis: PoolBasis,
}

impl PoolRef {
    fn from_value(v: &Value) -> Option<PoolRef> {
        let m = v.as_object()?;
        Some(PoolRef {
            id: json::string(m.get("id"))
                .filter(|s| is_token(s, 64))?
                .to_string(),
            basis: PoolBasis::from_word(json::string(m.get("basis"))?)?,
        })
    }

    /// The reference as the wire writes it.
    pub fn to_value(&self) -> Value {
        json!({"id": self.id, "basis": self.basis.as_str()})
    }
}

/// What one writer knows about one seat and product.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RecordV2 {
    pub producer_version: String,
    pub vendor: String,
    pub product: String,
    pub seat_key: SeatKey,
    /// How the writer knew that `windows` and `credits` are that seat's; `None`: it did not say.
    pub verified_identity: Option<VerifiedIdentity>,
    pub windows: Vec<WindowV2>,
    pub credits: Vec<CreditV2>,
    pub checks: Vec<CheckV2>,
    pub pool: Option<PoolRef>,
}

/// More entries than this in one list is no record of ours.
const MAX_ENTRIES: usize = 256;

impl RecordV2 {
    /// A record with nothing in it yet, written by this library.
    pub fn new(seat_key: SeatKey, product: impl Into<String>) -> RecordV2 {
        RecordV2 {
            producer_version: env!("CARGO_PKG_VERSION").to_string(),
            vendor: seat_key.vendor().to_string(),
            product: product.into(),
            seat_key,
            verified_identity: None,
            windows: Vec::new(),
            credits: Vec::new(),
            checks: Vec::new(),
            pool: None,
        }
    }

    /// Reads a record as a reader does: unknown members are ignored, an entry that is not
    /// usable is left out, a record of another version or without its identity is refused.
    pub fn from_value(v: &Value) -> Result<RecordV2, RecordError> {
        RecordV2::read(v, false)
    }

    /// Reads a record a host hands in to be published: any entry that is not usable refuses it.
    pub fn from_value_strict(v: &Value) -> Result<RecordV2, RecordError> {
        let r = RecordV2::read(v, true)?;
        r.validate()?;
        Ok(r)
    }

    fn read(v: &Value, strict: bool) -> Read<RecordV2> {
        let m = v.as_object().ok_or(RecordError::NotARecord)?;
        match m.get("schemaVersion").and_then(Value::as_i64) {
            Some(SCHEMA_VERSION) => {}
            Some(n) if n > SCHEMA_VERSION => return Err(RecordError::NewerVersion),
            _ => return Err(RecordError::UnsupportedVersion),
        }
        fn list<T>(
            m: &Obj,
            key: &'static str,
            strict: bool,
            f: impl Fn(&Value) -> Read<T>,
        ) -> Read<Vec<T>> {
            let items = match m.get(key) {
                Some(Value::Array(a)) if a.len() <= MAX_ENTRIES => a,
                None | Some(Value::Null) if !strict => return Ok(Vec::new()),
                _ => return Err(RecordError::Bad(key)),
            };
            let mut out = Vec::new();
            for item in items {
                match f(item) {
                    Ok(x) => out.push(x),
                    Err(e) if strict => return Err(e),
                    Err(_) => {}
                }
            }
            Ok(out)
        }
        let record = RecordV2 {
            producer_version: required(
                optional(m, "producerVersion", text_if(is_version))?,
                "producerVersion",
            )?,
            vendor: required(optional(m, "vendor", text_if(seat::is_slug))?, "vendor")?,
            product: required(optional(m, "product", text_if(seat::is_slug))?, "product")?,
            seat_key: required(
                optional(m, "seatKey", |v| SeatKey::parse(v.as_str()?).ok())?,
                "seatKey",
            )?,
            verified_identity: match optional(m, "verifiedIdentity", |v| {
                VerifiedIdentity::from_word(v.as_str()?)
            }) {
                // a word from a newer writer is no reason to lose its measurements
                Err(_) if !strict => None,
                said => said?,
            },
            windows: list(m, "windows", strict, WindowV2::from_value)?,
            credits: list(m, "credits", strict, CreditV2::from_value)?,
            checks: list(m, "checks", strict, CheckV2::from_value)?,
            pool: match m.get("pool") {
                None | Some(Value::Null) => None,
                Some(v) => match PoolRef::from_value(v) {
                    Some(p) => Some(p),
                    None => return Err(RecordError::Bad("pool")),
                },
            },
        };
        if record.vendor != record.seat_key.vendor() {
            return Err(RecordError::Bad("vendor"));
        }
        Ok(record)
    }

    /// Everything the contract asks of a writer: the grammar and the rules between members of
    /// every entry, and no two entries for one meter, scope, period and source.
    pub fn validate(&self) -> Result<(), RecordError> {
        if !is_version(&self.producer_version) {
            return Err(RecordError::Bad("producerVersion"));
        }
        if self.vendor != self.seat_key.vendor() {
            return Err(RecordError::Bad("vendor"));
        }
        if !seat::is_slug(&self.product) {
            return Err(RecordError::Bad("product"));
        }
        if self
            .windows
            .len()
            .max(self.credits.len())
            .max(self.checks.len())
            > MAX_ENTRIES
        {
            return Err(RecordError::Bad("windows"));
        }
        for w in &self.windows {
            WindowV2::from_value(&w.to_value())?;
        }
        for c in &self.credits {
            CreditV2::from_value(&c.to_value())?;
        }
        for c in &self.checks {
            CheckV2::from_value(&c.to_value())?;
        }
        if let Some(p) = &self.pool {
            PoolRef::from_value(&p.to_value()).ok_or(RecordError::Bad("pool"))?;
        }
        for (i, a) in self.windows.iter().enumerate() {
            let twice = self.windows[..i].iter().any(|b| {
                (&a.id, &a.scope, &a.cadence, &a.unit, &a.currency)
                    == (&b.id, &b.scope, &b.cadence, &b.unit, &b.currency)
                    && (&a.source, a.resets_at, &a.period_id)
                        == (&b.source, b.resets_at, &b.period_id)
            });
            if twice {
                return Err(RecordError::Bad("windows"));
            }
        }
        for (i, a) in self.checks.iter().enumerate() {
            if self.checks[..i].iter().any(|b| a.source == b.source) {
                return Err(RecordError::Bad("checks"));
            }
        }
        Ok(())
    }

    /// The record as the wire writes it: the allow-listed members and nothing else.
    pub fn to_value(&self) -> Value {
        let mut m = Map::new();
        m.insert("schemaVersion".into(), json!(SCHEMA_VERSION));
        m.insert("producerVersion".into(), json!(self.producer_version));
        m.insert("vendor".into(), json!(self.vendor));
        m.insert("product".into(), json!(self.product));
        m.insert("seatKey".into(), json!(self.seat_key.as_str()));
        put(
            &mut m,
            "verifiedIdentity",
            self.verified_identity.map(VerifiedIdentity::as_str),
        );
        let list = |items: Vec<Value>| Value::Array(items);
        m.insert(
            "windows".into(),
            list(self.windows.iter().map(WindowV2::to_value).collect()),
        );
        m.insert(
            "credits".into(),
            list(self.credits.iter().map(CreditV2::to_value).collect()),
        );
        m.insert(
            "checks".into(),
            list(self.checks.iter().map(CheckV2::to_value).collect()),
        );
        put(&mut m, "pool", self.pool.as_ref().map(PoolRef::to_value));
        Value::Object(m)
    }
}
