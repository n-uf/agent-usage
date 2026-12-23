//! What a selected meter means, worked out once here so that no reader has to: how full it is
//! ([`Level`]), whether it is used faster than its period passes ([`WindowPace`]), and which of
//! the seat's two main limits stops it now ([`Blocker`]).
//!
//! The thresholds are [`crate::limits`]' and [`crate::pace`]'s. This module says what of a v2
//! meter they are applied to. All of it is a pure function of the selected windows and the time,
//! so what the selection leaves out (a period that is over, an observation more than five seconds
//! ahead) has no verdict either.

use super::select::{Freshness, WindowView};
use super::{words, Cadence, MeterState, Refusal, Timestamp, WindowV2};
use crate::decimal::Decimal;
use crate::limits::{self, LimitKind};
use crate::pace;
use serde_json::{json, Map, Value};

pub use crate::limits::Level;
pub use crate::pace::Verdict;

impl WindowV2 {
    /// How much of the limit is used, in percent, whatever the unit; past the limit it is over
    /// 100. A limit of zero leaves nothing to use: 100. `None` when no limit or no use is known,
    /// or there is no cap.
    pub fn percent_used(&self) -> Option<f64> {
        if self.unlimited || self.state == MeterState::Inapplicable {
            return None;
        }
        let q = &self.quantities;
        let hundred = Decimal::new(100, 0)?;
        let percent = self.unit == "percent";
        let limit = q.limit.or(percent.then_some(hundred))?;
        if limit == Decimal::new(0, 0)? {
            return Some(100.0);
        }
        let used = q.use_of().or_else(|| limit.checked_sub(q.remaining?))?;
        let p = used.to_f64() * 100.0 / limit.to_f64();
        p.is_finite().then(|| p.max(0.0))
    }
}

/// The level of a selected meter: none for an old value.
pub(super) fn level(w: &WindowV2, freshness: Freshness) -> Level {
    limits::level(w.percent_used(), freshness == Freshness::Stale)
}

/// How a meter's use stands against its period.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct WindowPace {
    // private, so that it is always a number: `Eq` holds
    elapsed: f64,
    verdict: Option<Verdict>,
}

impl Eq for WindowPace {}

impl WindowPace {
    /// The pace of a selected meter. `None` for an old value, and for a meter whose period has no
    /// known end or no fixed length (a calendar month, a steady meter).
    pub(super) fn of(w: &WindowV2, freshness: Freshness, as_of: Timestamp) -> Option<WindowPace> {
        let seconds = match w.cadence {
            Cadence::Rolling { seconds } | Cadence::Fixed { seconds } => seconds,
            Cadence::CalendarMonth { .. } | Cadence::Steady => return None,
        };
        if freshness == Freshness::Stale {
            return None;
        }
        let resets = w.resets_at.map(Timestamp::epoch);
        let elapsed = pace::elapsed(resets, seconds as f64, as_of.epoch())?;
        Some(WindowPace {
            elapsed,
            verdict: pace::verdict(w.percent_used(), Some(elapsed), false),
        })
    }

    /// How much of the period has gone, 0 to 100.
    pub fn elapsed(&self) -> f64 {
        self.elapsed
    }

    /// `None`: nothing to say (no known use, a full limit, the period's first percent).
    pub fn verdict(&self) -> Option<Verdict> {
        self.verdict
    }

    /// The pace as the result's JSON.
    pub fn to_value(&self) -> Value {
        let mut m = Map::new();
        m.insert("elapsed".into(), json!(self.elapsed));
        if let Some(v) = self.verdict {
            m.insert("verdict".into(), json!(v.as_str()));
        }
        Value::Object(m)
    }
}

words! {
    /// Why a limit stops the seat.
    BlockReason {
        /// It is used up: 100% as a person reads it.
        Full = "full",
        /// The provider refuses its use though the number shows less.
        Refused = "refused",
    }
}

/// The limit that stops the seat now.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Blocker {
    pub window: LimitKind,
    pub reason: BlockReason,
    /// The provider's own reason, when it gave one.
    pub refusal: Option<Refusal>,
    /// `None`: not known.
    pub resets_at: Option<Timestamp>,
    /// The other main limit, when it stops the seat too.
    pub also: Option<LimitKind>,
    /// The age of the reading behind it.
    pub freshness: Freshness,
}

/// The meter's id, which is the wire's word for the limit.
fn word(k: LimitKind) -> &'static str {
    match k {
        LimitKind::FiveHour => "five_hour",
        LimitKind::Week => "weekly",
    }
}

impl Blocker {
    /// The blocker as the result's JSON.
    pub fn to_value(&self) -> Value {
        let mut m = Map::new();
        m.insert("window".into(), json!(word(self.window)));
        m.insert("reason".into(), json!(self.reason.as_str()));
        if let Some(r) = self.refusal {
            m.insert("refusal".into(), json!(r.as_str()));
        }
        if let Some(t) = self.resets_at {
            m.insert("resetsAt".into(), json!(t.to_string()));
        }
        if let Some(k) = self.also {
            m.insert("also".into(), json!(word(k)));
        }
        m.insert("freshness".into(), json!(self.freshness.as_str()));
        Value::Object(m)
    }
}

/// Whether a selected meter stops the seat, and why.
///
/// An old reading still does while its period is known to run on and use only accumulates in it:
/// what was full stays full until the reset. Any other old reading may have changed since.
fn stops(v: &WindowView) -> Option<BlockReason> {
    let w = &v.window;
    let reason = if limits::is_full(w.percent_used()) {
        BlockReason::Full
    } else if w.refusal.is_some() && w.state != MeterState::Inapplicable {
        BlockReason::Refused
    } else {
        return None;
    };
    let lasts = w.resets_at.is_some() && w.cadence.accumulates();
    (v.freshness == Freshness::Fresh || lasts).then_some(reason)
}

/// Which of the seat's two main limits (`five_hour` and `weekly` for all of its use) stops it: of
/// two, the one that resets last, an unknown reset being last and a tie the week's
/// ([`limits::blocker`]). A model's or a group's own limit stops no more than that model or group,
/// and is not looked at.
pub(super) fn blocker(windows: &[WindowView], as_of: Timestamp) -> Option<Blocker> {
    let last_of = |k: LimitKind| {
        let mut found: Option<(&WindowView, BlockReason)> = None;
        for v in windows {
            if v.window.id != word(k) || v.window.scope != "all" {
                continue;
            }
            let Some(reason) = stops(v) else { continue };
            // (two cadences of one meter are two meters)
            let ends = |v: &WindowView| (v.window.resets_at.is_none(), v.window.resets_at);
            if found.map_or(true, |(have, _)| ends(v) > ends(have)) {
                found = Some((v, reason));
            }
        }
        found
    };
    let (five, week) = (last_of(LimitKind::FiveHour), last_of(LimitKind::Week));
    let used = |f: Option<(&WindowView, BlockReason)>| f.map(|_| 100.0);
    let resets = |f: Option<(&WindowView, BlockReason)>| {
        f.and_then(|(v, _)| v.window.resets_at)
            .map(Timestamp::epoch)
    };
    let holds = limits::blocker(
        used(five),
        resets(five),
        used(week),
        resets(week),
        as_of.epoch(),
    )?;
    let (view, reason) = match holds.kind {
        LimitKind::FiveHour => five?,
        LimitKind::Week => week?,
    };
    Some(Blocker {
        window: holds.kind,
        reason,
        refusal: view.window.refusal,
        resets_at: view.window.resets_at,
        also: holds.also_full,
        freshness: view.freshness,
    })
}
