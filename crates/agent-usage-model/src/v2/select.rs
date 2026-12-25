//! Picking one answer from the records of several independent writers.
//!
//! [`select_peek`] is a pure function: no file, no clock, no vendor. For each meter it lays out
//! what every writer saw, throws away what cannot be current, groups the rest by period and
//! picks one observation. It never averages, adds or mixes two, and the order in which the
//! records are given never changes the answer.
//!
//! The rules, in the order they apply (`contract/v2/README.md` has them in words):
//!
//! 1. A record of another seat or product, an observation more than five seconds ahead of the
//!    reader's clock, and a period whose reset has passed do not count.
//! 2. Observations belong to one period when their reset instants are within five seconds of
//!    the earliest one. A chain of close instants does not stretch a period.
//! 3. A running meter whose reset nobody knows may be shown with its date for a short while,
//!    and only when nothing better is there.
//! 4. Within a period the newest observation of each source is compared. One dated by its
//!    producer beats a later capture that shows less use of an accumulating meter, and for
//!    Claude also one that is at most a minute later, unless the capture shows more use or a
//!    refusal.

use super::seat::{SeatKey, SeatKind};
use super::verdict::{self, Blocker, Level, WindowPace};
use super::{
    words, Cadence, CheckOutcome, CheckV2, CreditV2, MeterState, PoolBasis, PoolRef, RecordV2,
    ThrottleScope, TimeBasis, Timestamp, VerifiedIdentity, WindowV2, CLOCK_SKEW_SECS,
    RESULT_VERSION,
};
use serde_json::{json, Map, Value};
use std::cmp::Ordering;
use std::collections::BTreeMap;

/// Reset instants this close to the earliest are one period (seconds).
pub const RESET_JITTER_SECS: i64 = 5;
/// The longest a running meter without a known reset is shown (seconds).
pub const UNKNOWN_RESET_SECS: u64 = 300;
/// How much later a capture must be to replace Claude's own dated figure of the same use.
pub const SOURCE_PREFERENCE_SECS: i64 = 60;
/// The longest another writer's busy deadline is believed, from when it checked (seconds).
pub const PEER_BUSY_CAP_SECS: i64 = 600;
/// The longest this writer's own is, so that one bad value cannot stop collection for good.
pub const OWN_BUSY_CAP_SECS: i64 = 7 * 86_400;

/// Who wrote a record.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Origin {
    /// This reader's own.
    Own,
    /// Another program's: believed less far.
    Peer,
}

/// One record to choose from.
#[derive(Clone, Copy, Debug)]
pub struct PeekInput<'a> {
    pub origin: Origin,
    pub record: &'a RecordV2,
}

words! {
    /// How old a value is against the caller's maximum age.
    Freshness { Fresh = "fresh", Stale = "stale" }
}

words! {
    /// Why nobody should act on a value without a person looking.
    Conflict {
        /// A later capture shows less use than the provider's own figure for the same period.
        CaptureRegression = "capture_regression",
        /// Two equally credible observations of one moment disagree.
        ConflictingValues = "conflicting_values",
    }
}

words! {
    /// What a refresh did. A peek is always `not_requested`.
    RefreshDisposition {
        NotRequested = "not_requested",
        /// Evidence that was already there was good enough, another caller's included.
        Reused = "reused",
        /// The source was asked and answered with measurements.
        Refreshed = "refreshed",
        /// The provider's busy deadline has not passed.
        Deferred = "deferred",
        /// Someone else is asking, and the caller's time ran out first.
        InProgress = "in_progress",
        /// The source was asked and gave no measurement; `checks` says why.
        Failed = "failed",
        /// There is no source to ask.
        NoSource = "no_source",
    }
}

/// A selected meter: the observation as it was written, and how old it is.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WindowView {
    pub window: WindowV2,
    pub age_seconds: u64,
    pub freshness: Freshness,
    /// Its period's end is not known: to be shown with its date, never acted on.
    pub display_only: bool,
    pub conflict: Option<Conflict>,
    /// How full it is.
    pub level: Level,
    /// How its use stands against its period, where that can be said.
    pub pace: Option<WindowPace>,
}

impl WindowView {
    /// The meter as the result's JSON.
    pub fn to_value(&self) -> Value {
        let mut m = self.window.to_object();
        m.insert("ageSeconds".into(), json!(self.age_seconds));
        m.insert("freshness".into(), json!(self.freshness.as_str()));
        if self.display_only {
            m.insert("displayOnly".into(), json!(true));
        }
        if let Some(c) = self.conflict {
            m.insert("conflict".into(), json!(c.as_str()));
        }
        m.insert("level".into(), json!(self.level.as_str()));
        if let Some(p) = &self.pace {
            m.insert("pace".into(), p.to_value());
        }
        Value::Object(m)
    }
}

/// A selected balance.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CreditView {
    pub credit: CreditV2,
    pub age_seconds: u64,
    pub freshness: Freshness,
    pub conflict: Option<Conflict>,
}

impl CreditView {
    /// The balance as the result's JSON.
    pub fn to_value(&self) -> Value {
        let mut m = self.credit.to_object();
        m.insert("ageSeconds".into(), json!(self.age_seconds));
        m.insert("freshness".into(), json!(self.freshness.as_str()));
        if let Some(c) = self.conflict {
            m.insert("conflict".into(), json!(c.as_str()));
        }
        Value::Object(m)
    }
}

/// The selected meters and balances.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SnapshotV1 {
    pub windows: Vec<WindowView>,
    pub credits: Vec<CreditView>,
}

/// The answer about one seat and product.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PeekResultV1 {
    /// `None` when the identity was not verified: the result is this caller's own then.
    pub seat_key: Option<SeatKey>,
    pub product: String,
    pub as_of: Timestamp,
    /// `None`: no evidence that can still be shown.
    pub snapshot: Option<SnapshotV1>,
    /// How the writers of what is in `snapshot` knew whose it is: the weakest of their words;
    /// `None`: there is no snapshot, or one of them did not say.
    pub verified_identity: Option<VerifiedIdentity>,
    /// The latest per source, in source-name order.
    pub checks: Vec<CheckV2>,
    pub refresh: RefreshDisposition,
    /// Which of the seat's main limits stops it now, as far as is known.
    pub blocker: Option<Blocker>,
    /// The first conflict in the snapshot.
    pub conflict: Option<Conflict>,
    /// Something in the result must not drive an automated decision. Absence of this is no
    /// permission: a caller still looks at every value's freshness.
    pub withhold_automation: bool,
    pub pool: Option<PoolRef>,
}

impl PeekResultV1 {
    /// The result as `contract/v2/result.schema.json` writes it.
    pub fn to_value(&self) -> Value {
        let mut m = Map::new();
        m.insert("resultVersion".into(), json!(RESULT_VERSION));
        m.insert(
            "seatKey".into(),
            json!(self.seat_key.as_ref().map(SeatKey::as_str)),
        );
        m.insert("product".into(), json!(self.product));
        m.insert("asOf".into(), json!(self.as_of.to_string()));
        let snapshot = self.snapshot.as_ref().map(|s| {
            json!({
                "windows": s.windows.iter().map(WindowView::to_value).collect::<Vec<_>>(),
                "credits": s.credits.iter().map(CreditView::to_value).collect::<Vec<_>>(),
            })
        });
        m.insert("snapshot".into(), json!(snapshot));
        if let Some(v) = self.verified_identity {
            m.insert("verifiedIdentity".into(), json!(v.as_str()));
        }
        m.insert(
            "checks".into(),
            self.checks.iter().map(CheckV2::to_value).collect(),
        );
        m.insert("refresh".into(), json!(self.refresh.as_str()));
        m.insert(
            "blocker".into(),
            json!(self.blocker.as_ref().map(Blocker::to_value)),
        );
        if let Some(c) = self.conflict {
            m.insert("conflict".into(), json!(c.as_str()));
        }
        if self.withhold_automation {
            m.insert("automatedActionAllowed".into(), json!(false));
        }
        if let Some(p) = &self.pool {
            m.insert("pool".into(), p.to_value());
        }
        Value::Object(m)
    }

    /// The age of the newest observation, meters and balances alike.
    pub fn newest_age(&self) -> Option<u64> {
        let s = self.snapshot.as_ref()?;
        let ages = s.windows.iter().map(|w| w.age_seconds);
        ages.chain(s.credits.iter().map(|c| c.age_seconds)).min()
    }
}

/// The selection over records whose writers are not known to be this reader: each is believed
/// as far as another program's is. See [`select_peek_from`].
pub fn select_peek(
    records: &[RecordV2],
    seat_key: &SeatKey,
    product: &str,
    as_of: Timestamp,
    max_age_secs: u64,
) -> PeekResultV1 {
    let inputs: Vec<PeekInput> = records
        .iter()
        .map(|record| PeekInput {
            origin: Origin::Peer,
            record,
        })
        .collect();
    select_peek_from(&inputs, seat_key, product, as_of, max_age_secs)
}

/// The selection. See the module's rules.
///
/// A key made on this machine only ([`SeatKind::Local`]) takes no evidence from other programs,
/// and its result is never one to act on by itself.
pub fn select_peek_from(
    inputs: &[PeekInput],
    seat_key: &SeatKey,
    product: &str,
    as_of: Timestamp,
    max_age_secs: u64,
) -> PeekResultV1 {
    let inputs = applicable(inputs, seat_key, product);
    let windows = select_windows(&inputs, product, as_of, max_age_secs);
    let credits = select_credits(&inputs, as_of, max_age_secs);
    let conflict = windows
        .iter()
        .find_map(|w| w.conflict)
        .or_else(|| credits.iter().find_map(|c| c.conflict));
    let display_only = windows.iter().any(|w| w.display_only);
    let blocker = verdict::blocker(&windows, as_of);
    PeekResultV1 {
        seat_key: Some(seat_key.clone()),
        product: product.to_string(),
        as_of,
        verified_identity: weakest_identity(&inputs, &windows, &credits),
        snapshot: (!windows.is_empty() || !credits.is_empty())
            .then_some(SnapshotV1 { windows, credits }),
        checks: select_checks(&inputs, as_of),
        refresh: RefreshDisposition::NotRequested,
        blocker,
        conflict,
        withhold_automation: conflict.is_some()
            || display_only
            || seat_key.kind() == SeatKind::Local,
        pool: select_pool(&inputs),
    }
}

/// The weakest word on identity among the records that hold something of what was selected. It is
/// looked at after the selection, which it does not change.
fn weakest_identity(
    inputs: &[PeekInput],
    windows: &[WindowView],
    credits: &[CreditView],
) -> Option<VerifiedIdentity> {
    inputs
        .iter()
        .map(|i| i.record)
        .filter(|r| {
            windows.iter().any(|v| r.windows.contains(&v.window))
                || credits.iter().any(|v| r.credits.contains(&v.credit))
        })
        .map(|r| r.verified_identity)
        .min()
        .flatten()
}

/// Until when `source` is not to be asked, a manual request included: the latest busy deadline
/// that the source itself, or the whole quota domain, is under.
pub fn throttle_until(
    inputs: &[PeekInput],
    seat_key: &SeatKey,
    product: &str,
    source: &str,
    as_of: Timestamp,
) -> Option<Timestamp> {
    let inputs = applicable(inputs, seat_key, product);
    let checks = valid_checks(&inputs, as_of);
    deadlines(&checks, as_of)
        .into_iter()
        .filter(|(c, _)| c.source == source || c.throttle_scope == ThrottleScope::QuotaDomain)
        .map(|(_, t)| t)
        .max()
}

fn applicable<'a>(
    inputs: &[PeekInput<'a>],
    seat_key: &SeatKey,
    product: &str,
) -> Vec<PeekInput<'a>> {
    let local = seat_key.kind() == SeatKind::Local;
    inputs
        .iter()
        .filter(|i| i.record.seat_key == *seat_key && i.record.product == product)
        .filter(|i| i.origin == Origin::Own || !local)
        .copied()
        .collect()
}

fn from_the_future(t: Timestamp, as_of: Timestamp) -> bool {
    t > as_of.plus(CLOCK_SKEW_SECS)
}

fn age(observed: Timestamp, as_of: Timestamp) -> u64 {
    u64::try_from(as_of.secs_since(observed)).unwrap_or(0)
}

impl Freshness {
    /// Of a value `age` seconds old, for a caller that takes nothing `max_age` old or older.
    pub fn of(age: u64, max_age: u64) -> Freshness {
        if age < max_age {
            Freshness::Fresh
        } else {
            Freshness::Stale
        }
    }
}

/// The declared preference among sources that saw one meter at one moment. A source not named
/// here comes after all of these, by its name.
const SOURCE_RANK: [&str; 6] = [
    "subscription_api",
    "provider_api",
    "status_line",
    "claude_code",
    "codex_sessions",
    "antigravity_cli",
];

fn source_rank(source: &str) -> (usize, &str) {
    let at = SOURCE_RANK.iter().position(|s| *s == source);
    (at.unwrap_or(SOURCE_RANK.len()), source)
}

// -- meters --------------------------------------------------------------------------------------

/// Newest first; then the better source, more use, less left, a refusal, and the text: a total
/// order, so that the records' order cannot matter.
///
/// Each step compares one key of `a` with the same key of `b`, a quantity that is not known after
/// every one that is. (`Quantities::compare_use` is for a pair and no step here: it uses `used`
/// for one pair and `remaining` for the next, and three entries can then go round in a circle.)
fn window_order(a: &WindowV2, b: &WindowV2) -> Ordering {
    let left = |w: &WindowV2| (w.quantities.remaining.is_none(), w.quantities.remaining);
    b.observed_at
        .cmp(&a.observed_at)
        .then_with(|| source_rank(&a.source).cmp(&source_rank(&b.source)))
        .then_with(|| b.quantities.use_of().cmp(&a.quantities.use_of()))
        .then_with(|| left(a).cmp(&left(b)))
        .then_with(|| b.refusal.is_some().cmp(&a.refusal.is_some()))
        .then_with(|| a.to_value().to_string().cmp(&b.to_value().to_string()))
}

/// Whether `a` is the one to keep of two observations of a shared meter.
pub(super) fn better(a: &WindowV2, b: &WindowV2) -> bool {
    window_order(a, b) == Ordering::Less
}

type MeterKey<'a> = (&'a str, &'a str, &'a Cadence, &'a str, Option<&'a str>);

fn select_windows(
    inputs: &[PeekInput],
    product: &str,
    as_of: Timestamp,
    max_age: u64,
) -> Vec<WindowView> {
    let mut meters: BTreeMap<MeterKey, Vec<&WindowV2>> = BTreeMap::new();
    for w in inputs.iter().flat_map(|i| &i.record.windows) {
        if !from_the_future(w.observed_at, as_of) {
            let key = (
                w.id.as_str(),
                w.scope.as_str(),
                &w.cadence,
                w.unit.as_str(),
                w.currency.as_deref(),
            );
            meters.entry(key).or_default().push(w);
        }
    }
    meters
        .into_values()
        .filter_map(|candidates| select_window(candidates, product, as_of, max_age))
        .collect()
}

/// Observations of one period of one meter.
struct Period<'a> {
    observations: Vec<&'a WindowV2>,
    /// When it ends is known, or there is nothing to end.
    bounded: bool,
}

/// The meter's periods that may still be shown.
fn live_periods<'a>(
    candidates: Vec<&'a WindowV2>,
    as_of: Timestamp,
    max_age: u64,
) -> Vec<Period<'a>> {
    let mut by_id: BTreeMap<&str, Vec<&WindowV2>> = BTreeMap::new();
    let mut by_reset: Vec<(Timestamp, &WindowV2)> = Vec::new();
    let mut endless: Vec<&WindowV2> = Vec::new();
    let mut unknown: Vec<&WindowV2> = Vec::new();
    for w in candidates {
        if w.state != MeterState::Active || w.cadence == Cadence::Steady {
            endless.push(w);
        } else if let Some(id) = &w.period_id {
            by_id.entry(id).or_default().push(w);
        } else if let Some(reset) = w.resets_at {
            by_reset.push((reset, w));
        } else {
            unknown.push(w);
        }
    }
    let mut out = Vec::new();
    for (_, observations) in by_id {
        match observations.iter().filter_map(|w| w.resets_at).min() {
            Some(end) if end <= as_of => {}
            Some(_) => out.push(Period {
                observations,
                bounded: true,
            }),
            None => unknown.extend(observations),
        }
    }
    by_reset.sort_by_key(|(reset, _)| *reset);
    let mut rest = by_reset.as_slice();
    while let Some((anchor, _)) = rest.first() {
        let end = anchor.plus(RESET_JITTER_SECS);
        let n = rest.partition_point(|(reset, _)| *reset <= end);
        // the whole group ends when its earliest member does
        if *anchor > as_of {
            out.push(Period {
                observations: rest[..n].iter().map(|(_, w)| *w).collect(),
                bounded: true,
            });
        }
        rest = &rest[n..];
    }
    if !endless.is_empty() {
        out.push(Period {
            observations: endless,
            bounded: true,
        });
    }
    let shown_for = max_age.min(UNKNOWN_RESET_SECS);
    // each on its own: with no known reset, two of them are not known to be one period
    out.extend(
        unknown
            .into_iter()
            .filter(|w| age(w.observed_at, as_of) < shown_for)
            .map(|w| Period {
                observations: vec![w],
                bounded: false,
            }),
    );
    out
}

fn select_window(
    candidates: Vec<&WindowV2>,
    product: &str,
    as_of: Timestamp,
    max_age: u64,
) -> Option<WindowView> {
    let mut periods = live_periods(candidates, as_of, max_age);
    for p in &mut periods {
        p.observations.sort_by(|a, b| window_order(a, b));
    }
    // one with a known end first, then the one seen last
    let period = periods.into_iter().min_by(|a, b| {
        b.bounded
            .cmp(&a.bounded)
            .then_with(|| window_order(a.observations[0], b.observations[0]))
    })?;
    let (chosen, conflict) = choose(&period, product);
    let age = age(chosen.observed_at, as_of);
    let freshness = Freshness::of(age, max_age);
    Some(WindowView {
        window: chosen.clone(),
        age_seconds: age,
        freshness,
        display_only: !period.bounded,
        conflict,
        level: verdict::level(chosen, freshness),
        pace: WindowPace::of(chosen, freshness, as_of),
    })
}

/// The observation that stands for a period (its observations are newest first).
fn choose<'a>(period: &Period<'a>, product: &str) -> (&'a WindowV2, Option<Conflict>) {
    let newest = |basis: TimeBasis| {
        period
            .observations
            .iter()
            .copied()
            .find(|w| w.time_basis == basis)
    };
    let (chosen, regressed) = match (newest(TimeBasis::Source), newest(TimeBasis::Capture)) {
        (Some(dated), Some(capture)) if capture.observed_at > dated.observed_at => {
            prefer(dated, capture, product)
        }
        (Some(dated), _) => (dated, false),
        (None, Some(capture)) => (capture, false),
        (None, None) => (period.observations[0], false),
    };
    if regressed {
        return (chosen, Some(Conflict::CaptureRegression));
    }
    let disputed = period.observations.iter().any(|w| {
        w.observed_at == chosen.observed_at
            && w.time_basis == chosen.time_basis
            && w.source == chosen.source
            && (w.quantities != chosen.quantities || w.refusal != chosen.refusal)
    });
    (chosen, disputed.then_some(Conflict::ConflictingValues))
}

/// Between the producer's dated figure and a later capture: which one, and whether the capture
/// went back on it.
fn prefer<'a>(dated: &'a WindowV2, capture: &'a WindowV2, product: &str) -> (&'a WindowV2, bool) {
    let running = dated.state == MeterState::Active && capture.state == MeterState::Active;
    let order = capture.quantities.compare_use(&dated.quantities);
    if order == Some(Ordering::Greater) || (capture.refusal.is_some() && dated.refusal.is_none()) {
        return (capture, false);
    }
    if running && dated.cadence.accumulates() && order == Some(Ordering::Less) {
        return (dated, true);
    }
    let soon = capture.observed_at <= dated.observed_at.plus(SOURCE_PREFERENCE_SECS);
    if running && soon && product == crate::claude::oauth_account::PRODUCT {
        return (dated, false);
    }
    (capture, false)
}

// -- balances ------------------------------------------------------------------------------------

/// Newest first; then the dated one, the better source and the text: a total order, key by key as
/// [`window_order`]'s.
fn credit_order(a: &CreditV2, b: &CreditV2) -> Ordering {
    b.observed_at
        .cmp(&a.observed_at)
        .then_with(|| a.time_basis.cmp(&b.time_basis))
        .then_with(|| source_rank(&a.source).cmp(&source_rank(&b.source)))
        .then_with(|| a.to_value().to_string().cmp(&b.to_value().to_string()))
}

/// The newest observation of each balance. A top-up lowers what is used, so less use than
/// before is no contradiction here.
fn select_credits(inputs: &[PeekInput], as_of: Timestamp, max_age: u64) -> Vec<CreditView> {
    type Key<'a> = (&'a str, &'a str, &'a str, Option<&'a str>);
    let mut balances: BTreeMap<Key, Vec<&CreditV2>> = BTreeMap::new();
    for c in inputs.iter().flat_map(|i| &i.record.credits) {
        let expired = c.expires_at.is_some_and(|t| t <= as_of);
        if !expired && !from_the_future(c.observed_at, as_of) {
            let key = (
                c.id.as_str(),
                c.scope.as_str(),
                c.unit.as_str(),
                c.currency.as_deref(),
            );
            balances.entry(key).or_default().push(c);
        }
    }
    balances
        .into_values()
        .filter_map(|mut candidates| {
            candidates.sort_by(|a, b| credit_order(a, b));
            let chosen = *candidates.first()?;
            let disputed = candidates.iter().any(|c| {
                c.observed_at == chosen.observed_at
                    && c.time_basis == chosen.time_basis
                    && c.source == chosen.source
                    && (c.quantities != chosen.quantities
                        || (c.enabled, c.exhausted) != (chosen.enabled, chosen.exhausted))
            });
            let age = age(chosen.observed_at, as_of);
            Some(CreditView {
                credit: chosen.clone(),
                age_seconds: age,
                freshness: Freshness::of(age, max_age),
                conflict: disputed.then_some(Conflict::ConflictingValues),
            })
        })
        .collect()
}

// -- checks --------------------------------------------------------------------------------------

type OriginCheck<'a> = (Origin, &'a CheckV2);

/// The checks that count: none from the future, and no other user's own trouble with access.
fn valid_checks<'a>(inputs: &[PeekInput<'a>], as_of: Timestamp) -> Vec<OriginCheck<'a>> {
    inputs
        .iter()
        .flat_map(|i| i.record.checks.iter().map(move |c| (i.origin, c)))
        .filter(|(origin, c)| *origin == Origin::Own || !c.outcome.is_local())
        .filter(|(_, c)| !from_the_future(c.checked_at, as_of))
        .collect()
}

/// The busy deadlines in force, each no longer than its writer is believed. A success of the
/// same source after the busy answer ends it, though another program's word does not end this
/// writer's own.
fn deadlines<'a>(checks: &[OriginCheck<'a>], as_of: Timestamp) -> Vec<(&'a CheckV2, Timestamp)> {
    checks
        .iter()
        .filter_map(|(origin, c)| {
            let cap = match origin {
                Origin::Own => OWN_BUSY_CAP_SECS,
                Origin::Peer => PEER_BUSY_CAP_SECS,
            };
            let until = c.next_try_at?.min(c.checked_at.plus(cap));
            let answered = checks.iter().any(|(o, later)| {
                later.source == c.source
                    && later.outcome == CheckOutcome::Ok
                    && later.checked_at > c.checked_at
                    && (*o == Origin::Own || *origin == Origin::Peer)
            });
            (until > as_of && !answered).then_some((*c, until))
        })
        .collect()
}

fn select_checks(inputs: &[PeekInput], as_of: Timestamp) -> Vec<CheckV2> {
    let checks = valid_checks(inputs, as_of);
    let deadlines = deadlines(&checks, as_of);
    let mut latest: BTreeMap<&str, &CheckV2> = BTreeMap::new();
    let order = |a: &CheckV2, b: &CheckV2| {
        b.checked_at
            .cmp(&a.checked_at)
            .then_with(|| a.outcome.cmp(&b.outcome))
            .then_with(|| a.to_value().to_string().cmp(&b.to_value().to_string()))
    };
    for (_, c) in &checks {
        latest
            .entry(c.source.as_str())
            .and_modify(|have| {
                if order(c, have) == Ordering::Less {
                    *have = c;
                }
            })
            .or_insert(c);
    }
    latest
        .into_values()
        .map(|c| {
            let deadline = deadlines
                .iter()
                .filter(|(d, _)| d.source == c.source)
                .map(|(d, until)| (*until, d.throttle_scope))
                .max();
            CheckV2 {
                next_try_at: deadline.map(|(until, _)| until),
                throttle_scope: deadline.map_or(ThrottleScope::Source, |(_, scope)| scope),
                ..c.clone()
            }
        })
        .collect()
}

/// The pool the records name: verified only when every one that names a pool names the same
/// and calls it verified.
fn select_pool(inputs: &[PeekInput]) -> Option<PoolRef> {
    let mut pools: Vec<&PoolRef> = inputs
        .iter()
        .filter_map(|i| i.record.pool.as_ref())
        .collect();
    pools.sort();
    pools.dedup();
    let first = (*pools.first()?).clone();
    Some(if pools.len() == 1 {
        first
    } else {
        PoolRef {
            basis: PoolBasis::Suspected,
            ..first
        }
    })
}
