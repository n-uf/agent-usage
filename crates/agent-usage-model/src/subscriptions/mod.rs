//! What was purchased, for whom and until when: the register, `contract/v2/subscription.schema.json`.
//!
//! [`resolve`] is a pure function of one purchase and all of its dated evidence. It says whether
//! the purchase covers anyone at a time, until when, whether it renews, and which facts are
//! missing *for the purpose the caller names*. It asks nothing, stores nothing, changes nothing at
//! a vendor, and never fills a gap with a guess:
//!
//! - evidence keeps its origin, and explicit evidence that disagrees is returned for review
//!   instead of being decided;
//! - a cancellation is not an end: access goes on until a date that somebody stated;
//! - a day stays a day in its billing zone, and a month a month. Only a day with a known zone
//!   has an exact boundary, the start of the next day there;
//! - an unknown price is not `"0"`, and neither is "not billed".
//!
//! A meter's reset is no evidence here, and nothing here is evidence of a measurement.

mod legacy;
pub mod zone;

pub use legacy::{legacy_facts, LegacyImport};
pub use zone::{Date, Zone};

use crate::decimal::Decimal;
use crate::json::Obj;
use crate::v2::seat::{is_slug, SeatKey};
use crate::v2::{parse_quantity, words, Timestamp};
use serde_json::{json, Map, Value};
use std::fmt;

/// The register format this build reads.
pub const REGISTER_VERSION: i64 = 1;

/// Why a register was refused. The words name the member, never its value.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum RegisterError {
    /// `registerVersion` is not 1.
    UnsupportedVersion,
    /// A member that is missing or not what the contract says.
    Bad(&'static str),
    /// Evidence about another purchase.
    UnrelatedPurchase,
    /// An interval that ends before it begins.
    InvalidInterval,
    /// A revision lower than one recorded earlier by the same origin for the same field.
    BackwardsRevision,
    /// One revision with two contents.
    ConflictingRevision,
}

impl RegisterError {
    /// The error's word on the wire.
    pub fn code(self) -> &'static str {
        match self {
            RegisterError::UnsupportedVersion => "unsupported_version",
            RegisterError::Bad(_) => "bad_member",
            RegisterError::UnrelatedPurchase => "unrelated_purchase",
            RegisterError::InvalidInterval => "invalid_interval",
            RegisterError::BackwardsRevision => "backwards_revision",
            RegisterError::ConflictingRevision => "conflicting_revision",
        }
    }
}

impl fmt::Display for RegisterError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            RegisterError::Bad(what) => write!(f, "bad_member: {what}"),
            e => f.write_str(e.code()),
        }
    }
}

impl std::error::Error for RegisterError {}

words! {
    /// Who said it.
    FactOrigin {
        Provider = "provider",
        Operator = "operator",
        Receipt = "receipt",
        /// Taken over from older settings that did not say who meant it.
        Legacy = "legacy",
        Estimate = "estimate",
    }
}

impl FactOrigin {
    /// A statement, as opposed to a guess or a leftover setting.
    fn is_explicit(self) -> bool {
        matches!(
            self,
            FactOrigin::Provider | FactOrigin::Operator | FactOrigin::Receipt
        )
    }
}

words! {
    /// What a fact is about.
    Field {
        Renewal = "renewal",
        Payer = "payer",
        Price = "price",
        /// When the cancellation was asked for, not when it takes effect.
        CancellationRequested = "cancellation_requested",
        /// When this contract ends, or ended.
        EffectiveEnd = "effective_end",
        PaidThrough = "paid_through",
        NextRenewal = "next_renewal",
        /// What the issuer says of access now, in a payment problem above all.
        Access = "access",
    }
}

words! {
    Renewal {
        Automatic = "automatic",
        Manual = "manual",
        WillNotRenew = "will_not_renew",
        FixedTerm = "fixed_term",
        Unknown = "unknown",
    }
}

words! {
    Payer {
        Personal = "personal",
        Organization = "organization",
        Sponsor = "sponsor",
        Unknown = "unknown",
    }
}

words! {
    /// Access as its issuer states it.
    Access {
        Active = "active",
        Limited = "limited",
        /// A payment failed and access goes on for now.
        Grace = "grace",
        /// Access is on hold and may come back.
        Suspended = "suspended",
        Revoked = "revoked",
        Ended = "ended",
    }
}

words! {
    /// What the caller is about to decide.
    Purpose {
        Coverage = "coverage",
        Reminder = "reminder",
        CostProjection = "cost_projection",
    }
}

words! {
    ProjectedCoverage {
        Covered = "covered",
        Ended = "ended",
        Unknown = "unknown",
        NeedsReview = "needs_review",
    }
}

words! {
    /// A fact the purpose needs and nobody stated. The order is the order they are returned in.
    Gap {
        RenewalUnknown = "renewal_unknown",
        EndUnknown = "end_unknown",
        RenewalDateUnknown = "renewal_date_unknown",
        PayerUnknown = "payer_unknown",
        PriceUnknown = "price_unknown",
        CurrencyUnknown = "currency_unknown",
    }
}

/// A date, or an exact instant.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Moment {
    On(Date),
    At(Timestamp),
}

impl Moment {
    fn parse(s: &str) -> Option<Moment> {
        Date::parse(s)
            .map(Moment::On)
            .or_else(|| Timestamp::parse(s).map(Moment::At))
    }

    fn text(self) -> String {
        match self {
            Moment::On(d) => d.to_string(),
            Moment::At(t) => t.to_string(),
        }
    }

    /// The moment has come at `now`. A date whose zone is not known is taken in UTC: good
    /// enough for which revision of a statement applies, never used for a boundary.
    fn reached(self, zone: Option<Zone>, now: Timestamp) -> bool {
        match self {
            Moment::At(t) => t <= now,
            Moment::On(d) => match zone.and_then(|z| z.start_of(d)) {
                Some(t) => t <= now,
                None => d.utc_midnight() <= now.secs(),
            },
        }
    }
}

/// The end of a term, as precisely as it was stated.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum End {
    /// The last day that is covered.
    LastCoveredDay(Date),
    /// The first day that is not.
    On(Date),
    /// The first instant that is not.
    At(Timestamp),
    /// The last month that is billed; where in it access ends is not known.
    LastCoveredMonth(Date),
}

/// How an end compares with a time.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Standing {
    Before,
    After,
    /// The time is within what the end's precision or missing zone leaves open.
    Open,
}

impl End {
    /// `{"lastCoveredDay"}`, `{"endsOn"}`, `{"endsAt"}` or `{"lastCoveredMonth"}`: one of them,
    /// or none.
    fn read(m: &Obj) -> Result<Option<End>, RegisterError> {
        type Parse = fn(&str) -> Option<End>;
        let forms: [(&'static str, Parse); 4] = [
            ("lastCoveredDay", |s| {
                Date::parse(s).map(End::LastCoveredDay)
            }),
            ("endsOn", |s| Date::parse(s).map(End::On)),
            ("endsAt", |s| Timestamp::parse(s).map(End::At)),
            ("lastCoveredMonth", |s| {
                Date::parse_month(s).map(End::LastCoveredMonth)
            }),
        ];
        let mut found = None;
        for (key, parse) in forms {
            if let Some(end) = optional(m, key, |v| parse(v.as_str()?))? {
                if found.replace(end).is_some() {
                    return Err(RegisterError::Bad(key));
                }
            }
        }
        Ok(found)
    }

    fn to_value(self) -> Value {
        match self {
            End::LastCoveredDay(d) => json!({"lastCoveredDay": d.to_string()}),
            End::On(d) => json!({"endsOn": d.to_string()}),
            End::At(t) => json!({"endsAt": t.to_string()}),
            End::LastCoveredMonth(d) => json!({"lastCoveredMonth": d.month_text()}),
        }
    }

    /// The first day that is not covered, when the end is known to the day.
    fn first_day_out(self) -> Option<Date> {
        match self {
            End::LastCoveredDay(d) => Some(d.next()),
            End::On(d) => Some(d),
            _ => None,
        }
    }

    /// The exact exclusive boundary; `None` when the zone or the precision for one is missing.
    fn boundary(self, zone: Option<Zone>) -> Option<Timestamp> {
        match self {
            End::At(t) => Some(t),
            _ => zone?.start_of(self.first_day_out()?),
        }
    }

    fn standing(self, zone: Option<Zone>, now: Timestamp) -> Standing {
        let (earliest, latest) = match (self.boundary(zone), self) {
            (Some(t), _) => {
                return if now < t {
                    Standing::Before
                } else {
                    Standing::After
                }
            }
            // access may end on any day of that month
            (None, End::LastCoveredMonth(d)) => (d, d.next_month()),
            (None, end) => match end.first_day_out() {
                Some(d) => (d, d),
                None => return Standing::Open,
            },
        };
        // a day begins first at UTC+14 and last at UTC-12
        if now.secs() < earliest.utc_midnight() - 14 * 3600 {
            Standing::Before
        } else if now.secs() >= latest.utc_midnight() + 12 * 3600 {
            Standing::After
        } else {
            Standing::Open
        }
    }
}

/// An agreed price.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Price {
    /// This user is not charged (a gift, a sponsor's seat). Not a price of zero.
    NotBilled,
    Amount {
        amount: Decimal,
        currency: Option<String>,
        /// `month`, `year`: what one amount pays for.
        interval: Option<String>,
        quantity: u64,
    },
}

/// A fact's value.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum FactValue {
    Renewal(Renewal),
    Payer(Payer),
    Price(Price),
    When(Moment),
    End(End),
    Access(Access),
    /// The origin takes back what it said.
    Withdrawn,
}

impl FactValue {
    fn read(field: Field, v: &Value) -> Result<FactValue, RegisterError> {
        let bad = RegisterError::Bad("value");
        if v.is_null() {
            return Ok(FactValue::Withdrawn);
        }
        let word = v.as_str();
        match field {
            Field::Renewal => word
                .and_then(Renewal::from_word)
                .map(FactValue::Renewal)
                .ok_or(bad),
            Field::Payer => word
                .and_then(Payer::from_word)
                .map(FactValue::Payer)
                .ok_or(bad),
            Field::Access => word
                .and_then(Access::from_word)
                .map(FactValue::Access)
                .ok_or(bad),
            Field::CancellationRequested | Field::NextRenewal => {
                word.and_then(Moment::parse).map(FactValue::When).ok_or(bad)
            }
            Field::EffectiveEnd | Field::PaidThrough => End::read(v.as_object().ok_or(bad)?)?
                .map(FactValue::End)
                .ok_or(bad),
            Field::Price => read_price(v.as_object().ok_or(bad)?).map(FactValue::Price),
        }
    }

    fn to_value(&self) -> Value {
        match self {
            FactValue::Renewal(r) => json!(r.as_str()),
            FactValue::Payer(p) => json!(p.as_str()),
            FactValue::Access(a) => json!(a.as_str()),
            FactValue::When(m) => json!(m.text()),
            FactValue::End(e) => e.to_value(),
            FactValue::Price(p) => price_value(p),
            FactValue::Withdrawn => Value::Null,
        }
    }

    /// Says nothing: taken back, or explicitly unknown.
    fn is_silent(&self) -> bool {
        matches!(
            self,
            FactValue::Withdrawn
                | FactValue::Renewal(Renewal::Unknown)
                | FactValue::Payer(Payer::Unknown)
        )
    }
}

fn read_price(m: &Obj) -> Result<Price, RegisterError> {
    if optional(m, "notBilled", Value::as_bool)? == Some(true) {
        return if m.contains_key("amount") {
            Err(RegisterError::Bad("notBilled"))
        } else {
            Ok(Price::NotBilled)
        };
    }
    let currency = |v: &Value| {
        let s = v.as_str()?;
        (s.len() == 3 && s.bytes().all(|c| c.is_ascii_uppercase())).then(|| s.to_string())
    };
    Ok(Price::Amount {
        amount: required(
            optional(m, "amount", |v| {
                parse_quantity(v.as_str()?).filter(|d| !d.is_negative())
            })?,
            "amount",
        )?,
        currency: optional(m, "currency", currency)?,
        interval: optional(m, "interval", slug)?,
        quantity: optional(m, "quantity", |v| v.as_u64().filter(|n| *n > 0))?.unwrap_or(1),
    })
}

fn price_value(p: &Price) -> Value {
    match p {
        Price::NotBilled => json!({"notBilled": true}),
        Price::Amount {
            amount,
            currency,
            interval,
            quantity,
        } => {
            let mut m = Map::new();
            m.insert("amount".into(), json!(amount.to_string()));
            if let Some(c) = currency {
                m.insert("currency".into(), json!(c));
            }
            if let Some(i) = interval {
                m.insert("interval".into(), json!(i));
            }
            m.insert("quantity".into(), json!(quantity));
            Value::Object(m)
        }
    }
}

/// One purchase.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Subscription {
    pub id: String,
    pub vendor: String,
    pub product: String,
    pub channel: Option<String>,
}

/// Who may use what a purchase bought, and for how long.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Grant {
    pub id: String,
    pub subscription_id: String,
    pub seat_key: Option<SeatKey>,
    /// A shared allowance instead of one seat.
    pub pool: Option<String>,
    pub product: String,
    pub start: Option<Moment>,
    pub end: Option<End>,
    pub zone: Option<Zone>,
    pub origin: FactOrigin,
    pub recorded_at: Timestamp,
}

/// One dated statement.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Fact {
    pub subscription_id: String,
    /// The grant it is about; `None`: the whole purchase.
    pub grant_id: Option<String>,
    pub field: Field,
    pub value: FactValue,
    pub origin: FactOrigin,
    /// Since when it holds; `None`: since ever.
    pub effective_from: Option<Moment>,
    /// The first moment it no longer holds.
    pub effective_until: Option<Moment>,
    pub zone: Option<Zone>,
    pub recorded_at: Timestamp,
    /// Goes up with every correction by one origin.
    pub revision: u64,
}

// -- reading ---------------------------------------------------------------------------------------

fn required<T>(v: Option<T>, what: &'static str) -> Result<T, RegisterError> {
    v.ok_or(RegisterError::Bad(what))
}

fn optional<T>(
    m: &Obj,
    key: &'static str,
    f: impl FnOnce(&Value) -> Option<T>,
) -> Result<Option<T>, RegisterError> {
    match m.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(v) => f(v).map(Some).ok_or(RegisterError::Bad(key)),
    }
}

fn slug(v: &Value) -> Option<String> {
    v.as_str().filter(|s| is_slug(s)).map(str::to_string)
}

/// A local id: any short text without control characters.
fn id(v: &Value) -> Option<String> {
    v.as_str()
        .filter(|s| (1..=128).contains(&s.len()) && !s.chars().any(char::is_control))
        .map(str::to_string)
}

fn instant(v: &Value) -> Option<Timestamp> {
    Timestamp::parse(v.as_str()?)
}

/// A zone this build does not know is as good as none: the dates stay, without an instant.
fn read_zone(m: &Obj) -> Result<Option<Zone>, RegisterError> {
    let name = optional(m, "zone", |v| {
        v.as_str()
            .filter(|s| (1..=64).contains(&s.len()))
            .map(str::to_string)
    })?;
    Ok(name.and_then(|n| Zone::parse(&n)))
}

impl Subscription {
    fn read(v: &Value) -> Result<Subscription, RegisterError> {
        let m = required(v.as_object(), "subscription")?;
        Ok(Subscription {
            id: required(optional(m, "id", id)?, "id")?,
            vendor: required(optional(m, "vendor", slug)?, "vendor")?,
            product: required(optional(m, "product", slug)?, "product")?,
            channel: optional(m, "channel", slug)?,
        })
    }
}

impl Grant {
    fn read(v: &Value) -> Result<Grant, RegisterError> {
        let m = required(v.as_object(), "grants")?;
        let on = optional(m, "startsOn", |v| Date::parse(v.as_str()?))?.map(Moment::On);
        let at = optional(m, "startsAt", instant)?.map(Moment::At);
        if on.is_some() && at.is_some() {
            return Err(RegisterError::Bad("startsAt"));
        }
        Ok(Grant {
            id: required(optional(m, "id", id)?, "id")?,
            subscription_id: required(optional(m, "subscriptionId", id)?, "subscriptionId")?,
            seat_key: optional(m, "seatKey", |v| SeatKey::parse(v.as_str()?).ok())?,
            pool: optional(m, "pool", id)?,
            product: required(optional(m, "product", slug)?, "product")?,
            start: on.or(at),
            end: End::read(m)?,
            zone: read_zone(m)?,
            origin: required(
                optional(m, "origin", |v| FactOrigin::from_word(v.as_str()?))?,
                "origin",
            )?,
            recorded_at: required(optional(m, "recordedAt", instant)?, "recordedAt")?,
        })
    }
}

impl Fact {
    fn read(v: &Value) -> Result<Fact, RegisterError> {
        let m = required(v.as_object(), "facts")?;
        let field = required(
            optional(m, "field", |v| Field::from_word(v.as_str()?))?,
            "field",
        )?;
        let moment = |v: &Value| Moment::parse(v.as_str()?);
        // only an end and access can differ from one grant of a purchase to another
        let per_grant = matches!(field, Field::EffectiveEnd | Field::Access);
        if m.get("grantId").is_some_and(|g| !g.is_null()) && !per_grant {
            return Err(RegisterError::Bad("grantId"));
        }
        Ok(Fact {
            subscription_id: required(optional(m, "subscriptionId", id)?, "subscriptionId")?,
            grant_id: optional(m, "grantId", id)?,
            field,
            value: FactValue::read(field, required(m.get("value"), "value")?)?,
            origin: required(
                optional(m, "origin", |v| FactOrigin::from_word(v.as_str()?))?,
                "origin",
            )?,
            effective_from: optional(m, "effectiveFrom", moment)?,
            effective_until: optional(m, "effectiveUntil", moment)?,
            zone: read_zone(m)?,
            recorded_at: required(optional(m, "recordedAt", instant)?, "recordedAt")?,
            revision: required(
                optional(m, "revision", |v| v.as_u64().filter(|n| *n > 0))?,
                "revision",
            )?,
        })
    }

    /// In force at `now`.
    fn applies(&self, now: Timestamp) -> bool {
        self.effective_from
            .map_or(true, |m| m.reached(self.zone, now))
            && !self
                .effective_until
                .is_some_and(|m| m.reached(self.zone, now))
    }
}

/// Whether `from` is before `until`, as far as the two can be compared.
fn in_order(from: Moment, until: Moment, zone: Option<Zone>) -> bool {
    match (from, until) {
        (Moment::On(a), Moment::On(b)) => a < b,
        (Moment::At(a), Moment::At(b)) => a < b,
        (Moment::On(a), Moment::At(b)) => zone.and_then(|z| z.start_of(a)).map_or(true, |a| a < b),
        (Moment::At(a), Moment::On(b)) => zone.and_then(|z| z.start_of(b)).map_or(true, |b| a < b),
    }
}

fn check(
    subscription: &Subscription,
    grants: &[Grant],
    facts: &[Fact],
) -> Result<(), RegisterError> {
    for g in grants {
        if g.subscription_id != subscription.id {
            return Err(RegisterError::UnrelatedPurchase);
        }
        if g.seat_key
            .as_ref()
            .is_some_and(|k| k.vendor() != subscription.vendor)
        {
            return Err(RegisterError::Bad("seatKey"));
        }
        let until = match g.end {
            Some(End::At(t)) => Some(Moment::At(t)),
            Some(End::LastCoveredMonth(d)) => Some(Moment::On(d.next_month())),
            Some(end) => end.first_day_out().map(Moment::On),
            None => None,
        };
        if let (Some(from), Some(until)) = (g.start, until) {
            if !in_order(from, until, g.zone) {
                return Err(RegisterError::InvalidInterval);
            }
        }
    }
    for (i, f) in facts.iter().enumerate() {
        let known_grant = |id: &String| grants.iter().any(|g| g.id == *id);
        if f.subscription_id != subscription.id
            || f.grant_id.as_ref().is_some_and(|g| !known_grant(g))
        {
            return Err(RegisterError::UnrelatedPurchase);
        }
        if let (Some(from), Some(until)) = (f.effective_from, f.effective_until) {
            if !in_order(from, until, f.zone) {
                return Err(RegisterError::InvalidInterval);
            }
        }
        for other in &facts[..i] {
            let same =
                (f.field, f.origin, &f.grant_id) == (other.field, other.origin, &other.grant_id);
            if !same || f == other {
                continue;
            }
            if f.revision == other.revision {
                return Err(RegisterError::ConflictingRevision);
            }
            if (f.revision > other.revision && f.recorded_at < other.recorded_at)
                || (f.revision < other.revision && f.recorded_at > other.recorded_at)
            {
                return Err(RegisterError::BackwardsRevision);
            }
        }
    }
    Ok(())
}

// -- choosing among statements ---------------------------------------------------------------------

/// A field explicit sources disagree on.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Review {
    pub field: String,
    /// What each origin says, with when it was recorded.
    pub candidates: Vec<(FactOrigin, Value, Timestamp)>,
}

impl Review {
    fn to_value(&self) -> Value {
        let candidates = self.candidates.iter().map(|(origin, value, at)| {
            json!({"origin": origin.as_str(), "value": value, "recordedAt": at.to_string()})
        });
        json!({"field": self.field, "candidates": candidates.collect::<Vec<_>>()})
    }
}

/// What the statements about one field come to.
enum Picked<'a> {
    Nothing,
    Said(&'a Fact),
    Contested(Review),
}

/// Whose word is named when several say the same.
fn preference(field: Field) -> [FactOrigin; 3] {
    use FactOrigin::{Operator, Provider, Receipt};
    match field {
        Field::Renewal | Field::Payer | Field::CancellationRequested => {
            [Operator, Receipt, Provider]
        }
        Field::Price => [Receipt, Operator, Provider],
        _ => [Provider, Receipt, Operator],
    }
}

/// The statement in force about a field: the latest revision of each origin, explicit origins
/// before a leftover setting before an estimate. Explicit origins that disagree are contested.
fn pick<'a>(facts: &'a [Fact], field: Field, grant: Option<&str>, now: Timestamp) -> Picked<'a> {
    let mut latest: Vec<&Fact> = Vec::new();
    for f in facts
        .iter()
        .filter(|f| f.field == field && f.grant_id.as_deref() == grant && f.applies(now))
    {
        match latest.iter_mut().find(|have| have.origin == f.origin) {
            Some(have) if have.revision < f.revision => *have = f,
            Some(_) => {}
            None => latest.push(f),
        }
    }
    latest.retain(|f| !f.value.is_silent());
    let of = |origin: FactOrigin| latest.iter().copied().find(|f| f.origin == origin);
    let explicit: Vec<&Fact> = preference(field).into_iter().filter_map(of).collect();
    let Some(first) = explicit.first().copied() else {
        return of(FactOrigin::Legacy)
            .or_else(|| of(FactOrigin::Estimate))
            .map_or(Picked::Nothing, Picked::Said);
    };
    if explicit.iter().all(|f| same_statement(f, first)) {
        return Picked::Said(first);
    }
    Picked::Contested(Review {
        field: field.as_str().to_string(),
        candidates: explicit
            .iter()
            .map(|f| (f.origin, f.value.to_value(), f.recorded_at))
            .collect(),
    })
}

/// Two origins say the same, though maybe not in the same form (`through 31 December` and
/// `ends on 1 January`).
fn same_statement(a: &Fact, b: &Fact) -> bool {
    match (&a.value, &b.value) {
        (FactValue::End(x), FactValue::End(y)) => same_end((*x, a.zone), (*y, b.zone)),
        // two receipts of one cancellation need not name the same moment
        (FactValue::When(_), FactValue::When(_)) if a.field == Field::CancellationRequested => true,
        (x, y) => x == y,
    }
}

fn same_end(a: (End, Option<Zone>), b: (End, Option<Zone>)) -> bool {
    match (a.0.boundary(a.1), b.0.boundary(b.1)) {
        (Some(x), Some(y)) => x == y,
        _ => {
            a.0.first_day_out() == b.0.first_day_out() && a.0.first_day_out().is_some()
                || a.0 == b.0
        }
    }
}

// -- the result --------------------------------------------------------------------------------------

/// The coverage of one seat or pool.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SubjectCoverage {
    pub seat_key: Option<SeatKey>,
    pub pool: Option<String>,
    pub product: String,
    pub coverage: ProjectedCoverage,
    pub until: Option<Timestamp>,
}

/// What [`resolve`] says.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Resolution {
    pub subscription_id: String,
    pub renewal: Renewal,
    pub renewal_origin: Option<FactOrigin>,
    pub coverage: ProjectedCoverage,
    /// The first instant not covered, when it is known exactly.
    pub covered_until: Option<Timestamp>,
    /// The end as stated, when it has no exact instant (no zone, or only a month).
    pub covered_through: Option<End>,
    /// Who stated that end, when it is no more than an old setting or an estimate.
    pub covered_origin: Option<FactOrigin>,
    /// `Some(None)`: none is expected. `None`: not known.
    pub next_renewal: Option<Option<Moment>>,
    pub access: Option<(Access, FactOrigin)>,
    pub payer: Option<(Payer, FactOrigin)>,
    pub price: Option<(Price, FactOrigin)>,
    pub missing: Vec<Gap>,
    pub needs_review: Vec<Review>,
    /// Each seat and pool the purchase grants something to.
    pub subjects: Vec<SubjectCoverage>,
}

impl Resolution {
    /// The result as the contract writes it. What is not known is left out, except `renewal`,
    /// which says so. `actions` is always empty: nothing here acts.
    pub fn to_value(&self) -> Value {
        let mut m = Map::new();
        m.insert("subscriptionId".into(), json!(self.subscription_id));
        m.insert("renewal".into(), json!(self.renewal.as_str()));
        if let Some(o) = self.renewal_origin {
            m.insert("renewalOrigin".into(), json!(o.as_str()));
        }
        m.insert("projectedCoverage".into(), json!(self.coverage.as_str()));
        if let Some(t) = self.covered_until {
            m.insert("coveredUntilExclusive".into(), json!(t.to_string()));
        }
        if let Some(end) = self.covered_through {
            m.insert("coveredThrough".into(), end.to_value());
        }
        if let Some(o) = self.covered_origin {
            m.insert("coverageOrigin".into(), json!(o.as_str()));
        }
        match self.next_renewal {
            Some(None) => {
                m.insert("expectedNextRenewal".into(), json!("none"));
            }
            Some(Some(at)) => {
                m.insert("expectedNextRenewal".into(), json!(at.text()));
            }
            None => {}
        }
        if let Some((a, o)) = self.access {
            m.insert("access".into(), json!(a.as_str()));
            m.insert("accessOrigin".into(), json!(o.as_str()));
        }
        if let Some((p, o)) = self.payer {
            m.insert("payer".into(), json!(p.as_str()));
            m.insert("payerOrigin".into(), json!(o.as_str()));
        }
        if let Some((p, o)) = &self.price {
            m.insert("price".into(), price_value(p));
            m.insert("priceOrigin".into(), json!(o.as_str()));
        }
        m.insert(
            "missingFields".into(),
            self.missing.iter().map(|g| json!(g.as_str())).collect(),
        );
        m.insert(
            "needsReview".into(),
            self.needs_review.iter().map(Review::to_value).collect(),
        );
        m.insert("actions".into(), json!([]));
        if self.subjects.len() > 1 {
            let subjects = self.subjects.iter().map(|s| {
                let mut o = Map::new();
                if let Some(k) = &s.seat_key {
                    o.insert("seatKey".into(), json!(k.as_str()));
                }
                if let Some(p) = &s.pool {
                    o.insert("pool".into(), json!(p));
                }
                o.insert("product".into(), json!(s.product));
                o.insert("projectedCoverage".into(), json!(s.coverage.as_str()));
                if let Some(t) = s.until {
                    o.insert("coveredUntilExclusive".into(), json!(t.to_string()));
                }
                Value::Object(o)
            });
            m.insert("subjects".into(), subjects.collect());
        }
        Value::Object(m)
    }
}

/// How one grant stands.
#[derive(Clone, Copy)]
struct Standings {
    coverage: ProjectedCoverage,
    until: Option<Timestamp>,
    through: Option<End>,
    /// Who stated the end, when it was a leftover setting or an estimate.
    weak: Option<FactOrigin>,
    /// It has not begun: `until` counts only once it carries on from another grant.
    pending: bool,
}

/// Everything about the whole purchase that decides how a grant stands.
struct Terms<'a> {
    now: Timestamp,
    facts: &'a [Fact],
    /// The purchase stops: it was canceled, or its term is fixed.
    stops: bool,
    renewal: Renewal,
    renewal_contested: bool,
    end: Option<StatedEnd>,
    paid_through: Option<StatedEnd>,
    access: Option<&'a Fact>,
}

/// An end with its zone and who stated it.
#[derive(Clone, Copy, Debug)]
struct StatedEnd {
    end: End,
    zone: Option<Zone>,
    origin: FactOrigin,
}

impl StatedEnd {
    fn of_fact(f: &Fact) -> Option<StatedEnd> {
        match f.value {
            FactValue::End(end) => Some(StatedEnd {
                end,
                zone: f.zone,
                origin: f.origin,
            }),
            _ => None,
        }
    }

    fn of_grant(g: &Grant) -> Option<StatedEnd> {
        Some(StatedEnd {
            end: g.end?,
            zone: g.zone,
            origin: g.origin,
        })
    }

    fn boundary(self) -> Option<Timestamp> {
        self.end.boundary(self.zone)
    }
}

impl Terms<'_> {
    fn standing(&self, grant: Option<&Grant>, review: &mut Vec<Review>) -> Standings {
        use ProjectedCoverage::{Covered, Ended, NeedsReview, Unknown};
        let plain = |coverage| Standings {
            coverage,
            until: None,
            through: None,
            weak: None,
            pending: false,
        };
        let mut own = |field| match grant {
            None => Ok(None),
            Some(g) => match pick(self.facts, field, Some(&g.id), self.now) {
                Picked::Nothing => Ok(None),
                Picked::Said(f) => Ok(Some(f)),
                Picked::Contested(r) => {
                    review.push(r);
                    Err(())
                }
            },
        };
        let (Ok(access), Ok(own_end)) = (own(Field::Access), own(Field::EffectiveEnd)) else {
            return plain(NeedsReview);
        };
        if grant.and_then(|g| g.start.map(|s| s.reached(g.zone, self.now))) == Some(false) {
            // it begins later, which says nothing about now
            return Standings {
                until: grant
                    .and_then(StatedEnd::of_grant)
                    .and_then(StatedEnd::boundary),
                pending: true,
                ..plain(Unknown)
            };
        }
        if let Some(f) = access.or(self.access) {
            match f.value {
                FactValue::Access(Access::Revoked | Access::Ended) => return plain(Ended),
                // on hold: neither usable nor over
                FactValue::Access(Access::Suspended) => return plain(Unknown),
                FactValue::Access(Access::Grace) => {
                    // access goes on past the paid term, until the grace ends
                    let until = f.effective_until.and_then(|m| match m {
                        Moment::At(t) => Some(t),
                        Moment::On(d) => f.zone?.start_of(d),
                    });
                    return Standings {
                        until,
                        ..plain(Covered)
                    };
                }
                _ => {}
            }
        }
        let granted = grant.and_then(StatedEnd::of_grant);
        // a leftover setting or an estimate never replaces the end of an actual entitlement
        let stated = own_end
            .and_then(StatedEnd::of_fact)
            .or(self.end)
            .filter(|e| e.origin.is_explicit() || !granted.is_some_and(|g| g.origin.is_explicit()));
        let Some(end) = stated.or(granted).or(self.paid_through) else {
            // no end is known. An agreement that goes on covers; one that stops does so at a
            // time nobody stated, which is not now
            let started = grant.is_some_and(|g| g.start.is_some());
            return plain(if started && !self.stops && !self.renewal_contested {
                Covered
            } else {
                Unknown
            });
        };
        let coverage = match end.end.standing(end.zone, self.now) {
            Standing::Before => Covered,
            Standing::Open => Unknown,
            // a guess that ran out ends nothing
            Standing::After if end.origin == FactOrigin::Estimate => Unknown,
            Standing::After if stated.is_some() || self.stops => Ended,
            Standing::After if self.renewal_contested => NeedsReview,
            // the recorded term is over and it was to renew: whether it did is not recorded
            Standing::After if self.renewal == Renewal::Automatic => Unknown,
            Standing::After => Ended,
        };
        let until = end.boundary();
        Standings {
            coverage,
            until,
            through: until.is_none().then_some(end.end),
            weak: (!end.origin.is_explicit()).then_some(end.origin),
            pending: false,
        }
    }
}

/// How several grants come together: covered by any is covered, until the last of them.
fn join(all: &[(Option<Moment>, Option<Zone>, Standings)]) -> Standings {
    use ProjectedCoverage::{Covered, Ended, NeedsReview, Unknown};
    let of = |c| all.iter().filter(move |(_, _, s)| s.coverage == c);
    if of(Covered).next().is_none() {
        let begun = |c| of(c).filter(|(_, _, s)| !s.pending);
        let coverage = [NeedsReview, Unknown, Ended]
            .into_iter()
            .find(|c| begun(*c).next().is_some())
            .unwrap_or(Unknown);
        // the last end, for a term that is over
        let last = begun(coverage).max_by_key(|(_, _, s)| s.until);
        return Standings {
            coverage,
            until: last.and_then(|(_, _, s)| s.until),
            through: last.and_then(|(_, _, s)| s.through),
            weak: last.and_then(|(_, _, s)| s.weak),
            pending: false,
        };
    }
    if let Some((_, _, open)) = of(Covered).find(|(_, _, s)| s.until.is_none()) {
        return *open;
    }
    let mut until = of(Covered).filter_map(|(_, _, s)| s.until).max();
    // a grant that begins by then carries on where these end
    loop {
        let next = all
            .iter()
            .filter(|(start, zone, _)| {
                until.is_some_and(|u| start.is_some_and(|s| s.reached(*zone, u)))
            })
            .filter_map(|(_, _, s)| s.until)
            .max();
        if next <= until {
            break;
        }
        until = next;
    }
    let last = all.iter().find(|(_, _, s)| s.until == until);
    Standings {
        coverage: Covered,
        until,
        through: None,
        weak: last.and_then(|(_, _, s)| s.weak),
        pending: false,
    }
}

/// Resolves one purchase at a time, for one purpose. See the module's words.
pub fn resolve(
    subscription: &Subscription,
    grants: &[Grant],
    facts: &[Fact],
    as_of: Timestamp,
    purpose: Purpose,
) -> Result<Resolution, RegisterError> {
    check(subscription, grants, facts)?;
    let mut review: Vec<Review> = Vec::new();
    let mut said = |field| match pick(facts, field, None, as_of) {
        Picked::Nothing => (None, false),
        Picked::Said(f) => (Some(f), false),
        Picked::Contested(r) => {
            review.push(r);
            (None, true)
        }
    };
    let (renewal, renewal_contested) = said(Field::Renewal);
    let (payer, payer_contested) = said(Field::Payer);
    let (price, price_contested) = said(Field::Price);
    let (canceled, _) = said(Field::CancellationRequested);
    let (end, end_contested) = said(Field::EffectiveEnd);
    let (paid, paid_contested) = said(Field::PaidThrough);
    let (next, next_contested) = said(Field::NextRenewal);
    let (access, access_contested) = said(Field::Access);

    let (mut intent, mut intent_origin) = match renewal.map(|f| (&f.value, f.origin)) {
        Some((FactValue::Renewal(r), origin)) => (*r, Some(origin)),
        _ => (Renewal::Unknown, None),
    };
    // a cancellation recorded after the last word on renewal ends the renewals; one before it
    // was followed by a new decision
    if let Some(c) = canceled {
        if !renewal_contested && renewal.map_or(true, |r| r.recorded_at < c.recorded_at) {
            (intent, intent_origin) = (Renewal::WillNotRenew, Some(c.origin));
        }
    }
    let as_end = |f: Option<&Fact>| f.and_then(StatedEnd::of_fact);
    let end_stated = end.is_some_and(|f| f.origin != FactOrigin::Estimate);
    let stops = end_stated || matches!(intent, Renewal::WillNotRenew | Renewal::FixedTerm);
    let terms = Terms {
        now: as_of,
        facts,
        stops,
        renewal: intent,
        renewal_contested,
        end: as_end(end),
        paid_through: as_end(paid),
        access,
    };

    // several statements about one grant are one grant
    let (grants, grants_contested) = settle_grants(grants, &mut review);
    let grants = grants.as_slice();

    // each seat or pool on its own, then the purchase as a whole
    let subject = |g: &Grant| (g.seat_key.clone(), g.pool.clone(), g.product.clone());
    let mut names: Vec<(Option<SeatKey>, Option<String>, String)> =
        grants.iter().map(subject).collect();
    names.sort();
    names.dedup();
    let mut standings: Vec<(Option<Moment>, Option<Zone>, Standings)> = Vec::new();
    let mut subjects = Vec::new();
    for name in names {
        let own: Vec<_> = grants
            .iter()
            .filter(|g| subject(g) == name)
            .map(|g| (g.start, g.zone, terms.standing(Some(g), &mut review)))
            .collect();
        let joined = join(&own);
        subjects.push(SubjectCoverage {
            seat_key: name.0,
            pool: name.1,
            product: name.2,
            coverage: joined.coverage,
            until: joined.until,
        });
        standings.extend(own);
    }
    if grants.is_empty() {
        standings.push((None, None, terms.standing(None, &mut review)));
    }
    let mut whole = join(&standings);

    // the paid-through date and the last grant's end are two words on one thing
    let last_end = grants
        .iter()
        .filter_map(StatedEnd::of_grant)
        .max_by_key(|e| e.boundary());
    if let (None, Some(paid), Some(granted)) = (terms.end, terms.paid_through, last_end) {
        let explicit = granted.origin.is_explicit() && paid.origin.is_explicit();
        if explicit && !same_end((granted.end, granted.zone), (paid.end, paid.zone)) {
            let recorded = grants
                .iter()
                .find(|g| g.end == Some(granted.end))
                .map_or(as_of, |g| g.recorded_at);
            review.push(Review {
                field: Field::PaidThrough.as_str().to_string(),
                candidates: vec![
                    (granted.origin, granted.end.to_value(), recorded),
                    (
                        paid.origin,
                        paid.end.to_value(),
                        paid_at(facts, paid, as_of),
                    ),
                ],
            });
            whole.coverage = ProjectedCoverage::NeedsReview;
        }
    }
    if end_contested || paid_contested || access_contested || grants_contested {
        whole.coverage = ProjectedCoverage::NeedsReview;
    }
    if whole.coverage == ProjectedCoverage::NeedsReview {
        whole.until = None;
        whole.through = None;
        whole.weak = None;
        if subjects.len() == 1 {
            subjects[0].coverage = whole.coverage;
            subjects[0].until = None;
        }
    }

    let next_renewal = if renewal_contested || next_contested {
        None
    } else if stops {
        Some(None)
    } else if intent == Renewal::Unknown {
        None
    } else {
        let stated = next.and_then(|f| match f.value {
            FactValue::When(m) => Some((m, f.zone)),
            _ => None,
        });
        let derived = last_end.or(terms.paid_through).and_then(|e| match e.end {
            End::At(t) => Some((Moment::At(t), e.zone)),
            end => end.first_day_out().map(|d| (Moment::On(d), e.zone)),
        });
        stated
            .or(derived)
            .filter(|(m, zone)| !m.reached(*zone, as_of))
            .map(|(m, _)| Some(m))
    };

    let price = price.and_then(|f| match &f.value {
        FactValue::Price(p) => Some((p.clone(), f.origin)),
        _ => None,
    });
    let payer = payer.and_then(|f| match f.value {
        FactValue::Payer(p) => Some((p, f.origin)),
        _ => None,
    });
    let end_known = whole.until.is_some_and(|t| t > as_of)
        || whole.through.is_some()
        || whole.coverage == ProjectedCoverage::Ended;
    let mut missing = Vec::new();
    let mut need = |gap, condition: bool| {
        if condition {
            missing.push(gap);
        }
    };
    let undecided = intent == Renewal::Unknown && !renewal_contested;
    let no_end = !end_known && whole.coverage != ProjectedCoverage::NeedsReview;
    match purpose {
        Purpose::Coverage => {
            let unsaid = whole.coverage == ProjectedCoverage::Unknown || stops;
            need(Gap::EndUnknown, no_end && unsaid && !held(access));
        }
        Purpose::Reminder => {
            need(Gap::RenewalUnknown, undecided && !stops);
            need(Gap::EndUnknown, stops && no_end);
            need(
                Gap::RenewalDateUnknown,
                !undecided && !renewal_contested && !next_contested && next_renewal.is_none(),
            );
        }
        Purpose::CostProjection => {
            let free = matches!(price, Some((Price::NotBilled, _)));
            need(
                Gap::PayerUnknown,
                payer.is_none() && !payer_contested && !free,
            );
            need(Gap::PriceUnknown, price.is_none() && !price_contested);
            need(
                Gap::CurrencyUnknown,
                matches!(price, Some((Price::Amount { currency: None, .. }, _))),
            );
        }
    }
    Ok(Resolution {
        subscription_id: subscription.id.clone(),
        renewal: intent,
        renewal_origin: intent_origin,
        coverage: whole.coverage,
        covered_until: whole.until,
        covered_through: whole.through,
        covered_origin: whole.weak,
        next_renewal,
        access: access.and_then(|f| match f.value {
            FactValue::Access(a) => Some((a, f.origin)),
            _ => None,
        }),
        payer,
        price,
        missing,
        needs_review: review,
        subjects,
    })
}

/// When the paid-through date was recorded.
fn paid_at(facts: &[Fact], paid: StatedEnd, now: Timestamp) -> Timestamp {
    facts
        .iter()
        .filter(|f| f.field == Field::PaidThrough && f.origin == paid.origin && f.applies(now))
        .map(|f| f.recorded_at)
        .max()
        .unwrap_or(now)
}

/// One grant per id: the explicit statements before the others, and a review where explicit ones
/// give it different ends.
fn settle_grants(grants: &[Grant], review: &mut Vec<Review>) -> (Vec<Grant>, bool) {
    let mut out: Vec<Grant> = Vec::new();
    let mut contested = false;
    for g in grants {
        if out.iter().any(|have| have.id == g.id) {
            continue;
        }
        let mut said: Vec<&Grant> = grants.iter().filter(|o| o.id == g.id).collect();
        if said.iter().any(|o| o.origin.is_explicit()) {
            said.retain(|o| o.origin.is_explicit());
        }
        // the provider's word first, then a receipt's, whatever order they came in
        said.sort_by_key(|o| {
            let order = preference(Field::EffectiveEnd);
            (
                order.iter().position(|p| *p == o.origin),
                std::cmp::Reverse(o.recorded_at),
            )
        });
        let ends: Vec<StatedEnd> = said.iter().filter_map(|o| StatedEnd::of_grant(o)).collect();
        let agree = ends
            .windows(2)
            .all(|w| same_end((w[0].end, w[0].zone), (w[1].end, w[1].zone)));
        if !agree {
            contested = true;
            review.push(Review {
                field: "grant_end".to_string(),
                candidates: said
                    .iter()
                    .filter_map(|o| Some((o.origin, o.end?.to_value(), o.recorded_at)))
                    .collect(),
            });
        }
        // the first that states an end, else the first
        let kept = said.iter().find(|o| o.end.is_some()).or(said.first());
        out.extend(kept.map(|g| (*g).clone()));
    }
    (out, contested)
}

/// Access is on hold: asking when the term ends would not say when it comes back.
fn held(access: Option<&Fact>) -> bool {
    access.is_some_and(|f| f.value == FactValue::Access(Access::Suspended))
}

/// One seat's coverage of a product over several resolved purchases: covered by any of them is
/// covered, until the last of those ends.
pub fn combine_coverage(
    resolutions: &[Resolution],
    seat_key: &SeatKey,
    product: &str,
) -> SubjectCoverage {
    let all: Vec<_> = resolutions
        .iter()
        .flat_map(|r| &r.subjects)
        .filter(|s| s.seat_key.as_ref() == Some(seat_key) && s.product == product)
        .map(|s| {
            let standing = Standings {
                coverage: s.coverage,
                until: s.until,
                through: None,
                weak: None,
                pending: false,
            };
            (None, None, standing)
        })
        .collect();
    let joined = join(&all);
    SubjectCoverage {
        seat_key: Some(seat_key.clone()),
        pool: None,
        product: product.to_string(),
        coverage: joined.coverage,
        until: joined.until,
    }
}

/// [`resolve`] over the register's JSON: `{registerVersion, subscription, grants, facts, asOf,
/// purpose}` in, the resolution out.
pub fn resolve_json(input: &Value) -> Result<Value, RegisterError> {
    resolve_value(input).map(|r| r.to_value())
}

/// [`resolve_json`], as a value to combine with others.
pub fn resolve_value(input: &Value) -> Result<Resolution, RegisterError> {
    let m = required(input.as_object(), "register")?;
    if m.get("registerVersion").and_then(Value::as_i64) != Some(REGISTER_VERSION) {
        return Err(RegisterError::UnsupportedVersion);
    }
    fn list<T>(
        m: &Obj,
        key: &'static str,
        read: impl Fn(&Value) -> Result<T, RegisterError>,
    ) -> Result<Vec<T>, RegisterError> {
        match m.get(key) {
            None | Some(Value::Null) => Ok(Vec::new()),
            Some(Value::Array(a)) if a.len() <= 4096 => a.iter().map(read).collect(),
            Some(_) => Err(RegisterError::Bad(key)),
        }
    }
    let subscription = Subscription::read(required(m.get("subscription"), "subscription")?)?;
    let grants = list(m, "grants", Grant::read)?;
    let facts = list(m, "facts", Fact::read)?;
    let as_of = required(optional(m, "asOf", instant)?, "asOf")?;
    let purpose = required(
        optional(m, "purpose", |v| Purpose::from_word(v.as_str()?))?,
        "purpose",
    )?;
    resolve(&subscription, &grants, &facts, as_of, purpose)
}
