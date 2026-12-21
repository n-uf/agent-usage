//! Whose numbers a profile's headline may show, and how.
//!
//! Port of ProfileCore's `Headline` (and the grey tier of `ProfileDisplay`). One rule for every
//! place that draws a profile: who the accounts are, the sign-in state, when the numbers were
//! read, the clock and the thresholds in; a small answer out.
//!
//! - numbers read for another account than the one they are labelled for, or than the one the
//!   sign-in is on now (a stale reading), are no one's here: none show, nor when they were read,
//!   nor the plan;
//! - the split (the account in use is another account than the sign-in that reads the numbers):
//!   they are not the profile's, none show;
//! - an expired sign-in, or none, shows no numbers at all;
//! - numbers whose account could not be confirmed show as read, but never full and never act;
//! - by age: fresh numbers act; older ones are only last known, where a full limit is left out;
//! - a limit whose reset has passed shows no percent and no reset.

use crate::identity::AccountIdentity;
use crate::limits::{self, fresh_for_seconds, grey_after_seconds};
use crate::time::Epoch;

/// How the age of the numbers counts. Every value is the caller's.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Ages {
    /// Numbers up to this old (seconds) are fresh: they act.
    pub fresh_for: f64,
    /// Numbers older than this show not at all; `None`: never hidden by age.
    pub hidden_after: Option<f64>,
    /// A last-known full limit whose reset is known and still ahead stays, as last known.
    pub dated_full_stays: bool,
    /// Numbers older than this are drawn grey; `None` or below `fresh_for`: as soon as they
    /// are only last known.
    pub grey_after: Option<f64>,
    /// In the split the numbers still show, as their own account's.
    pub split_shows_numbers_owner: bool,
}

impl Ages {
    /// The headline's and the display's thresholds for a profile's read interval: never hidden
    /// by age; a last-known full limit is left out.
    pub fn of_poll_minutes(poll_minutes: i64) -> Ages {
        Ages {
            fresh_for: fresh_for_seconds(poll_minutes),
            hidden_after: None,
            dated_full_stays: false,
            grey_after: Some(grey_after_seconds(poll_minutes)),
            split_shows_numbers_owner: false,
        }
    }
}

/// Whose the numbers are, as far as the caller knows.
#[derive(Clone, Debug, Default)]
pub struct Owner {
    /// The account in use, when something other than the numbers' own sign-in says which it is.
    pub in_use: Option<AccountIdentity>,
    /// The account of the sign-in that reads the numbers.
    pub sign_in: Option<AccountIdentity>,
    /// The account the reading itself was for, when it says.
    pub reading: Option<AccountIdentity>,
    /// The account a saved record names for the numbers, when it names one.
    pub label: Option<AccountIdentity>,
    /// `in_use` against `sign_in`, when the caller's resolver already decided it.
    pub differs: Option<bool>,
    /// The sign-in is on an account another profile has in use.
    pub elsewhere: bool,
    /// The split is a switch waiting for the other app's sign-in.
    pub switch_waits: bool,
    /// The sign-in moved to another account after the reading.
    pub read_stale: bool,
    /// The reading's account could not be confirmed.
    pub unconfirmed: bool,
}

/// The split: the account in use is not the one whose sign-in reads the numbers.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Split {
    pub switch_waits: bool,
}

/// How old the numbers are, by the caller's thresholds.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum Age {
    Fresh,
    LastKnown,
    Hidden,
    /// No read time: as fresh (a full limit counts), since nothing says they are old.
    Undated,
}

impl Age {
    /// The contract's word.
    pub fn as_str(self) -> &'static str {
        match self {
            Age::Fresh => "fresh",
            Age::LastKnown => "lastKnown",
            Age::Hidden => "hidden",
            Age::Undated => "undated",
        }
    }
}

/// One limit as the headline shows it.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ShownLimit {
    pub percent: Option<f64>,
    pub resets: Option<Epoch>,
    /// Only last known: draw it so (a full one never acts).
    pub last_known: bool,
}

/// What the headline may show of a profile's numbers.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Answer {
    /// Read for another account than the label's or the sign-in's now: no numbers, no read
    /// time, no plan.
    pub other_reading: bool,
    pub split: Option<Split>,
    pub unconfirmed: bool,
    pub signed_in: bool,
    pub age: Age,
    pub dated_full_stays: bool,
    pub split_shows_numbers_owner: bool,
}

impl Answer {
    fn hidden_by_split(&self, split: bool) -> bool {
        split && self.split.is_some() && !self.split_shows_numbers_owner
    }

    /// Any numbers at all.
    pub fn numbers(&self, split: bool) -> bool {
        self.signed_in
            && !self.other_reading
            && !self.hidden_by_split(split)
            && self.age != Age::Hidden
    }

    /// The plan may show (it is the reading's account's).
    pub fn plan(&self, split: bool) -> bool {
        !self.other_reading && !self.hidden_by_split(split)
    }

    /// When the numbers were read may show.
    pub fn read_time(&self) -> bool {
        !self.other_reading
    }

    /// The numbers may act: a full limit is full.
    pub fn acts(&self) -> bool {
        !self.unconfirmed && matches!(self.age, Age::Fresh | Age::Undated)
    }

    /// Past `hidden_after`, only a dated full limit may still show.
    pub fn dated_full_only(&self, split: bool) -> bool {
        self.age == Age::Hidden
            && self.dated_full_stays
            && self.signed_in
            && !self.other_reading
            && !self.hidden_by_split(split)
    }

    /// One limit as read (`read_at`: when), as it may show: `None` when it shows not at all.
    pub fn limit(
        &self,
        percent: Option<f64>,
        resets: Option<Epoch>,
        read_at: Option<Epoch>,
        split: bool,
        now: Epoch,
    ) -> Option<ShownLimit> {
        let (cp, cr) = limits::current(percent, resets, now);
        if self.dated_full_only(split) {
            if !limits::full(cp, cr, read_at, limits::FullMode::Display, now) {
                return None;
            }
            return Some(ShownLimit {
                percent: cp,
                resets: cr,
                last_known: true,
            });
        }
        if !self.numbers(split) {
            return None;
        }
        // a full limit that may not act: left out, or (a caller that keeps dated fulls) kept as
        // last known while its known reset is ahead
        let held_full = limits::is_full(cp) && !self.acts();
        if held_full {
            if !self.dated_full_stays {
                return None;
            }
            if limits::full(cp, cr, read_at, limits::FullMode::Display, now) {
                return Some(ShownLimit {
                    percent: cp,
                    resets: cr,
                    last_known: true,
                });
            }
            if !(cr.is_none() && self.age == Age::LastKnown) {
                return None;
            }
            return Some(ShownLimit {
                percent: cp,
                resets: None,
                last_known: true,
            });
        }
        Some(ShownLimit {
            percent: cp,
            resets: cr,
            last_known: self.age == Age::LastKnown,
        })
    }
}

/// The split, or none: the account in use is known apart from the sign-in and is not its
/// account (the caller's `differs` when given, else by `matches`); never while the numbers'
/// account is not confirmed, nor when the sign-in's account is another profile's in use.
pub fn split(o: &Owner) -> Option<Split> {
    if o.unconfirmed || o.elsewhere {
        return None;
    }
    let (use_, sign) = (o.in_use.as_ref()?, o.sign_in.as_ref()?);
    let differs = o.differs.unwrap_or_else(|| !use_.matches(sign));
    differs.then_some(Split {
        switch_waits: o.switch_waits,
    })
}

/// The numbers are read for another account than the one they are labelled for, or the sign-in
/// has moved on since.
pub fn other_reading(o: &Owner) -> bool {
    if o.read_stale {
        return true;
    }
    match (&o.label, &o.reading) {
        (Some(l), Some(r)) => !l.matches(r),
        _ => false,
    }
}

/// How old numbers read at `read_at` are now.
pub fn age(read_at: Option<Epoch>, now: Epoch, ages: &Ages) -> Age {
    let Some(at) = read_at else {
        return Age::Undated;
    };
    let a = now - at;
    if ages.hidden_after.is_some_and(|h| a > h) {
        return Age::Hidden;
    }
    if a > ages.fresh_for {
        Age::LastKnown
    } else {
        Age::Fresh
    }
}

/// The answer for one profile's numbers.
pub fn of(o: &Owner, signed_in: bool, read_at: Option<Epoch>, now: Epoch, ages: &Ages) -> Answer {
    let other = other_reading(o);
    Answer {
        other_reading: other,
        split: split(o),
        unconfirmed: o.unconfirmed,
        signed_in,
        // numbers no one's here have no read time either: their age decides nothing
        age: if other {
            Age::Undated
        } else {
            age(read_at, now, ages)
        },
        dated_full_stays: ages.dated_full_stays,
        split_shows_numbers_owner: ages.split_shows_numbers_owner,
    }
}

/// How old numbers are, for drawing them.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum Tier {
    /// They act (a full limit is full).
    Fresh,
    /// Only last known: drawn as usual, but a full limit may not act.
    LastKnown,
    /// Old: drawn grey.
    Stale,
}

/// The tier for drawing (`ProfileDisplay.tier`): fresh while they act by age; grey past
/// `grey_after` (else as soon as last known). `read_at`: when the numbers were read, if there
/// are numbers and the read time may show.
pub fn tier(answer: &Answer, read_at: Option<Epoch>, now: Epoch, ages: &Ages) -> Tier {
    match answer.age {
        Age::Fresh | Age::Undated => Tier::Fresh,
        Age::Hidden => Tier::Stale,
        Age::LastKnown => {
            let threshold = ages
                .grey_after
                .unwrap_or(ages.fresh_for)
                .max(ages.fresh_for);
            if read_at.is_some_and(|at| now - at > threshold) {
                Tier::Stale
            } else {
                Tier::LastKnown
            }
        }
    }
}
