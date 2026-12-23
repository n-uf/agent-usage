//! When saved numbers still count, when a limit is full and which one holds a profile back,
//! and how old numbers may be.
//!
//! Port of ProfileCore's `Limits` (Freshness, AtLimit, FullLimit, HeldBack, Refusal) and cl_audit's
//! `StatusAges`. Full means 100% as a person reads it (rounded half away from zero). A full
//! limit whose reset time has passed no longer counts.

use crate::model::Usage;
use crate::time::{Epoch, DISTANT_FUTURE};

// -- freshness -------------------------------------------------------------------------------

/// A limit's reset time that has passed (a reset exactly now counts as passed).
pub fn reset_passed(resets: Option<Epoch>, now: Epoch) -> bool {
    resets.is_some_and(|r| r <= now)
}

/// One limit as it may be shown now: once its reset time has passed it has no percent and no
/// reset (a percent from before a reset is no one's now); else as read.
pub fn current(
    percent: Option<f64>,
    resets: Option<Epoch>,
    now: Epoch,
) -> (Option<f64>, Option<Epoch>) {
    if reset_passed(resets, now) {
        (None, None)
    } else {
        (percent, resets)
    }
}

impl Usage {
    /// Without the limits whose reset time has passed (their percent and reset both).
    pub fn current(&self, now: Epoch) -> Usage {
        let mut u = self.clone();
        (u.five_hour, u.five_hour_resets) = current(u.five_hour, u.five_hour_resets, now);
        (u.weekly, u.weekly_resets) = current(u.weekly, u.weekly_resets, now);
        for s in &mut u.scoped {
            (s.percent, s.resets_at) = current(s.percent, s.resets_at, now);
        }
        u
    }
}

// -- full limits -------------------------------------------------------------------------------

/// Which of a plan's two limits.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum LimitKind {
    FiveHour,
    Week,
}

impl LimitKind {
    /// The contract's word (`five_hour`, `week`).
    pub fn as_str(self) -> &'static str {
        match self {
            LimitKind::FiveHour => "five_hour",
            LimitKind::Week => "week",
        }
    }
}

/// 100% as a person reads it (rounded half away from zero).
pub fn is_full(p: Option<f64>) -> bool {
    p.is_some_and(|p| full_by(|tenths| reaches(p, tenths)))
}

/// Whether `p` percent is `tenths` tenths of a percent or more. Every threshold here is a float
/// exactly.
fn reaches(p: f64, tenths: u16) -> bool {
    p >= f64::from(tenths) / 10.0
}

/// [`is_full`]'s rule for a share of any form: `reaches` says whether it is so many tenths of a
/// percent or more. What rounds to 100 is 99.5 and up.
pub(crate) fn full_by(reaches: impl Fn(u16) -> bool) -> bool {
    reaches(995)
}

/// How full a limit is, the one rule every colour follows. Ordered: a fuller limit is never at a
/// lower level.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Level {
    /// No number, or an old one.
    None,
    /// Under 50%.
    Green,
    /// 50% to under 80%.
    Amber,
    /// 80% to under 95% as a person reads it.
    Red,
    /// 95% and more as a person reads it (94.5 shows as 95).
    Crimson,
}

impl Level {
    /// The word on the wire.
    pub fn as_str(self) -> &'static str {
        match self {
            Level::None => "none",
            Level::Green => "green",
            Level::Amber => "amber",
            Level::Red => "red",
            Level::Crimson => "crimson",
        }
    }
}

/// The level of a limit at `p` percent used; an old (`stale`) number has none.
pub fn level(p: Option<f64>, stale: bool) -> Level {
    match p {
        Some(p) if !stale && !p.is_nan() => level_by(|tenths| reaches(p, tenths)),
        _ => Level::None,
    }
}

/// [`level`]'s rule for a share of any form: `reaches` says whether it is so many tenths of a
/// percent or more. What rounds to 95 is 94.5 and up.
pub(crate) fn level_by(reaches: impl Fn(u16) -> bool) -> Level {
    if reaches(945) {
        Level::Crimson
    } else if reaches(800) {
        Level::Red
    } else if reaches(500) {
        Level::Amber
    } else {
        Level::Green
    }
}

/// Full and not yet reset (an unknown reset counts as not yet).
pub fn holding(p: Option<f64>, resets: Option<Epoch>, now: Epoch) -> bool {
    is_full(p) && resets.map_or(true, |r| r > now)
}

/// The full limit that holds a profile back.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct FullLimit {
    pub kind: LimitKind,
    pub resets: Option<Epoch>,
    /// The other limit, when both are full.
    pub also_full: Option<LimitKind>,
}

/// The full limit that holds the profile back: of the full ones, the one that resets last (an
/// unknown reset counts as last; a tie goes to the week). `None` when nothing is full.
pub fn blocker(
    five_hour: Option<f64>,
    five_hour_resets: Option<Epoch>,
    weekly: Option<f64>,
    weekly_resets: Option<Epoch>,
    now: Epoch,
) -> Option<FullLimit> {
    let end = |p, resets: Option<Epoch>| {
        holding(p, resets, now).then_some(resets.unwrap_or(DISTANT_FUTURE))
    };
    let (kind, also_full) =
        last_to_reset(end(five_hour, five_hour_resets), end(weekly, weekly_resets))?;
    let resets = match kind {
        LimitKind::FiveHour => five_hour_resets,
        LimitKind::Week => weekly_resets,
    };
    Some(FullLimit {
        kind,
        resets,
        also_full,
    })
}

/// [`blocker`]'s rule for a reset of any form: of the limits that hold a profile back, each given
/// by its end, the one that ends last (a tie goes to the week), and the other when both do.
pub(crate) fn last_to_reset<T: PartialOrd>(
    five_hour: Option<T>,
    weekly: Option<T>,
) -> Option<(LimitKind, Option<LimitKind>)> {
    match (five_hour, weekly) {
        (None, None) => None,
        (Some(_), None) => Some((LimitKind::FiveHour, None)),
        (None, Some(_)) => Some((LimitKind::Week, None)),
        (Some(five), Some(week)) if five > week => {
            Some((LimitKind::FiveHour, Some(LimitKind::Week)))
        }
        (Some(_), Some(_)) => Some((LimitKind::Week, Some(LimitKind::FiveHour))),
    }
}

/// How a limit counts as full, in one of two modes (the thresholds are the caller's).
#[derive(Clone, Copy, Debug, PartialEq)]
#[non_exhaustive]
pub enum FullMode {
    /// Full numbers read within `fresh_for` seconds, whose reset is ahead or unknown. Only
    /// these may act: a banner, an offer to switch, an alert.
    Acts { fresh_for: f64 },
    /// Full and dated: its reset known and still ahead, however old the reading. A dateless
    /// 100% does not count.
    Display,
}

/// Whether a limit counts as full in `mode`.
pub fn full(
    p: Option<f64>,
    resets: Option<Epoch>,
    read_at: Option<Epoch>,
    mode: FullMode,
    now: Epoch,
) -> bool {
    if !is_full(p) {
        return false;
    }
    match mode {
        FullMode::Acts { fresh_for } => {
            let Some(at) = read_at else { return false };
            if now - at > fresh_for {
                return false;
            }
            resets.map_or(true, |r| r > now)
        }
        FullMode::Display => resets.is_some_and(|r| r > now),
    }
}

// -- a refusal and what holds a profile back ---------------------------------------------------

/// The window that refused an account.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum RefusedOn {
    FiveHour,
    Week,
    Unknown,
}

/// The account refused (a limit reached): until when, when it was said, and which window.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Refusal {
    pub until: Option<Epoch>,
    pub at: Epoch,
    pub on: RefusedOn,
}

/// The window that holds a profile back.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum HeldWindow {
    FiveHour,
    Week,
    Any,
}

/// What holds a profile back now: a full limit, or a refusal standing while the numbers show
/// none full.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct HeldBack {
    pub window: HeldWindow,
    pub resets: Option<Epoch>,
    pub also_full: Option<LimitKind>,
    /// Held back by a refusal, not by a number at 100%.
    pub refused: bool,
}

/// What holds the profile back now: the full limit (`blocker`), else a standing refusal (its
/// `until` ahead, or not given), its window by what the numbers leave; `None` when neither.
pub fn held_back(
    five_hour: Option<f64>,
    five_hour_resets: Option<Epoch>,
    weekly: Option<f64>,
    weekly_resets: Option<Epoch>,
    refusal: Option<Refusal>,
    now: Epoch,
) -> Option<HeldBack> {
    if let Some(b) = blocker(five_hour, five_hour_resets, weekly, weekly_resets, now) {
        return Some(HeldBack {
            window: if b.kind == LimitKind::FiveHour {
                HeldWindow::FiveHour
            } else {
                HeldWindow::Week
            },
            resets: b.resets,
            also_full: b.also_full,
            refused: false,
        });
    }
    let r = refusal?;
    if !r.until.map_or(true, |u| u > now) {
        return None;
    }
    let five = current(five_hour, five_hour_resets, now).0.is_some();
    let week = current(weekly, weekly_resets, now).0.is_some();
    let window = match (five, week, r.on) {
        (true, false, _) => HeldWindow::Week,
        (false, true, _) => HeldWindow::FiveHour,
        (true, true, _) => HeldWindow::Any,
        (false, false, RefusedOn::FiveHour) => HeldWindow::FiveHour,
        (false, false, RefusedOn::Week) => HeldWindow::Week,
        (false, false, RefusedOn::Unknown) => HeldWindow::Any,
    };
    Some(HeldBack {
        window,
        resets: r.until,
        also_full: None,
        refused: true,
    })
}

/// The 5-hour row shows: the one week-only rule, from the raw numbers (never `current()`'s):
/// `five_hour != nil || week == nil || refused_on == five_hour || held_back.window == five_hour`.
/// So it hides only for an account with a week that has never had a 5-hour number.
pub fn has_five_hour(
    five_hour: Option<f64>,
    week: Option<f64>,
    refused_on: Option<RefusedOn>,
    held: Option<HeldBack>,
) -> bool {
    five_hour.is_some()
        || week.is_none()
        || refused_on == Some(RefusedOn::FiveHour)
        || held.is_some_and(|h| h.window == HeldWindow::FiveHour)
}

impl Usage {
    /// The rule for these numbers, a standing refusal's window and what holds them back now. A
    /// plan without the window never shows it.
    pub fn has_five_hour(&self, refusal: Option<Refusal>, now: Epoch) -> bool {
        !self.no_five_hour
            && has_five_hour(
                self.five_hour,
                self.weekly,
                refusal.map(|r| r.on),
                held_back(
                    self.five_hour,
                    self.five_hour_resets,
                    self.weekly,
                    self.weekly_resets,
                    refusal,
                    now,
                ),
            )
    }
}

// -- how old numbers may be --------------------------------------------------------------------

/// A profile's read interval in minutes as the formulas take it: 1 minute to a day.
pub fn clamp_minutes(m: i64) -> i64 {
    m.clamp(1, 1440)
}

/// How old numbers may be and still act (a full limit is full): the read interval, 5 minutes at
/// least, plus a minute for the read itself (360 s by default).
pub fn fresh_for_seconds(poll_minutes: i64) -> f64 {
    (clamp_minutes(poll_minutes).max(5) * 60 + 60) as f64
}

/// Older than this, numbers are drawn grey: three missed reads, 30 minutes at least (1800 s by
/// default).
pub fn grey_after_seconds(poll_minutes: i64) -> f64 {
    (clamp_minutes(poll_minutes) * 60 * 3).max(30 * 60) as f64
}

/// Credits read at `read_at` are old at `now`: longer ago than the grey threshold for the
/// profile's read interval. Credits with no read time are not judged (never old).
pub fn credits_old(read_at: Option<Epoch>, poll_minutes: i64, now: Epoch) -> bool {
    read_at.is_some_and(|at| now - at > grey_after_seconds(poll_minutes))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn credits_are_old_past_the_grey_threshold() {
        assert!(!credits_old(None, 5, 10_000.0));
        assert!(!credits_old(Some(10_000.0 - 1800.0), 5, 10_000.0));
        assert!(credits_old(Some(10_000.0 - 1801.0), 5, 10_000.0));
        assert!(!credits_old(Some(10_000.0 - 3000.0), 20, 10_000.0));
    }

    #[test]
    fn full_rounds_half_up() {
        assert!(is_full(Some(99.5)));
        assert!(!is_full(Some(99.4)));
        assert!(!is_full(None));
    }

    #[test]
    fn a_level_changes_at_50_80_and_what_reads_as_95() {
        for (p, want) in [
            (0.0, Level::Green),
            (49.99, Level::Green),
            (50.0, Level::Amber),
            (79.99, Level::Amber),
            (80.0, Level::Red),
            (94.49, Level::Red),
            (94.5, Level::Crimson),
            (142.5, Level::Crimson),
        ] {
            assert_eq!(level(Some(p), false), want, "{p}");
            assert_eq!(level(Some(p), true), Level::None, "{p} and old");
        }
        assert_eq!(level(None, false), Level::None);
        assert_eq!(level(Some(f64::NAN), false), Level::None);
    }

    #[test]
    fn ages_by_poll() {
        assert_eq!(fresh_for_seconds(5), 360.0);
        assert_eq!(fresh_for_seconds(10), 660.0);
        assert_eq!(grey_after_seconds(10), 1800.0);
        assert_eq!(grey_after_seconds(20), 3600.0);
    }

    #[test]
    fn tie_goes_to_week() {
        let b = blocker(Some(100.0), Some(10.0), Some(100.0), Some(10.0), 0.0).unwrap();
        assert_eq!(b.kind, LimitKind::Week);
        assert_eq!(b.also_full, Some(LimitKind::FiveHour));
    }
}
