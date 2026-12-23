//! When a civil day begins in a billing time zone, without a tz database.
//!
//! A paid term is written as days ("through 31 December") in the zone of whoever bills it, and
//! ends when the next day begins there. That needs the zone's offset on one day, daylight saving
//! included. This crate reads no file and takes no dependency, so the zones it knows are a short
//! table of POSIX TZ rules (what the tz database itself puts in every zone file's last line),
//! and any other zone may be given as such a rule. A zone that is neither is unknown, and a day
//! in it has no instant: nothing here guesses.

use crate::time::{civil_from_days, days_from_civil, days_in_month};
use crate::v2::Timestamp;
use std::fmt;

/// The zones known by name, with their current rules.
const ZONES: [(&str, &str); 12] = [
    ("UTC", "UTC0"),
    ("Etc/UTC", "UTC0"),
    ("America/Los_Angeles", "PST8PDT,M3.2.0,M11.1.0"),
    ("America/Denver", "MST7MDT,M3.2.0,M11.1.0"),
    ("America/Chicago", "CST6CDT,M3.2.0,M11.1.0"),
    ("America/New_York", "EST5EDT,M3.2.0,M11.1.0"),
    ("Europe/London", "GMT0BST,M3.5.0/1,M10.5.0"),
    ("Europe/Berlin", "CET-1CEST,M3.5.0,M10.5.0/3"),
    ("Europe/Paris", "CET-1CEST,M3.5.0,M10.5.0/3"),
    ("Europe/Kyiv", "EET-2EEST,M3.5.0/3,M10.5.0/4"),
    ("Asia/Tokyo", "JST-9"),
    ("Australia/Sydney", "AEST-10AEDT,M10.1.0,M4.1.0/3"),
];

/// The first year in which every rule of the table was already in force (Sydney's changed last,
/// in 2008). An earlier day has no instant.
const FIRST_YEAR: i64 = 2009;

const DAY: i64 = 86_400;

/// A civil date.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct Date {
    /// Days since 1970-01-01.
    days: i64,
}

impl Date {
    /// `YYYY-MM-DD`, a date there is.
    pub fn parse(s: &str) -> Option<Date> {
        let b = s.as_bytes();
        if b.len() != 10 || b[4] != b'-' || b[7] != b'-' {
            return None;
        }
        let number = |from: usize, to: usize| -> Option<i64> {
            b[from..to].iter().try_fold(0, |acc, c| {
                c.is_ascii_digit().then(|| acc * 10 + i64::from(c - b'0'))
            })
        };
        let (y, m, d) = (number(0, 4)?, number(5, 7)?, number(8, 10)?);
        let there_is = y >= 1 && (1..=12).contains(&m) && d >= 1 && d <= days_in_month(y, m);
        there_is.then(|| Date {
            days: days_from_civil(y, m, d),
        })
    }

    /// The first day of `YYYY-MM`.
    pub fn parse_month(s: &str) -> Option<Date> {
        (s.len() == 7)
            .then(|| Date::parse(&format!("{s}-01")))
            .flatten()
    }

    /// The day after.
    pub fn next(self) -> Date {
        Date {
            days: self.days + 1,
        }
    }

    /// The first day of the next month.
    pub fn next_month(self) -> Date {
        let (y, m, _) = civil_from_days(self.days);
        let (y, m) = if m == 12 { (y + 1, 1) } else { (y, m + 1) };
        Date {
            days: days_from_civil(y, m, 1),
        }
    }

    /// Midnight of the date in UTC (seconds since 1970).
    pub(super) fn utc_midnight(self) -> i64 {
        self.days * DAY
    }

    /// `YYYY-MM`.
    pub(super) fn month_text(self) -> String {
        self.to_string()[..7].to_string()
    }
}

impl fmt::Display for Date {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let (y, m, d) = civil_from_days(self.days);
        write!(f, "{y:04}-{m:02}-{d:02}")
    }
}

/// The day a rule changes on.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Day {
    /// `Mm.w.d`: the `w`th (5: the last) weekday `d` (0: Sunday) of month `m`.
    Weekday { month: i64, week: i64, day: i64 },
    /// `Jn`: day 1 to 365, February 29 never counted.
    Julian(i64),
    /// `n`: day 0 to 365, February 29 counted.
    Ordinal(i64),
}

impl Day {
    /// Days since 1970 in `year`.
    fn in_year(self, year: i64) -> i64 {
        let first = days_from_civil(year, 1, 1);
        match self {
            Day::Weekday { month, week, day } => {
                let start = days_from_civil(year, month, 1);
                // 1970-01-01 was a Thursday
                let weekday = (start + 4).rem_euclid(7);
                let mut at = start + (day - weekday).rem_euclid(7) + (week - 1) * 7;
                while at >= start + days_in_month(year, month) {
                    at -= 7;
                }
                at
            }
            Day::Julian(n) => {
                let leap = days_in_month(year, 2) == 29;
                first + n - 1 + i64::from(leap && n >= 60)
            }
            Day::Ordinal(n) => first + n,
        }
    }
}

/// When the clocks change, in the local time in force just before.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Change {
    day: Day,
    time: i64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Summer {
    /// Seconds east of UTC.
    offset: i64,
    starts: Change,
    ends: Change,
}

/// A time zone's rule, the same every year.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Zone {
    /// Seconds east of UTC, daylight saving aside.
    offset: i64,
    summer: Option<Summer>,
}

impl Zone {
    /// A zone of the table by its tz database name, or a POSIX TZ rule (`EST5EDT,M3.2.0,M11.1.0`,
    /// `<+03>-3`). A rule that names a summer time without saying when is refused.
    pub fn parse(s: &str) -> Option<Zone> {
        let rule = ZONES
            .iter()
            .find(|(name, _)| *name == s)
            .map_or(s, |(_, rule)| rule);
        Posix(rule.as_bytes()).zone()
    }

    /// Seconds east of UTC at an instant.
    fn offset_at(&self, utc: i64) -> i64 {
        let Some(summer) = self.summer else {
            return self.offset;
        };
        let (year, _, _) = civil_from_days((utc + self.offset).div_euclid(DAY));
        let at = |c: Change, offset: i64| c.day.in_year(year) * DAY + c.time - offset;
        let starts = at(summer.starts, self.offset);
        let ends = at(summer.ends, summer.offset);
        let summer_now = if starts < ends {
            (starts..ends).contains(&utc)
        } else {
            // the southern half of the world: summer time spans the new year
            !(ends..starts).contains(&utc)
        };
        if summer_now {
            summer.offset
        } else {
            self.offset
        }
    }

    /// The instant a day begins: the first moment that is on that date there. `None` before
    /// [`FIRST_YEAR`], when other rules were in force.
    pub fn start_of(&self, date: Date) -> Option<Timestamp> {
        if civil_from_days(date.days).0 < FIRST_YEAR {
            return None;
        }
        let local = date.utc_midnight();
        let summer = self.summer.map(|s| s.offset);
        let first = [Some(self.offset), summer]
            .into_iter()
            .flatten()
            .map(|offset| (local - offset, offset))
            .filter(|(utc, offset)| self.offset_at(*utc) == *offset)
            .map(|(utc, _)| utc)
            .min();
        // midnight itself is skipped where the clocks go forward at midnight: the day begins
        // at the change
        Timestamp::from_secs(first.unwrap_or(local - self.offset))
    }
}

/// A cursor over a POSIX TZ rule.
struct Posix<'a>(&'a [u8]);

impl Posix<'_> {
    fn zone(mut self) -> Option<Zone> {
        self.name()?;
        let offset = -self.time(24)?;
        if self.0.is_empty() {
            return Some(Zone {
                offset,
                summer: None,
            });
        }
        self.name()?;
        let summer_offset = if self.0.first() == Some(&b',') {
            offset + 3600
        } else {
            -self.time(24)?
        };
        let starts = self.change()?;
        let ends = self.change()?;
        self.0.is_empty().then_some(Zone {
            offset,
            summer: Some(Summer {
                offset: summer_offset,
                starts,
                ends,
            }),
        })
    }

    fn take(&mut self, c: u8) -> bool {
        let there = self.0.first() == Some(&c);
        if there {
            self.0 = &self.0[1..];
        }
        there
    }

    /// `PST`, or `<+03>`: three characters or more. What it says is of no use here.
    fn name(&mut self) -> Option<()> {
        let quoted = self.take(b'<');
        let n = self
            .0
            .iter()
            .take_while(|c| {
                c.is_ascii_alphabetic()
                    || (quoted && (c.is_ascii_digit() || matches!(c, b'+' | b'-')))
            })
            .count();
        self.0 = &self.0[n..];
        (n >= 3 && (!quoted || self.take(b'>'))).then_some(())
    }

    fn number(&mut self, max: i64) -> Option<i64> {
        let n = self.0.iter().take_while(|c| c.is_ascii_digit()).count();
        if !(1..=3).contains(&n) {
            return None;
        }
        let value = self.0[..n]
            .iter()
            .fold(0, |acc, c| acc * 10 + i64::from(c - b'0'));
        self.0 = &self.0[n..];
        (value <= max).then_some(value)
    }

    /// `[+-]hh[:mm[:ss]]` in seconds.
    fn time(&mut self, max_hours: i64) -> Option<i64> {
        let negative = self.take(b'-');
        if !negative {
            self.take(b'+');
        }
        let mut seconds = self.number(max_hours)? * 3600;
        for unit in [60, 1] {
            if !self.take(b':') {
                break;
            }
            seconds += self.number(59)? * unit;
        }
        Some(if negative { -seconds } else { seconds })
    }

    fn change(&mut self) -> Option<Change> {
        if !self.take(b',') {
            return None;
        }
        let day = if self.take(b'M') {
            let month = self.number(12)?;
            let week = self.take(b'.').then(|| self.number(5))??;
            let day = self.take(b'.').then(|| self.number(6))??;
            if month < 1 || week < 1 {
                return None;
            }
            Day::Weekday { month, week, day }
        } else if self.take(b'J') {
            Day::Julian(self.number(365).filter(|n| *n >= 1)?)
        } else {
            Day::Ordinal(self.number(365)?)
        };
        let time = if self.take(b'/') {
            self.time(167)?
        } else {
            2 * 3600
        };
        Some(Change { day, time })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn start(zone: &str, date: &str) -> String {
        Zone::parse(zone)
            .unwrap()
            .start_of(Date::parse(date).unwrap())
            .unwrap()
            .to_string()
    }

    #[test]
    fn a_day_begins_by_the_offset_in_force_on_that_day() {
        for (zone, date, expected) in [
            ("UTC", "2027-01-01", "2027-01-01T00:00:00Z"),
            ("America/Los_Angeles", "2027-01-01", "2027-01-01T08:00:00Z"),
            // the day the clocks go forward still begins on winter time, the next on summer time
            ("America/Los_Angeles", "2026-03-08", "2026-03-08T08:00:00Z"),
            ("America/Los_Angeles", "2026-03-09", "2026-03-09T07:00:00Z"),
            ("America/Los_Angeles", "2026-11-01", "2026-11-01T07:00:00Z"),
            ("America/Los_Angeles", "2026-11-02", "2026-11-02T08:00:00Z"),
            ("America/New_York", "2026-07-01", "2026-07-01T04:00:00Z"),
            ("Europe/London", "2026-07-01", "2026-06-30T23:00:00Z"),
            ("Europe/Berlin", "2026-10-26", "2026-10-25T23:00:00Z"),
            ("Europe/Kyiv", "2026-03-30", "2026-03-29T21:00:00Z"),
            ("Asia/Tokyo", "2027-01-01", "2026-12-31T15:00:00Z"),
            ("Australia/Sydney", "2027-01-01", "2026-12-31T13:00:00Z"),
            ("Australia/Sydney", "2026-07-01", "2026-06-30T14:00:00Z"),
        ] {
            assert_eq!(start(zone, date), expected, "{zone} {date}");
        }
    }

    #[test]
    fn a_rule_stands_in_for_a_name() {
        assert_eq!(
            Zone::parse("PST8PDT,M3.2.0,M11.1.0"),
            Zone::parse("America/Los_Angeles")
        );
        assert_eq!(start("<+0530>-5:30", "2027-01-01"), "2026-12-31T18:30:00Z");
        // clocks that go forward at midnight: the day begins at 01:00 there
        assert_eq!(
            start("CST5CDT,M3.2.0/0,M11.1.0/1", "2026-03-08"),
            "2026-03-08T05:00:00Z"
        );
        // days counted without and with February 29
        assert_eq!(
            start("AAA0BBB,J60,J300", "2028-03-02"),
            "2028-03-01T23:00:00Z"
        );
        assert_eq!(
            start("AAA0BBB,59,300", "2028-03-01"),
            "2028-02-29T23:00:00Z"
        );
    }

    #[test]
    fn what_is_neither_is_unknown() {
        for s in [
            "",
            "Mars/Olympus",
            "PST",
            "PST8PDT",
            "PST8PDT,M3.2.0",
            "PST8PDT,M13.2.0,M11.1.0",
            "PST8PDT,M3.2.0,M11.1.0,",
            "PS8",
            "<+03-3",
            "PST99",
        ] {
            assert_eq!(Zone::parse(s), None, "{s:?}");
        }
        let la = Zone::parse("America/Los_Angeles").unwrap();
        assert_eq!(la.start_of(Date::parse("2006-04-02").unwrap()), None);
    }

    #[test]
    fn dates() {
        assert_eq!(
            Date::parse("2028-02-28").unwrap().next().to_string(),
            "2028-02-29"
        );
        assert_eq!(
            Date::parse("2026-12-31").unwrap().next().to_string(),
            "2027-01-01"
        );
        assert_eq!(
            Date::parse_month("2026-12")
                .unwrap()
                .next_month()
                .to_string(),
            "2027-01-01"
        );
        for s in ["2026-02-29", "2026-1-01", "2026-13-01", "2026-12", "x"] {
            assert_eq!(Date::parse(s), None);
        }
        for days in (-200_000..200_000).step_by(37) {
            let d = Date { days };
            let (y, m, day) = civil_from_days(days);
            assert_eq!(days_from_civil(y, m, day), days);
            assert!(!d.to_string().is_empty());
        }
    }
}
