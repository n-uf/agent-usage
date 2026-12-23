//! An instant as the v2 wire writes it: RFC 3339 text in UTC, kept with the precision its source
//! gave it.
//!
//! The rest of the crate counts seconds in an `f64`. A v2 record compares reset instants from
//! two writers and hands them on unchanged, so here a time is whole seconds, nanoseconds and the
//! number of fractional digits it was written with: what comes in as `09:00:00.120Z` goes out as
//! `09:00:00.120Z`.

use crate::time::{civil_from_days, days_from_civil, days_in_month, Epoch};
use std::cmp::Ordering;
use std::fmt;

/// An instant in UTC.
#[derive(Clone, Copy, Debug)]
pub struct Timestamp {
    secs: i64,
    nanos: u32,
    /// Fractional digits written, 0 to 9.
    digits: u8,
}

/// 0001-01-01 and 9999-12-31T23:59:59 in seconds since 1970: what four year digits can write.
const MIN_SECS: i64 = -62_135_596_800;
const MAX_SECS: i64 = 253_402_300_799;

impl Timestamp {
    /// Whole seconds since 1970. `None` outside the years 1 to 9999.
    pub fn from_secs(secs: i64) -> Option<Timestamp> {
        (MIN_SECS..=MAX_SECS).contains(&secs).then_some(Timestamp {
            secs,
            nanos: 0,
            digits: 0,
        })
    }

    /// The nearest microsecond to an epoch in the model's `f64` form (which holds no more than
    /// that for a present-day time). A whole number of seconds is written without a fraction.
    /// `None` for an infinity, a NaN or a time outside the years 1 to 9999.
    pub fn from_epoch(t: Epoch) -> Option<Timestamp> {
        if !t.is_finite() || t < MIN_SECS as f64 || t > MAX_SECS as f64 {
            return None;
        }
        let mut secs = t.floor();
        let mut micros = ((t - secs) * 1e6).round();
        if micros >= 1e6 {
            secs += 1.0;
            micros = 0.0;
        }
        let mut micros = micros as u32;
        let nanos = micros * 1000;
        let mut digits = if micros == 0 { 0 } else { 6 };
        while digits > 0 && micros % 10 == 0 {
            micros /= 10;
            digits -= 1;
        }
        let whole = Timestamp::from_secs(secs as i64)?;
        Some(Timestamp {
            nanos,
            digits,
            ..whole
        })
    }

    /// `YYYY-MM-DDTHH:MM:SS[.fraction]Z`, one to nine fractional digits, UTC only and nothing
    /// round it: the one form the v2 wire takes. `None` for anything else, an offset included.
    pub fn parse(s: &str) -> Option<Timestamp> {
        let b = s.as_bytes();
        if b.len() < 20 || b.len() > 30 || b[b.len() - 1] != b'Z' {
            return None;
        }
        let digits = |from: usize, n: usize| -> Option<i64> {
            let part = b.get(from..from + n)?;
            part.iter().try_fold(0i64, |acc, c| {
                c.is_ascii_digit().then(|| acc * 10 + i64::from(c - b'0'))
            })
        };
        for (at, c) in [(4, b'-'), (7, b'-'), (10, b'T'), (13, b':'), (16, b':')] {
            if b[at] != c {
                return None;
            }
        }
        let (year, month, day) = (digits(0, 4)?, digits(5, 2)?, digits(8, 2)?);
        let (hour, minute, second) = (digits(11, 2)?, digits(14, 2)?, digits(17, 2)?);
        if year < 1
            || !(1..=12).contains(&month)
            || day < 1
            || day > days_in_month(year, month)
            || hour > 23
            || minute > 59
            || second > 59
        {
            return None;
        }
        let (nanos, places) = match b[19] {
            b'Z' if b.len() == 20 => (0, 0),
            b'.' if b.len() > 21 => {
                let places = b.len() - 21;
                let value = digits(20, places)? as u32;
                (value * 10u32.pow(9 - places as u32), places as u8)
            }
            _ => return None,
        };
        Some(Timestamp {
            secs: days_from_civil(year, month, day) * 86_400 + hour * 3600 + minute * 60 + second,
            nanos,
            digits: places,
        })
    }

    /// Whole seconds since 1970, rounded down.
    pub fn secs(self) -> i64 {
        self.secs
    }

    /// The model's `f64` form.
    pub fn epoch(self) -> Epoch {
        self.secs as f64 + f64::from(self.nanos) / 1e9
    }

    /// This instant moved by whole seconds. Held at the ends of what can be written.
    pub fn plus(self, secs: i64) -> Timestamp {
        Timestamp {
            secs: self.secs.saturating_add(secs).clamp(MIN_SECS, MAX_SECS),
            ..self
        }
    }

    /// Whole seconds from `earlier` to this instant, rounded down (negative when it is later).
    pub fn secs_since(self, earlier: Timestamp) -> i64 {
        let whole = self.secs - earlier.secs;
        if self.nanos < earlier.nanos {
            whole - 1
        } else {
            whole
        }
    }

    /// Nanoseconds from `earlier` to this instant, exactly (negative when it is later).
    pub fn nanos_since(self, earlier: Timestamp) -> i128 {
        i128::from(self.secs - earlier.secs) * 1_000_000_000 + i128::from(self.nanos)
            - i128::from(earlier.nanos)
    }
}

/// Two writings of one instant are equal, whatever their precision.
impl PartialEq for Timestamp {
    fn eq(&self, other: &Self) -> bool {
        self.cmp(other) == Ordering::Equal
    }
}
impl Eq for Timestamp {}
impl PartialOrd for Timestamp {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}
impl Ord for Timestamp {
    fn cmp(&self, other: &Self) -> Ordering {
        (self.secs, self.nanos).cmp(&(other.secs, other.nanos))
    }
}

impl fmt::Display for Timestamp {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let days = self.secs.div_euclid(86_400);
        let rest = self.secs.rem_euclid(86_400);
        let (y, m, d) = civil_from_days(days);
        write!(
            f,
            "{y:04}-{m:02}-{d:02}T{:02}:{:02}:{:02}",
            rest / 3600,
            rest % 3600 / 60,
            rest % 60
        )?;
        if self.digits > 0 {
            let value = self.nanos / 10u32.pow(9 - u32::from(self.digits));
            write!(f, ".{value:0width$}", width = usize::from(self.digits))?;
        }
        f.write_str("Z")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_instant_goes_out_as_it_came_in() {
        for s in [
            "2026-12-23T09:03:00Z",
            "2026-12-23T09:03:00.1Z",
            "2026-12-23T09:03:00.120Z",
            "2026-02-28T23:59:59.123456789Z",
            "0001-01-01T00:00:00Z",
            "9999-12-31T23:59:59Z",
            "1969-12-31T23:59:59.5Z",
        ] {
            assert_eq!(Timestamp::parse(s).unwrap().to_string(), s);
        }
    }

    #[test]
    fn only_the_one_form_is_taken() {
        for s in [
            "",
            "2026-12-23",
            "2026-12-23T09:03:00",
            "2026-12-23T09:03:00+00:00",
            "2026-12-23t09:03:00z",
            "2026-12-23T09:03:00.Z",
            "2026-12-23T09:03:00.1234567890Z",
            " 2026-12-23T09:03:00Z",
            "2026-02-29T09:03:00Z",
            "2026-13-01T09:03:00Z",
            "2026-12-23T24:00:00Z",
            "2026-12-23T09:03:60Z",
            "0000-01-01T00:00:00Z",
            "2026-12-23T09:03:0éZ",
        ] {
            assert!(Timestamp::parse(s).is_none(), "{s:?}");
        }
    }

    #[test]
    fn precision_never_changes_which_instant_it_is() {
        let a = Timestamp::parse("2026-12-23T09:03:00Z").unwrap();
        let b = Timestamp::parse("2026-12-23T09:03:00.000Z").unwrap();
        assert_eq!(a, b);
        assert!(b < Timestamp::parse("2026-12-23T09:03:00.001Z").unwrap());
    }

    #[test]
    fn the_f64_form_goes_there_and_back() {
        for s in ["2027-01-15T08:00:00Z", "2027-01-15T08:00:00.25Z"] {
            let t = Timestamp::parse(s).unwrap();
            assert_eq!(Timestamp::from_epoch(t.epoch()).unwrap().to_string(), s);
        }
        assert_eq!(
            Timestamp::from_epoch(1_800_000_000.999_999_9),
            Timestamp::from_secs(1_800_000_001)
        );
        for t in [f64::NAN, f64::INFINITY, f64::NEG_INFINITY, 1e300] {
            assert!(Timestamp::from_epoch(t).is_none());
        }
    }

    #[test]
    fn seconds_between_two_instants_round_down() {
        let t = |s| Timestamp::parse(s).unwrap();
        let a = t("2026-12-23T09:00:00.900Z");
        assert_eq!(t("2026-12-23T09:00:02.100Z").secs_since(a), 1);
        assert_eq!(t("2026-12-23T09:00:02.900Z").secs_since(a), 2);
        assert_eq!(a.secs_since(t("2026-12-23T09:00:02.100Z")), -2);
    }

    #[test]
    fn nanoseconds_between_two_instants_are_exact() {
        let t = |s| Timestamp::parse(s).unwrap();
        let a = t("2026-12-23T09:00:00.999999950Z");
        assert_eq!(t("2026-12-23T09:00:01Z").nanos_since(a), 50);
        assert_eq!(a.nanos_since(t("2026-12-23T09:00:01Z")), -50);
        assert_eq!(
            t("9999-12-31T23:59:59.999999999Z").nanos_since(t("0001-01-01T00:00:00Z")),
            315_537_897_599_999_999_999
        );
    }
}
