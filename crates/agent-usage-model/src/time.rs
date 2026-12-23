//! Times. Every time in the model is a number of seconds since 1970-01-01 UTC (`f64`), passed
//! in by the caller: the model never reads a clock. "Never" and "long ago" are the two
//! infinities, so ordinary comparisons just work.

use serde_json::Value;

/// Seconds since 1970-01-01 UTC.
pub type Epoch = f64;

/// Before every time (an unset "next try").
pub const DISTANT_PAST: Epoch = f64::NEG_INFINITY;
/// After every time.
pub const DISTANT_FUTURE: Epoch = f64::INFINITY;

/// The clock of a case that names none: 2027-01-15T08:00:00Z.
pub const CONTRACT_NOW: Epoch = 1_800_000_000.0;

/// `#[serde(with = "wire")]` for a time that may be one of the two infinities (JSON has no
/// infinity): a finite time is a number, `-inf` is `"distantPast"` and `+inf` `"distantFuture"`.
pub mod wire {
    use serde::de::{Error, Visitor};
    use serde::{Deserializer, Serializer};
    use std::fmt;

    pub fn serialize<S: Serializer>(t: &f64, s: S) -> Result<S::Ok, S::Error> {
        if t.is_nan() {
            Err(serde::ser::Error::custom("a time is not a number"))
        } else if t.is_finite() {
            s.serialize_f64(*t)
        } else if *t < 0.0 {
            s.serialize_str("distantPast")
        } else {
            s.serialize_str("distantFuture")
        }
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(d: D) -> Result<f64, D::Error> {
        struct V;
        impl Visitor<'_> for V {
            type Value = f64;
            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str("seconds since 1970, \"distantPast\" or \"distantFuture\"")
            }
            fn visit_f64<E: Error>(self, x: f64) -> Result<f64, E> {
                Ok(x)
            }
            fn visit_i64<E: Error>(self, x: i64) -> Result<f64, E> {
                Ok(x as f64)
            }
            fn visit_u64<E: Error>(self, x: u64) -> Result<f64, E> {
                Ok(x as f64)
            }
            fn visit_str<E: Error>(self, s: &str) -> Result<f64, E> {
                match s {
                    "distantPast" => Ok(f64::NEG_INFINITY),
                    "distantFuture" => Ok(f64::INFINITY),
                    other => Err(E::custom(format!("not a time: {other:?}"))),
                }
            }
        }
        d.deserialize_any(V)
    }
}

/// A time as Anthropic's replies write it: a number of seconds (a number above 1e12 is
/// milliseconds), or an ISO 8601 text with a zone, with or without fractional seconds.
pub fn parse_date(v: Option<&Value>) -> Option<Epoch> {
    match v {
        Some(Value::Number(n)) => {
            let x = n.as_f64()?;
            Some(if x > 1e12 { x / 1000.0 } else { x })
        }
        Some(Value::String(s)) => parse_iso(s),
        _ => None,
    }
}

/// `YYYY-MM-DDTHH:MM:SS[.fraction](Z|+HH|-HH|+HH:MM|-HH:MM|+HHMM|-HHMM)`, with white space
/// round it ignored. Where this differs from Foundation's `ISO8601DateFormatter`, see
/// `docs/model.md`.
pub fn parse_iso(s: &str) -> Option<Epoch> {
    let s = s.trim();
    let b = s.as_bytes();
    let digits = |from: usize, n: usize| -> Option<i64> {
        let part = b.get(from..from + n)?;
        if !part.iter().all(u8::is_ascii_digit) {
            return None;
        }
        part.iter()
            .try_fold(0i64, |acc, d| Some(acc * 10 + i64::from(d - b'0')))
    };
    let year = digits(0, 4)?;
    if *b.get(4)? != b'-' {
        return None;
    }
    let month = digits(5, 2)?;
    if *b.get(7)? != b'-' {
        return None;
    }
    let day = digits(8, 2)?;
    if *b.get(10)? != b'T' {
        return None;
    }
    let hour = digits(11, 2)?;
    if *b.get(13)? != b':' {
        return None;
    }
    let minute = digits(14, 2)?;
    if *b.get(16)? != b':' {
        return None;
    }
    let second = digits(17, 2)?;
    let mut i = 19;
    let mut fraction = 0.0;
    if b.get(i) == Some(&b'.') {
        let start = i + 1;
        let mut end = start;
        while b.get(end).is_some_and(u8::is_ascii_digit) {
            end += 1;
        }
        if end == start {
            return None;
        }
        fraction = format!("0.{}", &s[start..end]).parse::<f64>().ok()?;
        i = end;
    }
    let offset = match b.get(i)? {
        b'Z' if i + 1 == b.len() => 0,
        sign @ (b'+' | b'-') => {
            let h = digits(i + 1, 2)?;
            let (m, used) = if b.get(i + 3) == Some(&b':') {
                (digits(i + 4, 2)?, 6)
            } else if i + 3 == b.len() {
                (0, 3)
            } else {
                (digits(i + 3, 2)?, 5)
            };
            if i + used != b.len() || h > 23 || m > 59 {
                return None;
            }
            let secs = h * 3600 + m * 60;
            if *sign == b'+' {
                secs
            } else {
                -secs
            }
        }
        _ => return None,
    };
    if !(1..=12).contains(&month)
        || day < 1
        || day > days_in_month(year, month)
        || hour > 23
        || minute > 59
        || second > 59
    {
        return None;
    }
    let days = days_from_civil(year, month, day);
    let whole = days * 86_400 + hour * 3600 + minute * 60 + second - offset;
    Some(whole as f64 + fraction)
}

fn is_leap(y: i64) -> bool {
    (y % 4 == 0 && y % 100 != 0) || y % 400 == 0
}

pub(crate) fn days_in_month(y: i64, m: i64) -> i64 {
    match m {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        _ if is_leap(y) => 29,
        _ => 28,
    }
}

/// Days from 1970-01-01 to the civil date (proleptic Gregorian; Howard Hinnant's algorithm).
pub(crate) fn days_from_civil(y: i64, m: i64, d: i64) -> i64 {
    let y = if m <= 2 { y - 1 } else { y };
    let era = (if y >= 0 { y } else { y - 399 }) / 400;
    let yoe = y - era * 400;
    let doy = (153 * (if m > 2 { m - 3 } else { m + 9 }) + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

/// The civil date (year, month, day) that many days after 1970-01-01: the inverse of
/// [`days_from_civil`].
pub(crate) fn civil_from_days(days: i64) -> (i64, i64, i64) {
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = yoe + era * 400 + i64::from(month <= 2);
    (year, month, day)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn iso_forms() {
        assert_eq!(parse_iso("2027-01-15T10:00:00Z"), Some(1_800_007_200.0));
        assert_eq!(parse_iso("2027-01-15T10:00:00.500Z"), Some(1_800_007_200.5));
        assert_eq!(
            parse_iso("2027-01-15T02:00:00-08:00"),
            Some(1_800_007_200.0)
        );
        assert_eq!(parse_iso("2027-01-15T12:00:00+0200"), Some(1_800_007_200.0));
        // an hours-only offset, and white space round the text
        assert_eq!(parse_iso("2027-01-15T12:00:00+02"), Some(1_800_007_200.0));
        assert_eq!(parse_iso("2027-01-15T04:00:00-06"), Some(1_800_007_200.0));
        assert_eq!(parse_iso("  2027-01-15T10:00:00Z\n"), Some(1_800_007_200.0));
        assert_eq!(parse_iso("2027-01-15T12:00:00+2"), None);
        assert_eq!(parse_iso("2027-01-15"), None);
        assert_eq!(parse_iso("2027-02-30T10:00:00Z"), None);
        assert_eq!(parse_iso("2027-01-15T10:00:00"), None);
    }

    #[test]
    fn numbers() {
        assert_eq!(
            parse_date(Some(&Value::from(1_800_259_200_000u64))),
            Some(1_800_259_200.0)
        );
        assert_eq!(
            parse_date(Some(&Value::from(1_800_259_200u64))),
            Some(1_800_259_200.0)
        );
        assert_eq!(parse_date(Some(&Value::Null)), None);
    }
}
