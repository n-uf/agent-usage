//! Exact decimal amounts for credits and extra spend.
//!
//! Money is never a float inside the model: an amount is a whole number of units at a fixed
//! number of decimal places (`420` at 2 places is `4.20`). Whatever the source said stays
//! exactly: `"4.20"` prints as `4.20`, `6.4` as `6.4`. An amount that is not known is
//! `None` at the call site, never a zero.

use serde_json::Number;
use std::cmp::Ordering;
use std::fmt;

/// The most decimal places an amount may carry.
const MAX_SCALE: u32 = 30;

/// A decimal number: `mantissa / 10^scale`.
#[derive(Clone, Copy, Debug)]
pub struct Decimal {
    mantissa: i128,
    scale: u32,
}

impl Decimal {
    /// `mantissa / 10^scale`.
    pub fn new(mantissa: i128, scale: u32) -> Option<Decimal> {
        (scale <= MAX_SCALE).then_some(Decimal { mantissa, scale })
    }

    /// Reads `-12.50`, `7`, `0.001` (no exponent, no spaces).
    pub fn parse(s: &str) -> Option<Decimal> {
        let (negative, rest) = match s.strip_prefix('-') {
            Some(r) => (true, r),
            None => (false, s),
        };
        let (whole, frac) = match rest.split_once('.') {
            Some((w, f)) => (w, f),
            None => (rest, ""),
        };
        if whole.is_empty()
            || !whole.bytes().all(|c| c.is_ascii_digit())
            || !frac.bytes().all(|c| c.is_ascii_digit())
        {
            return None;
        }
        if frac.len() as u32 > MAX_SCALE {
            return None;
        }
        let digits = format!("{whole}{frac}");
        let mantissa: i128 = digits.parse().ok()?;
        Some(Decimal {
            mantissa: if negative { -mantissa } else { mantissa },
            scale: frac.len() as u32,
        })
    }

    /// A JSON number as written, for an integer (it keeps all its digits). A fraction has
    /// already passed through an `f64` by the time `serde_json` hands it over (this crate does
    /// not enable `serde_json`'s `arbitrary_precision`, which would change `Number` for every
    /// user of the dependency), so it is read from the shortest decimal text that reads back as
    /// that `f64`: `4.2` is `4.2`, not `4.2000000000000002`, but a fraction with more than 15
    /// or 17 significant digits is not kept exactly. Amounts of the usage replies are integers
    /// of minor units, so this only touches `used_credits` and `monthly_limit` with a
    /// fraction, which Anthropic does not send. Hosts that hold exact text should use
    /// [`Decimal::parse`].
    pub fn from_json(n: &Number) -> Option<Decimal> {
        if let Some(i) = n.as_i64() {
            return Some(Decimal {
                mantissa: i128::from(i),
                scale: 0,
            });
        }
        if let Some(u) = n.as_u64() {
            return Some(Decimal {
                mantissa: i128::from(u),
                scale: 0,
            });
        }
        let f = n.as_f64()?;
        if !f.is_finite() {
            return None;
        }
        // Rust prints an f64 without an exponent, with the shortest digits that read back.
        Decimal::parse(&format!("{f}"))
    }

    /// A whole number of minor units at `exponent` decimal places: `420`, `2` is `4.20`. A
    /// negative exponent scales up. `None` when the exponent is out of range (`-18..=18`).
    pub fn from_minor(minor: &Number, exponent: i64) -> Option<Decimal> {
        let m = Decimal::from_json(minor)?;
        if !(-18..=18).contains(&exponent) {
            return None;
        }
        if exponent >= 0 {
            let scale = m.scale.checked_add(exponent as u32)?;
            (scale <= MAX_SCALE).then_some(Decimal {
                mantissa: m.mantissa,
                scale,
            })
        } else {
            let up = 10i128.checked_pow((-exponent) as u32)?;
            Some(Decimal {
                mantissa: m.mantissa.checked_mul(up)?,
                scale: m.scale,
            })
        }
    }

    /// This amount divided by 10^`places`.
    pub fn shift_down(self, places: u32) -> Option<Decimal> {
        let scale = self.scale.checked_add(places)?;
        (scale <= MAX_SCALE).then_some(Decimal {
            mantissa: self.mantissa,
            scale,
        })
    }

    /// This amount times 10^`places`: `0.07` moved by 2 is `7`. `None` when it does not fit.
    pub fn shift_up(self, places: u32) -> Option<Decimal> {
        if places <= self.scale {
            return Some(Decimal {
                mantissa: self.mantissa,
                scale: self.scale - places,
            });
        }
        let up = 10i128.checked_pow(places - self.scale)?;
        Some(Decimal {
            mantissa: self.mantissa.checked_mul(up)?,
            scale: 0,
        })
    }

    /// The exact sum, at the finer of the two scales. `None` when it does not fit.
    pub fn checked_add(self, other: Decimal) -> Option<Decimal> {
        let scale = self.scale.max(other.scale);
        let (a, b) = self.aligned_at(other, scale)?;
        Some(Decimal {
            mantissa: a.checked_add(b)?,
            scale,
        })
    }

    /// The exact difference, at the finer of the two scales. `None` when it does not fit.
    pub fn checked_sub(self, other: Decimal) -> Option<Decimal> {
        let negated = Decimal {
            mantissa: other.mantissa.checked_neg()?,
            scale: other.scale,
        };
        self.checked_add(negated)
    }

    /// Less than zero.
    pub fn is_negative(&self) -> bool {
        self.mantissa < 0
    }

    /// The nearest `f64` (for the contract's numeric output only; the model keeps the decimal).
    pub fn to_f64(self) -> f64 {
        self.to_string().parse().unwrap_or(f64::NAN)
    }

    /// How `self / whole` stands against `num / den`, exactly, whatever the scales and however
    /// large the numbers. `whole` and `den` are above zero.
    pub(crate) fn cmp_ratio(self, whole: Decimal, num: i128, den: u128) -> Ordering {
        let sign = self.mantissa.signum();
        if sign != num.signum() {
            return sign.cmp(&num.signum());
        }
        // both sides times both denominators and both powers of ten
        let mine = product([self.mantissa.unsigned_abs(), ten_to(whole.scale), den]);
        let theirs = product([
            num.unsigned_abs(),
            ten_to(self.scale),
            whole.mantissa.unsigned_abs(),
        ]);
        let by_size = mine.iter().rev().cmp(theirs.iter().rev());
        if sign < 0 {
            by_size.reverse()
        } else {
            by_size
        }
    }

    /// `self` as a percent of `whole`, which is above zero: the nearest `f64` while both have a
    /// usual number of digits. For output only: a threshold is [`Decimal::cmp_ratio`]'s.
    pub(crate) fn percent_of(self, whole: Decimal) -> f64 {
        let exact = || {
            let (a, b) = self.aligned_at(whole, self.scale.max(whole.scale))?;
            let hundredfold = u128::try_from(a).ok()?.checked_mul(100)?;
            let b = u128::try_from(b).ok().filter(|b| *b < 1 << 73)?;
            Some(nearest_ratio(hundredfold, b))
        };
        exact().unwrap_or_else(|| self.to_f64() * 100.0 / whole.to_f64())
    }

    fn aligned_at(self, other: Decimal, scale: u32) -> Option<(i128, i128)> {
        let up = |d: Decimal| d.mantissa.checked_mul(10i128.checked_pow(scale - d.scale)?);
        Some((up(self)?, up(other)?))
    }

    /// The digits as text: the sign, the whole part without leading zeros (`""` for none) and
    /// the fraction without trailing zeros. Two equal values give the same triple whatever
    /// their scales, so it never overflows.
    fn parts(self) -> (bool, String, String) {
        let digits = self.mantissa.unsigned_abs().to_string();
        let scale = self.scale as usize;
        let padded = if digits.len() <= scale {
            format!("{}{digits}", "0".repeat(scale + 1 - digits.len()))
        } else {
            digits
        };
        let (whole, frac) = padded.split_at(padded.len() - scale);
        let whole = whole.trim_start_matches('0').to_string();
        let frac = frac.trim_end_matches('0').to_string();
        let zero = whole.is_empty() && frac.is_empty();
        (self.mantissa < 0 && !zero, whole, frac)
    }

    /// `self > other + 0.001`: how the agent notices that spending went up.
    pub fn exceeds_by_more_than_a_milli(self, other: Decimal) -> bool {
        let scale = self.scale.max(other.scale).max(3);
        if let (Some((a, b)), Some(milli)) =
            (self.aligned_at(other, scale), 10i128.checked_pow(scale - 3))
        {
            if let Some(limit) = b.checked_add(milli) {
                return a > limit;
            }
        }
        // the amounts are too big to put side by side: past the milli only if past `other`
        // (a milli is below what a value of that size can tell apart)
        self > other
    }
}

/// 10^`scale`, for a decimal's scale: 10^[`MAX_SCALE`] fits.
fn ten_to(scale: u32) -> u128 {
    10u128.pow(scale)
}

/// The whole product of three numbers, the lowest 64 bits first. 3 x 128 bits: nothing is lost.
fn product(factors: [u128; 3]) -> [u64; 6] {
    let mut out = [1, 0, 0, 0, 0, 0];
    for factor in factors {
        let mut next = [0u64; 6];
        for (i, half) in [factor as u64, (factor >> 64) as u64].iter().enumerate() {
            let mut carry = 0u128;
            for j in 0..out.len() - i {
                // at most (2^64 - 1)^2 + 2 (2^64 - 1), which is 2^128 - 1
                let sum = u128::from(out[j]) * u128::from(*half) + u128::from(next[i + j]) + carry;
                next[i + j] = sum as u64;
                carry = sum >> 64;
            }
        }
        out = next;
    }
    out
}

/// `n / d` as the nearest `f64`, for a `d` from 1 to 2^73 (close to it for a larger one). A larger
/// `n` never gives a smaller number.
pub(crate) fn nearest_ratio(n: u128, d: u128) -> f64 {
    if n == 0 {
        return 0.0;
    }
    // the quotient with 55 bits or more, the last one set when something is left over: enough for
    // the one rounding, `as f64`, to go the right way. Dividing by a power of two rounds nothing.
    let up = n.leading_zeros();
    let shifted = n << up;
    let quotient = (shifted / d) | u128::from(shifted % d != 0);
    quotient as f64 / (1u128 << up) as f64
}

impl PartialEq for Decimal {
    fn eq(&self, other: &Self) -> bool {
        self.cmp(other) == Ordering::Equal
    }
}

impl Eq for Decimal {}

impl PartialOrd for Decimal {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

/// Compared by value at any scale: `1.5` equals `1.50`, `-0` equals `0`, and no pair of
/// amounts is left unordered, however many places either has.
impl Ord for Decimal {
    fn cmp(&self, other: &Self) -> Ordering {
        // the usual case, in integers
        if let Some((a, b)) = self.aligned_at(*other, self.scale.max(other.scale)) {
            return a.cmp(&b);
        }
        let (neg_a, whole_a, frac_a) = self.parts();
        let (neg_b, whole_b, frac_b) = other.parts();
        let magnitude = |wa: &str, fa: &str, wb: &str, fb: &str| {
            wa.len()
                .cmp(&wb.len())
                .then_with(|| wa.cmp(wb))
                .then_with(|| fa.cmp(fb))
        };
        match (neg_a, neg_b) {
            (false, true) => Ordering::Greater,
            (true, false) => Ordering::Less,
            (false, false) => magnitude(&whole_a, &frac_a, &whole_b, &frac_b),
            (true, true) => magnitude(&whole_b, &frac_b, &whole_a, &frac_a),
        }
    }
}

/// In JSON a decimal is its exact text (`"4.20"`): a number would pass through a float.
impl serde::Serialize for Decimal {
    fn serialize<S: serde::Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        s.collect_str(self)
    }
}

/// Reads the exact text (`"4.20"`); a JSON integer is read as a whole number, any other number
/// is refused (it would have been through a float).
impl<'de> serde::Deserialize<'de> for Decimal {
    fn deserialize<D: serde::Deserializer<'de>>(d: D) -> Result<Decimal, D::Error> {
        use serde::de::{Error, Visitor};
        struct V;
        impl Visitor<'_> for V {
            type Value = Decimal;
            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str("a decimal as text, like \"4.20\"")
            }
            fn visit_str<E: Error>(self, s: &str) -> Result<Decimal, E> {
                Decimal::parse(s).ok_or_else(|| E::custom(format!("not a decimal amount: {s:?}")))
            }
            fn visit_i64<E: Error>(self, i: i64) -> Result<Decimal, E> {
                Ok(Decimal {
                    mantissa: i128::from(i),
                    scale: 0,
                })
            }
            fn visit_u64<E: Error>(self, i: u64) -> Result<Decimal, E> {
                Ok(Decimal {
                    mantissa: i128::from(i),
                    scale: 0,
                })
            }
        }
        d.deserialize_any(V)
    }
}

/// An amount as an event or a snapshot carries it, **never refusing the whole**: `null`, a
/// missing member and anything that is not an amount this crate can hold are `None` (the amount
/// is simply unknown). Used for the amounts of a credit (`#[serde(default, deserialize_with =
/// "crate::decimal::lenient")]`); a status file's amounts do not come through here
/// (`record::decode_credits` reads them, strictly). What is an amount: exact text
/// (`"4.20"`, `"-0.5"`, up to 30 places and what fits an `i128`) or a JSON integer. Not an
/// amount, so unknown: text with an exponent (`"1e3"`) or garbage, a number with a fraction
/// (it would have been through a float), an amount too large for an `i128`, a boolean, a list
/// or an object.
pub(crate) fn lenient<'de, D: serde::Deserializer<'de>>(d: D) -> Result<Option<Decimal>, D::Error> {
    use serde::de::{Error, IgnoredAny, MapAccess, SeqAccess, Visitor};
    struct V;
    impl<'de> Visitor<'de> for V {
        type Value = Option<Decimal>;
        fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
            f.write_str("an amount, or anything (an amount that cannot be one is unknown)")
        }
        fn visit_str<E: Error>(self, s: &str) -> Result<Self::Value, E> {
            Ok(Decimal::parse(s))
        }
        fn visit_i64<E: Error>(self, i: i64) -> Result<Self::Value, E> {
            Ok(Some(Decimal {
                mantissa: i128::from(i),
                scale: 0,
            }))
        }
        fn visit_u64<E: Error>(self, i: u64) -> Result<Self::Value, E> {
            Ok(Some(Decimal {
                mantissa: i128::from(i),
                scale: 0,
            }))
        }
        fn visit_i128<E: Error>(self, i: i128) -> Result<Self::Value, E> {
            Ok(Some(Decimal {
                mantissa: i,
                scale: 0,
            }))
        }
        fn visit_f64<E: Error>(self, _: f64) -> Result<Self::Value, E> {
            Ok(None)
        }
        fn visit_bool<E: Error>(self, _: bool) -> Result<Self::Value, E> {
            Ok(None)
        }
        fn visit_unit<E: Error>(self) -> Result<Self::Value, E> {
            Ok(None)
        }
        fn visit_none<E: Error>(self) -> Result<Self::Value, E> {
            Ok(None)
        }
        fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<Self::Value, A::Error> {
            while seq.next_element::<IgnoredAny>()?.is_some() {}
            Ok(None)
        }
        fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Self::Value, A::Error> {
            while map.next_entry::<IgnoredAny, IgnoredAny>()?.is_some() {}
            Ok(None)
        }
    }
    d.deserialize_any(V)
}

impl fmt::Display for Decimal {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let sign = if self.mantissa < 0 { "-" } else { "" };
        let digits = self.mantissa.unsigned_abs().to_string();
        if self.scale == 0 {
            return write!(f, "{sign}{digits}");
        }
        let scale = self.scale as usize;
        let padded = if digits.len() <= scale {
            format!("{}{digits}", "0".repeat(scale + 1 - digits.len()))
        } else {
            digits
        };
        let (whole, frac) = padded.split_at(padded.len() - scale);
        write!(f, "{sign}{whole}.{frac}")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn prints_exactly() {
        assert_eq!(Decimal::new(420, 2).unwrap().to_string(), "4.20");
        assert_eq!(Decimal::new(5, 3).unwrap().to_string(), "0.005");
        assert_eq!(Decimal::new(-5, 3).unwrap().to_string(), "-0.005");
        assert_eq!(Decimal::new(7, 0).unwrap().to_string(), "7");
        assert_eq!(Decimal::parse("6.4").unwrap().to_string(), "6.4");
        assert_eq!(Decimal::parse("-12.50").unwrap().to_string(), "-12.50");
    }

    #[test]
    fn from_json_numbers() {
        let n: serde_json::Value = serde_json::from_str("4.2").unwrap();
        let Some(serde_json::Value::Number(n)) = Some(n) else {
            panic!()
        };
        assert_eq!(Decimal::from_json(&n).unwrap().to_string(), "4.2");
        let m: serde_json::Value = serde_json::from_str("420").unwrap();
        let serde_json::Value::Number(m) = m else {
            panic!()
        };
        assert_eq!(Decimal::from_minor(&m, 2).unwrap().to_string(), "4.20");
        assert_eq!(Decimal::from_minor(&m, 0).unwrap().to_string(), "420");
        assert!(Decimal::from_minor(&m, 40).is_none());
    }

    #[test]
    fn compares_across_scales() {
        let a = Decimal::parse("4.2").unwrap();
        let b = Decimal::parse("4.20").unwrap();
        assert_eq!(a, b);
        assert!(!Decimal::parse("4.2005")
            .unwrap()
            .exceeds_by_more_than_a_milli(a));
        assert!(Decimal::parse("4.2011")
            .unwrap()
            .exceeds_by_more_than_a_milli(a));
        assert!(Decimal::parse("4.3")
            .unwrap()
            .exceeds_by_more_than_a_milli(b));
        assert!(!a.exceeds_by_more_than_a_milli(b));
    }

    #[test]
    fn sums_and_shifts_are_exact_or_nothing() {
        let d = |s| Decimal::parse(s).unwrap();
        // the sum a float gets wrong
        assert_eq!(d("0.1").checked_add(d("0.2")).unwrap().to_string(), "0.3");
        assert_eq!(d("100").checked_sub(d("62.5")).unwrap().to_string(), "37.5");
        assert_eq!(
            d("4.20").checked_sub(d("50")).unwrap().to_string(),
            "-45.80"
        );
        assert_eq!(d("0.07").shift_up(2).unwrap().to_string(), "7");
        assert_eq!(d("0.0705").shift_up(2).unwrap().to_string(), "7.05");
        assert_eq!(d("1").shift_up(2).unwrap().to_string(), "100");
        let big = Decimal::new(i128::MAX, 0).unwrap();
        assert!(big.checked_add(d("1")).is_none());
        assert!(big.shift_up(1).is_none());
        assert!(d("1")
            .checked_sub(Decimal::new(i128::MIN, 0).unwrap())
            .is_none());
    }

    #[test]
    fn a_product_keeps_every_bit() {
        assert_eq!(product([0, u128::MAX, u128::MAX]), [0; 6]);
        assert_eq!(product([6, 7, 1]), [42, 0, 0, 0, 0, 0]);
        assert_eq!(
            product([1 << 64, 1 << 64, 1 << 127]),
            [0, 0, 0, 1 << 63, 0, 0]
        );
        // (2^128 - 1)^3 = 2^384 - 3 * 2^256 + 3 * 2^128 - 1
        let max = u64::MAX;
        assert_eq!(product([u128::MAX; 3]), [max, max, 2, 0, max - 2, max]);
    }

    #[test]
    fn a_ratio_is_compared_exactly_at_any_size() {
        use Ordering::{Equal, Greater, Less};
        let d = |s| Decimal::parse(s).unwrap();
        for (part, whole, num, den, want) in [
            ("9.95", "10", 995, 1000, Equal),
            ("9.950", "10.0", 199, 200, Equal),
            ("0.199", "0.2", 995, 1000, Equal),
            ("99.4999999999999999", "100", 995, 1000, Less),
            ("99.5000000000000001", "100", 995, 1000, Greater),
            ("0", "3", 0, 7, Equal),
            ("0", "3", -1, 7, Greater),
            ("-1", "3", 0, 7, Less),
            ("-1", "3", -1, 3, Equal),
            ("-1", "3", -1, 4, Less),
            ("-1", "3", -1, 2, Greater),
        ] {
            assert_eq!(
                d(part).cmp_ratio(d(whole), num, den),
                want,
                "{part}/{whole}"
            );
        }
        // the ends of what a decimal and a ratio hold
        let (big, small) = (Decimal::new(i128::MAX, 0), Decimal::new(1, MAX_SCALE));
        let (big, small) = (big.unwrap(), small.unwrap());
        assert_eq!(big.cmp_ratio(small, i128::MAX, 1), Greater);
        assert_eq!(small.cmp_ratio(big, 1, u128::MAX), Less);
        assert_eq!(big.cmp_ratio(big, i128::MAX, i128::MAX as u128), Equal);
        assert_eq!(
            big.cmp_ratio(big, i128::MAX, i128::MAX as u128 + 1),
            Greater
        );
        let least = Decimal::new(i128::MIN, 0).unwrap();
        assert_eq!(least.cmp_ratio(big, -1, 1), Less);
        assert_eq!(least.cmp_ratio(big, i128::MIN, 1), Greater);
    }

    #[test]
    fn a_ratio_and_a_percent_are_the_nearest_float() {
        for (n, d, want) in [
            (0, 3, 0.0),
            (1, 3, 1.0 / 3.0),
            (4_286, 100, 42.86),
            (995, 10, 99.5),
            // halfway between two floats, to the even one, and just past halfway
            ((1 << 53) + 1, 1, 9_007_199_254_740_992.0),
            ((1 << 54) + 3, 2, 9_007_199_254_740_994.0),
            (u128::MAX, 1, 2f64.powi(128)),
        ] {
            assert_eq!(nearest_ratio(n, d), want, "{n}/{d}");
        }
        let d = |s| Decimal::parse(s).unwrap();
        assert_eq!(d("9.95").percent_of(d("10")), 99.5);
        assert_eq!(d("0.199").percent_of(d("0.2")), 99.5);
        assert_eq!(d("2.30").percent_of(d("10")), 23.0);
        assert_eq!(d("1").percent_of(d("3")), 100.0 / 3.0);
        assert_eq!(d("-1").percent_of(d("4")), -25.0);
        let big = Decimal::new(i128::MAX, 0).unwrap();
        assert_eq!(big.percent_of(big), 100.0);
    }

    #[test]
    fn equality_and_order_survive_scale_overflow() {
        // 10^38 does not fit an i128 once the other side has 30 places
        let big = Decimal::new(i128::MAX / 3, 0).unwrap();
        let tiny = Decimal::new(1, 30).unwrap();
        assert!(big > tiny);
        assert!(tiny < big);
        assert_ne!(big, tiny);
        // the same value at two scales that cannot be aligned in an i128
        let a = Decimal::new(10_i128.pow(37), 30).unwrap(); // 10^7
        let b = Decimal::new(10_000_000, 0).unwrap();
        assert_eq!(a, b);
        assert_eq!(a.cmp(&b), Ordering::Equal);
        let neg_big = Decimal::new(-(i128::MAX / 3), 0).unwrap();
        assert!(neg_big < tiny && neg_big < big);
        assert!(neg_big < Decimal::new(-1, 30).unwrap());
        // zero is zero whatever its sign and scale
        assert_eq!(Decimal::new(0, 30).unwrap(), Decimal::new(0, 0).unwrap());
        assert_eq!(Decimal::new(-0, 5).unwrap(), Decimal::new(0, 0).unwrap());
        // a fraction against the next digit
        assert!(Decimal::parse("0.5").unwrap() > Decimal::parse("0.49").unwrap());
        assert!(Decimal::new(i128::MAX / 3, 0)
            .unwrap()
            .exceeds_by_more_than_a_milli(tiny));
    }
}
