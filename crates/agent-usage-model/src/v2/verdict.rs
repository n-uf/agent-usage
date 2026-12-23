//! What a selected meter means, worked out once here so that no reader has to: how full it is
//! ([`Level`]), whether it is used faster than its period passes ([`WindowPace`]), and which of
//! the seat's two main limits stops it now ([`Blocker`]).
//!
//! The thresholds are [`crate::limits`]' and [`crate::pace`]'s. This module says what of a v2
//! meter they are applied to. All of it is a pure function of the selected windows and the time,
//! so what the selection leaves out (a period that is over, an observation more than five seconds
//! ahead) has no verdict either.
//!
//! Every comparison is of the exact quantities and of whole nanoseconds. A float is only what a
//! result shows ([`WindowV2::percent_used`], [`WindowPace::elapsed`]) and decides nothing: 9.95 of
//! 10 is 99.5 percent, and 99.4999999999999999 of 100 is not, though the nearest float is.

use super::select::{Freshness, WindowView};
use super::{words, Cadence, MeterState, Refusal, Timestamp, WindowV2};
use crate::decimal::{nearest_ratio, Decimal};
use crate::limits::{self, LimitKind};
use crate::pace;
use serde_json::{json, Map, Value};
use std::cmp::Ordering;

pub use crate::limits::Level;
pub use crate::pace::Verdict;

/// How much of a meter's limit is used, as a share that is never worked out: only compared.
#[derive(Clone, Copy)]
struct Share {
    /// What is used of the limit, or what is left of it. (Taking what is left from the limit
    /// could need more digits than a [`Decimal`] has.)
    part: Decimal,
    left: bool,
    /// Above zero.
    limit: Decimal,
}

impl Share {
    /// `None` when no limit or no use is known, or there is no cap.
    fn of(w: &WindowV2) -> Option<Share> {
        if w.unlimited || w.state == MeterState::Inapplicable {
            return None;
        }
        let q = &w.quantities;
        let hundred = Decimal::new(100, 0)?;
        let percent = w.unit == "percent";
        let limit = q.limit.or(percent.then_some(hundred))?;
        let (part, left) = match (q.used, q.remaining) {
            // nothing to use: all of it is used
            _ if limit == Decimal::new(0, 0)? => {
                return Some(Share {
                    part: hundred,
                    left: false,
                    limit: hundred,
                });
            }
            // (no record that is read has one)
            _ if limit.is_negative() => return None,
            (Some(used), _) => (used, false),
            (None, Some(left)) => (left, true),
            (None, None) => return None,
        };
        Some(Share { part, left, limit })
    }

    /// How the share stands against `num / den`, exactly. More left than the limit is no use. `den`
    /// is above zero.
    fn against(self, num: i128, den: i128) -> Ordering {
        let part = |num| self.part.cmp_ratio(self.limit, num, den.unsigned_abs());
        let used = if self.left {
            part(den - num).reverse()
        } else {
            part(num)
        };
        match num {
            ..=-1 => Ordering::Greater,
            0 => used.max(Ordering::Equal),
            1.. => used,
        }
    }

    /// So many tenths of a percent, or more.
    fn reaches(self, tenths: u16) -> bool {
        self.against(i128::from(tenths), 1000).is_ge()
    }

    fn is_full(self) -> bool {
        limits::full_by(|tenths| self.reaches(tenths))
    }

    /// In percent, as a float. For showing.
    fn percent(self) -> f64 {
        let used = if self.left {
            self.limit.checked_sub(self.part)
        } else {
            Some(self.part)
        };
        let p = match used {
            Some(used) => used.percent_of(self.limit),
            None => 100.0 - self.part.percent_of(self.limit),
        };
        p.max(0.0)
    }
}

impl WindowV2 {
    /// How much of the limit is used, in percent, whatever the unit; past the limit it is over
    /// 100. A limit of zero leaves nothing to use: 100. `None` when no limit or no use is known,
    /// or there is no cap.
    ///
    /// A number to show. It is rounded to a float, so whether the limit is full, its level and its
    /// pace are not to be worked out from it: the result has them, from the exact quantities.
    pub fn percent_used(&self) -> Option<f64> {
        Share::of(self).map(Share::percent)
    }
}

/// The level of a selected meter: none for an old value.
pub(super) fn level(w: &WindowV2, freshness: Freshness) -> Level {
    match Share::of(w) {
        Some(share) if freshness != Freshness::Stale => {
            limits::level_by(|tenths| share.reaches(tenths))
        }
        _ => Level::None,
    }
}

/// How much of a period has gone, in nanoseconds: `gone` of `period`, which is above zero.
#[derive(Clone, Copy)]
struct Gone {
    gone: i128,
    period: i128,
}

impl Gone {
    /// Of a period of `seconds` that ends at `resets`: nothing when that is farther away than the
    /// period is long.
    fn at(as_of: Timestamp, resets: Timestamp, seconds: u64) -> Option<Gone> {
        let period = i128::from(seconds) * 1_000_000_000;
        let gone = (period - resets.nanos_since(as_of)).clamp(0, period);
        (period > 0).then_some(Gone { gone, period })
    }

    /// In percent: the nearest float.
    fn percent(self) -> f64 {
        nearest_ratio(self.gone.unsigned_abs() * 100, self.period.unsigned_abs())
    }

    /// [`pace::verdict`] of a share, compared exactly.
    fn verdict(self, used: Share) -> Option<Verdict> {
        let Gone { gone, period } = self;
        if gone * 100 < period * i128::from(pace::SHOWN_FROM) || used.is_full() {
            return None;
        }
        // used - gone / period, against points / 100
        Some(pace::verdict_by(|points| {
            used.against(gone * 100 + period * i128::from(points), period * 100)
        }))
    }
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
        let gone = Gone::at(as_of, w.resets_at?, seconds)?;
        Some(WindowPace {
            elapsed: gone.percent(),
            verdict: Share::of(w).and_then(|used| gone.verdict(used)),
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
    let reason = if Share::of(w).is_some_and(Share::is_full) {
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
/// and is not looked at. Resets are compared to the nanosecond, as the selection does.
pub(super) fn blocker(windows: &[WindowView], as_of: Timestamp) -> Option<Blocker> {
    // when a limit ends, an unknown reset after every known one
    let ends = |v: &WindowView| (v.window.resets_at.is_none(), v.window.resets_at);
    let last_of = |k: LimitKind| {
        let mut found: Option<(&WindowView, BlockReason)> = None;
        for v in windows {
            if v.window.id != word(k) || v.window.scope != "all" {
                continue;
            }
            if v.window.resets_at.is_some_and(|t| t <= as_of) {
                continue;
            }
            let Some(reason) = stops(v) else { continue };
            // (two cadences of one meter are two meters)
            if found.map_or(true, |(have, _)| ends(v) > ends(have)) {
                found = Some((v, reason));
            }
        }
        found
    };
    let (five, week) = (last_of(LimitKind::FiveHour), last_of(LimitKind::Week));
    let end = |f: Option<(&WindowView, BlockReason)>| f.map(|(v, _)| ends(v));
    let (window, also) = limits::last_to_reset(end(five), end(week))?;
    let (view, reason) = match window {
        LimitKind::FiveHour => five?,
        LimitKind::Week => week?,
    };
    Some(Blocker {
        window,
        reason,
        refusal: view.window.refusal,
        resets_at: view.window.resets_at,
        also,
        freshness: view.freshness,
    })
}
