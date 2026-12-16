//! Amounts and prices: integers only, never floats (docs/spec/shared.md).

use serde::{Deserialize, Serialize};
use std::fmt;

/// A quantity in a coin's smallest unit. Arithmetic is checked: overflow is an error, never a wrap.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(transparent)]
pub struct Amount(pub u64);

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum AmountError {
    #[error("the amount is empty")]
    Empty,
    #[error("'{0}' is not a plain decimal number (digits and one decimal point only; no signs, no exponents)")]
    Malformed(String),
    #[error("this coin has {max} decimal places, but the amount has {got}")]
    TooManyDecimals { max: u8, got: usize },
    #[error("the amount is too large")]
    Overflow,
}

impl Amount {
    pub const ZERO: Amount = Amount(0);

    pub fn checked_add(self, o: Amount) -> Option<Amount> {
        self.0.checked_add(o.0).map(Amount)
    }

    pub fn checked_sub(self, o: Amount) -> Option<Amount> {
        self.0.checked_sub(o.0).map(Amount)
    }

    pub fn is_zero(self) -> bool {
        self.0 == 0
    }

    /// Parse a decimal string such as `"1.5"` exactly, with integer maths.
    /// Rejects negatives, signs, exponents, whitespace, more decimals than the coin has, and overflow.
    pub fn parse(s: &str, decimals: u8) -> Result<Amount, AmountError> {
        if s.is_empty() {
            return Err(AmountError::Empty);
        }
        let (int_part, frac_part) = match s.split_once('.') {
            Some((i, f)) => (i, f),
            None => (s, ""),
        };
        let digits_ok = |p: &str| p.bytes().all(|b| b.is_ascii_digit());
        if !digits_ok(int_part) || !digits_ok(frac_part) || (int_part.is_empty() && frac_part.is_empty()) || (s.contains('.') && frac_part.is_empty())
        {
            return Err(AmountError::Malformed(s.to_string()));
        }
        if frac_part.len() > decimals as usize {
            return Err(AmountError::TooManyDecimals { max: decimals, got: frac_part.len() });
        }
        let scale = 10u64.checked_pow(decimals as u32).ok_or(AmountError::Overflow)?;
        let whole = if int_part.is_empty() { 0 } else { int_part.parse::<u64>().map_err(|_| AmountError::Overflow)? };
        let mut frac = 0u64;
        if !frac_part.is_empty() {
            let padded = format!("{frac_part:0<width$}", width = decimals as usize);
            frac = padded.parse::<u64>().map_err(|_| AmountError::Overflow)?;
        }
        whole.checked_mul(scale).and_then(|w| w.checked_add(frac)).map(Amount).ok_or(AmountError::Overflow)
    }

    /// Format with exactly the coin's decimals, trimming trailing zeros but keeping at least one digit
    /// after the point (`1.5`, `2.0`).
    pub fn format(self, decimals: u8) -> String {
        let scale = 10u64.pow(decimals as u32);
        let (whole, frac) = (self.0 / scale, self.0 % scale);
        if decimals == 0 {
            return whole.to_string();
        }
        let mut f = format!("{frac:0width$}", width = decimals as usize);
        while f.len() > 1 && f.ends_with('0') {
            f.pop();
        }
        format!("{whole}.{f}")
    }
}

impl fmt::Display for Amount {
    /// The raw smallest-unit count. Use [`Amount::format`] to show it to people.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}", self.0)
    }
}

/// How to round when a conversion is not exact. Always stated by the caller.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Rounding {
    Down,
    Up,
}

/// A rational price: `num` quote smallest units per `den` base smallest units. Both are non-zero.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct Price {
    pub quote_per_base_num: u64,
    pub quote_per_base_den: u64,
}

impl Price {
    pub fn new(num: u64, den: u64) -> Option<Price> {
        (num > 0 && den > 0).then_some(Price { quote_per_base_num: num, quote_per_base_den: den })
    }

    /// Reads a price written as "quote coins per one base coin", such as `50.5`, exactly (no floating point). The result is
    /// in smallest units: `quote_units = base_units * num / den`. `None` if the text is not a plain positive decimal with at
    /// most 18 decimals, or the exact fraction does not fit in `u64`.
    pub fn from_decimal(text: &str, base_decimals: u32, quote_decimals: u32) -> Option<Price> {
        let t = text.trim();
        let (int, frac) = t.split_once('.').unwrap_or((t, ""));
        if int.is_empty() && frac.is_empty() || frac.len() > 18 || int.len() > 18 {
            return None;
        }
        if !int.bytes().chain(frac.bytes()).all(|b| b.is_ascii_digit()) {
            return None;
        }
        let digits: u128 = format!("{int}{frac}").parse().ok()?;
        let pow10 = |n: u32| 10u128.checked_pow(n);
        let num = digits.checked_mul(pow10(quote_decimals)?)?;
        let den = pow10(frac.len() as u32)?.checked_mul(pow10(base_decimals)?)?;
        let g = gcd(num, den);
        if g == 0 {
            return None;
        }
        Price::new(u64::try_from(num / g).ok()?, u64::try_from(den / g).ok()?)
    }

    /// The price as text, quote coins per base coin with 8 decimals (cut, not rounded), such as `50.50000000`.
    pub fn to_decimal(&self, base_decimals: u32, quote_decimals: u32) -> String {
        format_scaled8(self.scaled8(base_decimals, quote_decimals))
    }

    /// The price in quote coins per base coin times 10^8 (cut, not rounded): `to_decimal` as an integer.
    pub fn scaled8(&self, base_decimals: u32, quote_decimals: u32) -> u128 {
        let n = self.quote_per_base_num as u128 * 10u128.pow(base_decimals) * 100_000_000;
        let d = self.quote_per_base_den as u128 * 10u128.pow(quote_decimals);
        n / d.max(1)
    }

    /// `quote * den / num` in `u128`, rounded as asked: how much base coin the given quote coin amount is worth at this
    /// price. `None` if the result does not fit in `u64`.
    pub fn base_for_quote(&self, quote: Amount, rounding: Rounding) -> Option<Amount> {
        let n = quote.0 as u128 * self.quote_per_base_den as u128;
        let d = self.quote_per_base_num as u128;
        let b = match rounding {
            Rounding::Down => n / d,
            Rounding::Up => n.div_ceil(d),
        };
        u64::try_from(b).ok().map(Amount)
    }

    /// `base * num / den` in `u128`, rounded as asked. `None` if the result does not fit in `u64`.
    pub fn quote_for_base(&self, base: Amount, rounding: Rounding) -> Option<Amount> {
        let n = base.0 as u128 * self.quote_per_base_num as u128;
        let d = self.quote_per_base_den as u128;
        let q = match rounding {
            Rounding::Down => n / d,
            Rounding::Up => n.div_ceil(d),
        };
        u64::try_from(q).ok().map(Amount)
    }
}

/// A price times 10^8 written with 8 decimals, such as `50.50000000`.
pub fn format_scaled8(v: u128) -> String {
    format!("{}.{:08}", v / 100_000_000, v % 100_000_000)
}

fn gcd(mut a: u128, mut b: u128) -> u128 {
    while b != 0 {
        (a, b) = (b, a % b);
    }
    a
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn base_for_quote_goes_back_the_other_way() {
        let price = Price::new(5, 1).unwrap(); // 5 quote units per base unit
        assert_eq!(price.base_for_quote(Amount(100), Rounding::Down), Some(Amount(20)));
        assert_eq!(price.base_for_quote(Amount(101), Rounding::Down), Some(Amount(20)));
        assert_eq!(price.base_for_quote(Amount(101), Rounding::Up), Some(Amount(21)));
        // rounded up, the base amount is always worth at least the quote amount
        for q in [1u64, 7, 99, 100_000] {
            let b = price.base_for_quote(Amount(q), Rounding::Up).unwrap();
            assert!(price.quote_for_base(b, Rounding::Down).unwrap().0 >= q);
        }
    }

    #[test]
    fn parses_exactly() {
        assert_eq!(Amount::parse("1.5", 8), Ok(Amount(150_000_000)));
        assert_eq!(Amount::parse("1.5", 6), Ok(Amount(1_500_000)));
        assert_eq!(Amount::parse("0.00000001", 8), Ok(Amount(1)));
        assert_eq!(Amount::parse("42", 8), Ok(Amount(4_200_000_000)));
        assert_eq!(Amount::parse(".5", 8), Ok(Amount(50_000_000)));
        assert_eq!(Amount::parse("0", 8), Ok(Amount(0)));
    }

    #[test]
    fn pec_has_six_decimals() {
        assert_eq!(Amount::parse("0.000001", 6), Ok(Amount(1)));
        assert_eq!(Amount::parse("0.0000001", 6), Err(AmountError::TooManyDecimals { max: 6, got: 7 }));
    }

    #[test]
    fn rejects_bad_input() {
        for bad in ["", "-1", "+1", "1e3", "1.", ".", "1.2.3", " 1", "1 ", "0x10", "1,5", "NaN", "１"] {
            assert!(Amount::parse(bad, 8).is_err(), "{bad:?} should be rejected");
        }
        assert_eq!(Amount::parse("0.123456789", 8), Err(AmountError::TooManyDecimals { max: 8, got: 9 }));
        assert_eq!(Amount::parse("184467440737.09551616", 8), Err(AmountError::Overflow));
        assert!(Amount::parse("184467440737.09551615", 8).is_ok());
        assert_eq!(Amount::parse("99999999999999999999", 8), Err(AmountError::Overflow));
    }

    #[test]
    fn formats_with_trimmed_zeros() {
        assert_eq!(Amount(150_000_000).format(8), "1.5");
        assert_eq!(Amount(200_000_000).format(8), "2.0");
        assert_eq!(Amount(1).format(8), "0.00000001");
        assert_eq!(Amount(1).format(6), "0.000001");
        assert_eq!(Amount(0).format(8), "0.0");
        assert_eq!(Amount(u64::MAX).format(8), "184467440737.09551615");
    }

    #[test]
    fn round_trips() {
        for decimals in [0u8, 6, 8] {
            let mut x = 1u64;
            for _ in 0..200 {
                x = x.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
                for v in [x, x >> 20, x >> 45, x % 1000] {
                    let a = Amount(v);
                    assert_eq!(Amount::parse(&a.format(decimals), decimals), Ok(a), "v={v} d={decimals}");
                }
            }
        }
    }

    #[test]
    fn checked_arithmetic() {
        assert_eq!(Amount(u64::MAX).checked_add(Amount(1)), None);
        assert_eq!(Amount(1).checked_sub(Amount(2)), None);
        assert_eq!(Amount(5).checked_sub(Amount(2)), Some(Amount(3)));
    }

    #[test]
    fn price_converts_with_stated_rounding() {
        let p = Price::new(3, 2).unwrap();
        assert_eq!(p.quote_for_base(Amount(5), Rounding::Down), Some(Amount(7)));
        assert_eq!(p.quote_for_base(Amount(5), Rounding::Up), Some(Amount(8)));
        assert_eq!(p.quote_for_base(Amount(4), Rounding::Up), Some(Amount(6)));
        assert!(Price::new(0, 1).is_none() && Price::new(1, 0).is_none());
        let big = Price::new(u64::MAX, 1).unwrap();
        assert_eq!(big.quote_for_base(Amount(2), Rounding::Down), None);
    }

    #[test]
    fn decimal_prices_are_exact() {
        // 50 RDD per LTC, both with 8 decimals: 50 units per unit
        assert_eq!(Price::from_decimal("50", 8, 8), Price::new(50, 1));
        // 0.5 quote per base: one quote unit per two base units
        assert_eq!(Price::from_decimal("0.5", 8, 8), Price::new(1, 2));
        // different decimals: base has 8, quote has 6: 1 base coin = 2 quote coins = 2_000_000 units per 100_000_000
        assert_eq!(Price::from_decimal("2", 8, 6), Price::new(1, 50));
        assert_eq!(Price::from_decimal(" 1.25 ", 8, 8), Price::new(5, 4));
        for bad in ["", ".", "-1", "1e3", "0", "0.0", "1.2.3", "abc", "1,5", "1.1234567890123456789"] {
            assert_eq!(Price::from_decimal(bad, 8, 8), None, "{bad}");
        }
        assert_eq!(Price::from_decimal("99999999999999999999", 8, 8), None, "too long");
        let p = Price::from_decimal("50.5", 8, 8).unwrap();
        assert_eq!(p.to_decimal(8, 8), "50.50000000");
        assert_eq!(Price::from_decimal("0.00000001", 8, 8).unwrap().to_decimal(8, 8), "0.00000001");
        assert_eq!(Price::from_decimal("2", 8, 6).unwrap().to_decimal(8, 6), "2.00000000");
        // converting a base amount uses the exact fraction
        let p = Price::from_decimal("1.5", 8, 8).unwrap();
        assert_eq!(p.quote_for_base(Amount(3), Rounding::Down), Some(Amount(4)));
        assert_eq!(p.quote_for_base(Amount(3), Rounding::Up), Some(Amount(5)));
    }
}
