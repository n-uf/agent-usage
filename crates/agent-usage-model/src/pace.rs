//! The pace of a limit: how fast it rises and when it would fill, and whether it is used faster
//! than its window passes.
//!
//! Port of cl_audit's `LimitHistory.pace` and `PaceMark.holds`. A pace is a least-squares line
//! through a limit's readings of the newest reset window: the last 5 hours for the 5-hour
//! limit, the last 24 hours for the week.
//!
//! [`elapsed`] and [`verdict`] need one reading only. They port cl_kit's `Pace`: the share of the
//! window gone against the share of the limit used.

use crate::limits::{is_full, LimitKind};
use crate::time::Epoch;
use std::cmp::Ordering;

/// One good reading of a profile's two limits.
#[derive(Clone, Debug, PartialEq)]
pub struct LimitSnapshot {
    pub at: Epoch,
    pub five: Option<f64>,
    pub five_resets: Option<Epoch>,
    pub week: Option<f64>,
    pub week_resets: Option<Epoch>,
    /// A short hash of the account the numbers belong to: readings of another account are never
    /// taken for a rise.
    pub who: Option<String>,
}

impl LimitSnapshot {
    fn percent(&self, k: LimitKind) -> Option<f64> {
        match k {
            LimitKind::FiveHour => self.five,
            LimitKind::Week => self.week,
        }
    }

    fn resets(&self, k: LimitKind) -> Option<Epoch> {
        match k {
            LimitKind::FiveHour => self.five_resets,
            LimitKind::Week => self.week_resets,
        }
    }
}

/// Where a limit is heading at its present rate.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Pace {
    pub limit: LimitKind,
    pub percent_now: f64,
    /// Points an hour: the slope of the line.
    pub per_hour: f64,
    /// How many readings the line went through.
    pub points: usize,
    /// The time they cover, in seconds.
    pub span: f64,
    /// At this rate, not capped (130 means "30 points over").
    pub projected_at_reset: f64,
    pub resets: Epoch,
    /// When it reaches 100% at this rate; `None` when it does not before the reset.
    pub reaches_at: Option<Epoch>,
}

/// The readings used: the window of readings and the least time they must cover.
fn basis(k: LimitKind) -> (f64, f64) {
    match k {
        LimitKind::Week => (24.0 * 3600.0, 3.0 * 3600.0),
        LimitKind::FiveHour => (5.0 * 3600.0, 15.0 * 60.0),
    }
}

/// At least this many readings.
pub const MIN_POINTS: usize = 3;
/// None if the newest reading is older than this (seconds).
pub const STALE_AFTER: f64 = 30.0 * 60.0;
/// Two reset times this close (seconds) are one reset: Anthropic's wobble.
pub const SAME_RESET_WITHIN: f64 = 600.0;

fn same_reset(a: Option<Epoch>, b: Option<Epoch>) -> bool {
    match (a, b) {
        (None, None) => true,
        (Some(x), Some(y)) => (x - y).abs() < SAME_RESET_WITHIN,
        _ => false,
    }
}

/// The readings of the newest one's account and of the same reset window of `k`.
fn same_window(list: &[LimitSnapshot], k: LimitKind) -> Vec<&LimitSnapshot> {
    let Some(last) = list.last() else {
        return Vec::new();
    };
    list.iter()
        .filter(|s| {
            s.who == last.who && same_reset(s.resets(k), last.resets(k)) && s.percent(k).is_some()
        })
        .collect()
}

/// The pace of limit `k` at `now`, from readings oldest first.
///
/// `None`: too little data (under 3 readings, or they cover less than 15 minutes for the 5-hour
/// window and 3 hours for the week), no reset time, the reset passed, the newest reading is
/// older than 30 minutes, or the limit is full already. A limit that is not rising has
/// `reaches_at` `None` and the slope as is.
pub fn pace(list: &[LimitSnapshot], k: LimitKind, now: Epoch) -> Option<Pace> {
    let win = same_window(list, k);
    let last = *win.last()?;
    let now_pct = last.percent(k)?;
    let resets = last.resets(k)?;
    if !(resets > now && now - last.at <= STALE_AFTER && now_pct < 100.0) {
        return None;
    }
    let (window, min_span) = basis(k);
    let pts: Vec<&LimitSnapshot> = win
        .iter()
        .copied()
        .filter(|s| s.at >= last.at - window)
        .collect();
    let first = *pts.first()?;
    if pts.len() < MIN_POINTS || last.at - first.at < min_span {
        return None;
    }
    // least squares: percent against hours since the first reading
    let xs: Vec<f64> = pts.iter().map(|s| (s.at - first.at) / 3600.0).collect();
    let ys: Vec<f64> = pts.iter().map(|s| s.percent(k).unwrap_or(0.0)).collect();
    let n = pts.len() as f64;
    let mx = xs.iter().sum::<f64>() / n;
    let my = ys.iter().sum::<f64>() / n;
    let sxx: f64 = xs.iter().map(|x| (x - mx) * (x - mx)).sum();
    if sxx <= 0.0 {
        return None;
    }
    let slope = xs
        .iter()
        .zip(&ys)
        .map(|(x, y)| (x - mx) * (y - my))
        .sum::<f64>()
        / sxx;
    let hours_left = (resets - now) / 3600.0;
    let at_reset = now_pct + slope.max(0.0) * hours_left;
    let reaches_at =
        (slope > 0.01 && at_reset >= 100.0).then(|| now + (100.0 - now_pct) / slope * 3600.0);
    Some(Pace {
        limit: k,
        percent_now: now_pct,
        per_hour: slope,
        points: pts.len(),
        span: last.at - first.at,
        projected_at_reset: at_reset,
        resets,
        reaches_at,
    })
}

/// Where a limit is heading, as the card draws it: its percent at the reset (it may pass 100)
/// and when it reaches 100%, with the reset it was worked out against.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct PaceMark {
    pub projected: f64,
    pub reaches: Option<Epoch>,
    pub resets: Option<Epoch>,
}

impl PaceMark {
    /// The mark is drawn only for the limit it was worked out for: the limit has a percent, the
    /// reset is the same one (within ten minutes) and still ahead, and the time it fills, if
    /// any, is too.
    pub fn holds(&self, percent: Option<f64>, limit_resets: Option<Epoch>, at: Epoch) -> bool {
        let (Some(_), Some(mine), Some(theirs)) = (percent, self.resets, limit_resets) else {
            return false;
        };
        if !(theirs > at && (mine - theirs).abs() < SAME_RESET_WITHIN) {
            return false;
        }
        self.reaches.map_or(true, |r| r > at)
    }

    /// Past the end of the bar.
    pub fn over(&self) -> bool {
        self.projected >= 100.0
    }
}

/// How much of a window of `window` seconds that ends at `resets` has gone at `now`, 0 to 100. A
/// reset that passed is 100, one farther away than the window is long is 0. `None` without a
/// reset, or for a length that is none.
pub fn elapsed(resets: Option<Epoch>, window: f64, now: Epoch) -> Option<f64> {
    let resets = resets?;
    if !(window > 0.0 && window.is_finite()) {
        return None;
    }
    let gone = (window - (resets - now)) * 100.0 / window;
    gone.is_finite().then(|| gone.clamp(0.0, 100.0))
}

/// Where the share used stands against the share of the window gone. Ordered by how fast the
/// limit is used.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Verdict {
    /// Room to spare.
    Spare,
    OnPace,
    /// Used faster than the window passes.
    Ahead,
}

impl Verdict {
    /// The word on the wire.
    pub fn as_str(self) -> &'static str {
        match self {
            Verdict::Spare => "spare",
            Verdict::OnPace => "on_pace",
            Verdict::Ahead => "ahead",
        }
    }
}

const MARGIN: i8 = 10;
/// Points apart that still count as on pace.
pub const PACE_MARGIN: f64 = MARGIN as f64;
/// [`PACE_SHOWN_FROM`] as a whole number.
pub(crate) const SHOWN_FROM: i8 = 1;
/// A window that has only just begun says nothing: the least share gone (percent).
pub const PACE_SHOWN_FROM: f64 = SHOWN_FROM as f64;

/// The pace of a limit at `used` percent with `elapsed` percent of its window gone: within ten
/// points (ten itself too) it is on pace. `None` when there is nothing to say: a number that is
/// missing or old (`stale`), the window's first percent, or a limit that is full, where only the
/// time to the reset matters.
pub fn verdict(used: Option<f64>, elapsed: Option<f64>, stale: bool) -> Option<Verdict> {
    let (used, elapsed) = (used?, elapsed?);
    let known = !used.is_nan() && !elapsed.is_nan();
    if stale || !known || elapsed < PACE_SHOWN_FROM || is_full(Some(used)) {
        return None;
    }
    let ahead_by = used - elapsed;
    // (two infinities have no difference: on pace)
    Some(verdict_by(|points| {
        let points = f64::from(points);
        ahead_by.partial_cmp(&points).unwrap_or(Ordering::Equal)
    }))
}

/// [`verdict`]'s rule for shares of any form: `ahead_by` says how the points that the use is ahead
/// of the window (below zero: behind) stand against so many.
pub(crate) fn verdict_by(ahead_by: impl Fn(i8) -> Ordering) -> Verdict {
    if ahead_by(MARGIN).is_gt() {
        Verdict::Ahead
    } else if ahead_by(-MARGIN).is_lt() {
        Verdict::Spare
    } else {
        Verdict::OnPace
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_window_gone_is_held_between_its_ends() {
        let gone = |left: f64| elapsed(Some(1000.0 + left), 200.0, 1000.0);
        assert_eq!(gone(200.0), Some(0.0));
        assert_eq!(gone(138.0), Some(31.0));
        assert_eq!(gone(0.0), Some(100.0));
        assert_eq!(gone(-5.0), Some(100.0));
        assert_eq!(gone(900.0), Some(0.0));
        assert_eq!(elapsed(None, 200.0, 1000.0), None);
        for window in [0.0, -1.0, f64::NAN, f64::INFINITY] {
            assert_eq!(elapsed(Some(1100.0), window, 1000.0), None);
        }
    }

    #[test]
    fn a_verdict_is_ten_points_either_way() {
        use Verdict::{Ahead, OnPace, Spare};
        for (used, gone, want) in [
            (38.0, 31.0, Some(OnPace)),
            (22.0, 64.0, Some(Spare)),
            (71.0, 48.0, Some(Ahead)),
            (50.0, 40.0, Some(OnPace)),
            (50.1, 40.0, Some(Ahead)),
            (30.0, 40.0, Some(OnPace)),
            (29.9, 40.0, Some(Spare)),
            // the window's first percent, and a limit that reads 100
            (5.0, 0.9, None),
            (5.0, 1.0, Some(OnPace)),
            (99.4, 50.0, Some(Ahead)),
            (99.5, 50.0, None),
        ] {
            let got = verdict(Some(used), Some(gone), false);
            assert_eq!(got, want, "{used} used, {gone} gone");
            assert_eq!(verdict(Some(used), Some(gone), true), None, "old");
        }
        assert_eq!(verdict(None, Some(31.0), false), None);
        assert_eq!(verdict(Some(38.0), None, false), None);
    }

    fn snap(at: f64, five: f64) -> LimitSnapshot {
        LimitSnapshot {
            at,
            five: Some(five),
            five_resets: Some(1_800_007_200.0),
            week: None,
            week_resets: None,
            who: None,
        }
    }

    #[test]
    fn steep_five_hour() {
        let l = [
            snap(1_799_996_400.0, 30.0),
            snap(1_799_998_200.0, 45.0),
            snap(1_800_000_000.0, 60.0),
        ];
        let p = pace(&l, LimitKind::FiveHour, 1_800_000_000.0).unwrap();
        assert!((p.per_hour - 30.0).abs() < 1e-9);
        assert_eq!(p.points, 3);
    }

    #[test]
    fn too_few() {
        let l = [snap(1_799_999_400.0, 30.0), snap(1_800_000_000.0, 33.0)];
        assert!(pace(&l, LimitKind::FiveHour, 1_800_000_000.0).is_none());
    }
}
