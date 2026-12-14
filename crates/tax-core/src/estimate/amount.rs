//! Exact money and rate arithmetic for the estimate engine.
//!
//! Tax math must be reproducible to the cent, so nothing here touches a
//! float: `Amount` is an integer count of cents and `Rate` is an integer
//! count of millionths (so 7.5% is 75_000); `MicroDollars` is a provider's
//! price or valuation at its published sub-cent precision, which becomes an
//! `Amount` through exactly one rounding. The family convention keeps money
//! on the wire as a string-decimal (`crate::money::Money`); these types are the
//! internal representation that parses from and renders back to it.

use std::fmt;
use std::iter::Sum;
use std::ops::{Add, AddAssign, Neg, Sub};

use crate::money::Money;
use serde::de::{self, Deserializer};
use serde::{Deserialize, Serialize, Serializer};

/// A signed money amount in whole cents.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Default)]
pub struct Amount(i64);

impl Amount {
    pub const ZERO: Amount = Amount(0);

    pub const fn from_cents(cents: i64) -> Self {
        Amount(cents)
    }

    /// Whole dollars. Test-only: every runtime path parses its amounts from
    /// the params file or the scenario, so nothing in production builds a
    /// figure from a bare integer.
    #[cfg(test)]
    pub const fn from_dollars(dollars: i64) -> Self {
        Amount(dollars * 100)
    }

    pub const fn cents(self) -> i64 {
        self.0
    }

    pub fn money(self) -> Money {
        Money::from_cents(self.0)
    }

    pub fn is_zero(self) -> bool {
        self.0 == 0
    }

    pub fn is_positive(self) -> bool {
        self.0 > 0
    }

    pub fn is_negative(self) -> bool {
        self.0 < 0
    }

    /// The amount itself when positive, otherwise zero. Used constantly:
    /// deduction floors, phaseout excesses and shortfalls are all "never
    /// below zero" quantities.
    pub fn clamp_low(self) -> Amount {
        Amount(self.0.max(0))
    }

    pub fn min(self, other: Amount) -> Amount {
        Amount(self.0.min(other.0))
    }

    pub fn max(self, other: Amount) -> Amount {
        Amount(self.0.max(other.0))
    }

    pub fn abs(self) -> Amount {
        Amount(self.0.abs())
    }

    /// Split into `n` equal parts: every part is a whole cent and they sum
    /// back to the original, with the remainder landing on the LAST part.
    /// The engine uses this to spread withholding evenly across the four
    /// § 6654 periods, so the sub-cent remainder is credited at the end of
    /// the year rather than the start — conservative for the taxpayer.
    pub fn split(self, n: usize) -> Vec<Amount> {
        if n == 0 {
            return Vec::new();
        }
        let base = self.0 / n as i64;
        let mut out = vec![Amount(base); n];
        out[n - 1] = Amount(self.0 - base * (n as i64 - 1));
        out
    }

    /// `self × part / whole`, rounded half away from zero to the cent — a
    /// day-count or share proration taken from the exact fraction rather
    /// than a [`Rate`] rounded to the millionth first. A zero `whole` is zero.
    ///
    /// Meant for a share (`|part| ≤ |whole|`), whose result never exceeds
    /// `self`. The product is exact in i128; a result past the i64 range
    /// (only `|part| > |whole|` on an amount near the limit can reach it)
    /// saturates rather than wrapping.
    pub fn scaled(self, part: i64, whole: i64) -> Amount {
        if whole == 0 {
            return Amount::ZERO;
        }
        let product = i128::from(self.0) * i128::from(part);
        let whole = i128::from(whole);
        let quotient = product / whole;
        let remainder = (product % whole).abs();
        let rounded = if remainder * 2 >= whole.abs() {
            quotient + if (product < 0) != (whole < 0) { -1 } else { 1 }
        } else {
            quotient
        };
        Amount(i64::try_from(rounded).unwrap_or(if rounded < 0 { i64::MIN } else { i64::MAX }))
    }

    /// Round up to a whole dollar. 1040-ES vouchers are written in whole
    /// dollars, and rounding *up* keeps a rounded schedule from landing a few
    /// cents under the safe-harbor target.
    pub fn round_up_dollar(self) -> Amount {
        let rem = self.0.rem_euclid(100);
        if rem == 0 {
            self
        } else {
            Amount(self.0 + (100 - rem))
        }
    }

    /// Convert a provider's bare JSON float of **dollars** into exact cents —
    /// the one sanctioned float→money crossing, for providers (AppFolio via
    /// `rpmfl`) that violate the family's string-decimal Money contract and
    /// publish `1234.5` instead of `"1234.50"`.
    ///
    /// The conversion is `round(value × 100)` to the nearest cent, which
    /// recovers the intended figure from binary-representation noise (the
    /// portal's `1234.56` arrives as `1234.5599999999999`). It stays **loud**
    /// on anything that isn't representation noise, mirroring
    /// [`Amount::parse`]'s stray-digit rule: a value more than a millionth of
    /// a cent away from a whole cent (a genuine third decimal, `12.345`) is an
    /// error, as is a non-finite or absurdly large value — a silent round here
    /// would launder a mis-parsed figure into a tax line.
    pub fn from_f64_dollars(value: f64) -> Result<Amount, String> {
        if !value.is_finite() {
            return Err(format!("`{value}` is not a finite amount"));
        }
        // Beyond ~$10^12 the ×100 product loses integer precision in f64 (and
        // no household figure lives there); refuse rather than round wrong.
        if value.abs() > 1e12 {
            return Err(format!("`{value}` is too large to represent"));
        }
        let cents = value * 100.0;
        let rounded = cents.round();
        // A two-decimal dollar figure lands within ~1e-9 of a whole cent; a
        // genuine sub-cent digit lands whole fractions away. The millionth-of-
        // a-cent tolerance separates the two decisively.
        if (cents - rounded).abs() > 1e-6 {
            return Err(format!(
                "`{value}` has more than two decimal places (amounts are dollars and cents)"
            ));
        }
        Ok(Amount(rounded as i64))
    }

    /// Parse a decimal string: `"1234"`, `"1234.56"`, `"-12.34"`, `"$1,234.56"`.
    /// Exact — the digits become cents by integer arithmetic, never through a
    /// float. More than two fraction digits is an error rather than a silent
    /// round, because a stray digit in a hand-maintained scenario file should
    /// be loud.
    pub fn parse(raw: &str) -> Result<Amount, String> {
        match parse_scaled(raw, 2, 100) {
            Ok(cents) => Ok(Amount(cents)),
            Err(ScaledErr::TooManyDigits) => Err(format!(
                "`{raw}` has more than two decimal places (amounts are dollars and cents)"
            )),
            Err(ScaledErr::TooLarge) => Err(format!("`{raw}` is too large to represent")),
            Err(ScaledErr::NotANumber) => Err(format!("`{raw}` is not a number")),
        }
    }

    /// Parse a provider's decimal string into [`MicroDollars`], exact for up
    /// to six fraction digits — the precision at which brokerages publish
    /// prices and valuations (`"123.4567"`, `"4321.1276"`). The engine's
    /// money is cents, so a figure at this precision must round ONCE, at the
    /// point it becomes money: [`Amount::from_micro_times_millionths`]
    /// (price × quantity) or [`Amount::parse_valuation`] (a value as
    /// published). More than six digits is an error — no provider publishes
    /// finer, so it is a stray digit, and this stays as loud as
    /// [`Amount::parse`] about it. Same money-string syntax as `parse`
    /// (one front end, two policies).
    pub fn parse_micro_dollars(raw: &str) -> Result<MicroDollars, String> {
        match parse_scaled(raw, 6, 1_000_000) {
            Ok(micro) => Ok(MicroDollars(micro)),
            Err(ScaledErr::TooManyDigits) => Err(format!(
                "`{raw}` has more than six decimal places (no provider publishes finer)"
            )),
            Err(ScaledErr::TooLarge) => Err(format!("`{raw}` is too large to represent")),
            Err(ScaledErr::NotANumber) => Err(format!("`{raw}` is not a number")),
        }
    }

    /// Micro-dollars × a millionths-scaled quantity → cents, rounded half
    /// away from zero exactly once on the full product (i128) — the SAME
    /// rounding [`Rate::apply`] performs (money rounding is one core-owned
    /// policy, never re-implemented in an adapter) — so a sub-cent price
    /// never rounds before it is multiplied. `None` on overflow: the inputs
    /// are untrusted provider magnitudes, and a product that cannot fit must
    /// degrade loudly (the caller counts the row), never wrap.
    pub fn from_micro_times_millionths(micro: MicroDollars, qty_millionths: i64) -> Option<Amount> {
        const SCALE: i128 = 10_000_000_000; // micro (1e6) × millionths (1e6) / cents (1e2)
        let product = (micro.0 as i128).checked_mul(qty_millionths as i128)?;
        let quotient = product / SCALE;
        let remainder = product % SCALE;
        let rounded = if remainder.abs() * 2 >= SCALE {
            quotient + product.signum()
        } else {
            quotient
        };
        i64::try_from(rounded).ok().map(Amount)
    }

    /// Parse a provider **valuation** — a market value or price the provider
    /// computed at sub-cent precision — into cents, rounding half away from
    /// zero once. This is deliberately NOT [`Amount::parse`]: that parser
    /// guards ledger and scenario figures, where a third decimal is a stray
    /// digit to refuse; here the extra digits are the provider's honest
    /// precision (quantity × price), and refusing them would drop a real
    /// holding's value on the floor.
    pub fn parse_valuation(raw: &str) -> Result<Amount, String> {
        let micro = Self::parse_micro_dollars(raw)?;
        Self::from_micro_times_millionths(micro, 1_000_000)
            .ok_or_else(|| format!("`{raw}` is too large to represent"))
    }
}

/// A provider figure at **micro-dollar** precision (millionths of a dollar):
/// a price or valuation as published, NOT yet money. The scale lives in the
/// type so a cents integer can never be handed to the precision seam by
/// mistake; it becomes an [`Amount`] only through
/// [`Amount::from_micro_times_millionths`] / [`Amount::parse_valuation`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MicroDollars(i64);

impl MicroDollars {
    pub fn is_negative(self) -> bool {
        self.0 < 0
    }
}

enum ScaledErr {
    NotANumber,
    TooManyDigits,
    TooLarge,
}

/// The one money-string front end (`"1234"`, `"1234.56"`, `"-12.34"`,
/// `"$1,234.56"`): sanitizes, signs, and scales the digits exactly by integer
/// arithmetic. `max_frac` and `scale` are the two callers' POLICIES (cents:
/// 2 / 100; micro-dollars: 6 / 1,000,000); the accepted syntax is shared so
/// it can never drift between ledger and provider figures.
fn parse_scaled(raw: &str, max_frac: usize, scale: i64) -> Result<i64, ScaledErr> {
    let s: String = raw
        .chars()
        .filter(|c| !c.is_whitespace() && *c != ',' && *c != '$')
        .collect();
    if s.is_empty() {
        return Err(ScaledErr::NotANumber);
    }
    let (negative, digits) = match s.strip_prefix('-') {
        Some(rest) => (true, rest),
        None => (false, s.strip_prefix('+').unwrap_or(&s)),
    };
    let (whole, frac) = match digits.split_once('.') {
        Some((w, f)) => (w, f),
        None => (digits, ""),
    };
    if (whole.is_empty() && frac.is_empty())
        || !whole.chars().all(|c| c.is_ascii_digit())
        || !frac.chars().all(|c| c.is_ascii_digit())
    {
        return Err(ScaledErr::NotANumber);
    }
    if frac.len() > max_frac {
        return Err(ScaledErr::TooManyDigits);
    }
    let whole: i64 = if whole.is_empty() {
        0
    } else {
        whole.parse().map_err(|_| ScaledErr::TooLarge)?
    };
    // Right-pad the fraction to the scale: "5" at cents is 50, at micro 500000.
    let frac_scaled: i64 = if frac.is_empty() {
        0
    } else {
        let pad = 10i64.pow((max_frac - frac.len()) as u32);
        frac.parse::<i64>().expect("ascii digits within the limit") * pad
    };
    let total = whole
        .checked_mul(scale)
        .and_then(|w| w.checked_add(frac_scaled))
        .ok_or(ScaledErr::TooLarge)?;
    Ok(if negative { -total } else { total })
}

impl Add for Amount {
    type Output = Amount;
    fn add(self, rhs: Amount) -> Amount {
        Amount(self.0 + rhs.0)
    }
}

impl AddAssign for Amount {
    fn add_assign(&mut self, rhs: Amount) {
        self.0 += rhs.0;
    }
}

impl Sub for Amount {
    type Output = Amount;
    fn sub(self, rhs: Amount) -> Amount {
        Amount(self.0 - rhs.0)
    }
}

impl Neg for Amount {
    type Output = Amount;
    fn neg(self) -> Amount {
        Amount(-self.0)
    }
}

impl Sum for Amount {
    fn sum<I: Iterator<Item = Amount>>(iter: I) -> Amount {
        iter.fold(Amount::ZERO, |a, b| a + b)
    }
}

impl fmt::Display for Amount {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}", self.money())
    }
}

/// A rate as an integer number of millionths: 0.9% is 9_000, 37% is 370_000.
/// Ordered by magnitude so rates can be ranked/compared (the optimizer sorts
/// after-tax debt rates and compares them to an investment return).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub struct Rate(i64);

const MILLION: i128 = 1_000_000;

impl Rate {
    pub const fn from_millionths(m: i64) -> Self {
        Rate(m)
    }

    /// The raw integer representation. Load-bearing beyond tests: the engine
    /// derives the machine-branchable safe-harbor `rule_id` from it (numeric,
    /// never through the human [`percent`] formatter, so a display change
    /// cannot rename a published contract).
    pub const fn millionths(self) -> i64 {
        self.0
    }

    /// Apply the rate, rounding half away from zero to the nearest cent.
    pub fn apply(self, amount: Amount) -> Amount {
        let product = amount.0 as i128 * self.0 as i128;
        let quotient = product / MILLION;
        let remainder = (product % MILLION).abs();
        let rounded = if remainder * 2 >= MILLION {
            quotient + if product.is_negative() { -1 } else { 1 }
        } else {
            quotient
        };
        Amount(rounded as i64)
    }

    /// The product of two rates read as fractions (`0.5 × 0.5 = 0.25`),
    /// rounded half away from zero to the millionth — the after-tax-yield
    /// arithmetic (a yield × a keep-rate). Lives HERE beside [`Rate::apply`]
    /// and [`Rate::ratio`] so rate rounding policy never forks.
    pub fn times(self, other: Rate) -> Rate {
        let product = self.0 as i128 * other.0 as i128;
        let quotient = product / MILLION;
        let remainder = (product % MILLION).abs();
        let rounded = if remainder * 2 >= MILLION {
            quotient + if product.is_negative() { -1 } else { 1 }
        } else {
            quotient
        };
        Rate(rounded as i64)
    }

    /// The share-weighted blend of rates: `Σ share × rate`, with `share` a
    /// fraction in millionths. The products are summed in ONE i128 and
    /// rounded half away from zero at the millionth once — calling
    /// [`Rate::times`] per term and adding would accumulate a rounding error
    /// per term. Lives here with `apply`/`ratio`/`times` so rate rounding
    /// policy never forks; callers own what the shares MEAN (the after-tax
    /// keep-rate hands over character shares and their marginal rates).
    pub fn weighted(terms: &[(i64, Rate)]) -> Rate {
        let sum: i128 = terms
            .iter()
            .map(|(share, rate)| *share as i128 * rate.0 as i128)
            .sum();
        let quotient = sum / MILLION;
        let remainder = (sum % MILLION).abs();
        let rounded = if remainder * 2 >= MILLION {
            quotient + sum.signum()
        } else {
            quotient
        };
        Rate(rounded as i64)
    }

    pub fn parse(raw: &str) -> Result<Rate, String> {
        let s = raw.trim();
        let (negative, rest) = match s.strip_prefix('-') {
            Some(r) => (true, r),
            None => (false, s),
        };
        let (whole, frac) = match rest.split_once('.') {
            Some((w, f)) => (w, f),
            None => (rest, ""),
        };
        if (whole.is_empty() && frac.is_empty())
            || !whole.chars().all(|c| c.is_ascii_digit())
            || !frac.chars().all(|c| c.is_ascii_digit())
        {
            return Err(format!("`{raw}` is not a rate"));
        }
        if frac.len() > 6 {
            return Err(format!("`{raw}` has more than six decimal places"));
        }
        let whole: i64 = if whole.is_empty() {
            0
        } else {
            whole
                .parse()
                .map_err(|_| format!("`{raw}` is not a rate"))?
        };
        // Checked: a rate is hand-entered text, and an oversized whole part
        // must be refused, not wrapped.
        let frac_part = if frac.is_empty() {
            0
        } else {
            frac.parse::<i64>().unwrap() * 10i64.pow(6 - frac.len() as u32)
        };
        let millionths = whole
            .checked_mul(1_000_000)
            .and_then(|w| w.checked_add(frac_part))
            .ok_or_else(|| format!("`{raw}` is not a rate"))?;
        Ok(Rate(if negative { -millionths } else { millionths }))
    }

    /// Parse a provider-formatted percent string like `"5.375%"` into a rate
    /// (`0.05375`): trim a trailing `%`, parse, and divide by 100. Provider debt
    /// payloads carry an APR as a display percent, not a decimal fraction. Inherits
    /// [`Rate::parse`]'s rejection of more than six decimal places, then rounds the
    /// two digits the ÷100 introduces half away from zero (as [`Rate::apply`]
    /// does), rather than truncating them.
    pub fn from_percent_str(raw: &str) -> Result<Rate, String> {
        let pct = Rate::parse(raw.trim().trim_end_matches('%').trim())?;
        let half = if pct.0 < 0 { -50 } else { 50 };
        Ok(Rate((pct.0 + half) / 100))
    }

    /// The after-tax cost of this rate (read as an APR) when a `deductible`
    /// fraction of the interest is deductible at the `marginal` tax rate:
    /// `apr × (1 − marginal × deductible)`. Both `marginal` and `deductible` are
    /// fractions in [0, 1] — at `deductible = 0` the APR is unchanged (non-
    /// deductible interest), at 1 it is the full `apr × (1 − marginal)`. Each is
    /// **clamped** to [0, 1] so a caller error can never produce a negative or
    /// inflated rate (and keeps the result in [0, apr], so the cast cannot
    /// overflow). This is the guaranteed after-tax return on paying the debt down,
    /// the figure the optimizer ranks against an investment return.
    pub fn after_deduction(self, marginal: Rate, deductible: Rate) -> Rate {
        let frac = |m: i64| m.clamp(0, 1_000_000) as i128;
        // reduction = apr × marginal × deductible, each a millionths fraction, so
        // divide by MILLION twice; i128 holds the triple product.
        let reduction =
            self.0 as i128 * frac(marginal.0) * frac(deductible.0) / (MILLION * MILLION);
        Rate((self.0 as i128 - reduction) as i64)
    }

    /// The ratio `numer ÷ denom` as a rate, rounded half away from zero to the
    /// nearest millionth — `None` when `denom` is not positive (a rate "of"
    /// zero or negative income has no meaning). This is the effective-rate
    /// arithmetic: liability over an income base.
    pub fn ratio(numer: Amount, denom: Amount) -> Option<Rate> {
        if denom.0 <= 0 {
            return None;
        }
        let product = numer.0 as i128 * MILLION;
        let quotient = product / denom.0 as i128;
        let remainder = (product % denom.0 as i128).abs();
        let rounded = if remainder * 2 >= denom.0 as i128 {
            quotient + if product.is_negative() { -1 } else { 1 }
        } else {
            quotient
        };
        Some(Rate(rounded as i64))
    }
}

impl fmt::Display for Rate {
    /// Renders back as the shortest exact decimal: `0.075`, `0.9`, `0.38`.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let sign = if self.0 < 0 { "-" } else { "" };
        let m = self.0.abs();
        let frac = format!("{:06}", m % 1_000_000);
        let frac = frac.trim_end_matches('0');
        if frac.is_empty() {
            write!(f, "{sign}{}", m / 1_000_000)
        } else {
            write!(f, "{sign}{}.{frac}", m / 1_000_000)
        }
    }
}

/// Percent form for human output: `0.075` → `7.5%`.
pub fn percent(rate: Rate) -> String {
    let scaled = Rate(rate.0 * 100);
    format!("{scaled}%")
}

/// Accepts a JSON string *or* a JSON number. Params and scenarios are
/// hand-maintained, and requiring quotes around every figure invites errors
/// that matter more than the style rule. A JSON number is read through its
/// literal text, so no float rounding sneaks in.
fn amount_from_value<'de, D: Deserializer<'de>>(de: D) -> Result<Amount, D::Error> {
    #[derive(Deserialize)]
    #[serde(untagged)]
    enum Raw {
        Str(String),
        Num(serde_json::Number),
    }
    let raw = Raw::deserialize(de)?;
    let text = match &raw {
        Raw::Str(s) => s.clone(),
        Raw::Num(n) => n.to_string(),
    };
    Amount::parse(&text).map_err(de::Error::custom)
}

impl<'de> Deserialize<'de> for Amount {
    fn deserialize<D: Deserializer<'de>>(de: D) -> Result<Self, D::Error> {
        amount_from_value(de)
    }
}

/// The wire form the deserializer reads back exactly: a string-decimal
/// (`"1234.50"`), never a float. A recorded estimate's inputs
/// (`estimate::changes`) serialize through it and replay from it.
impl Serialize for Amount {
    fn serialize<S: Serializer>(&self, ser: S) -> Result<S::Ok, S::Error> {
        ser.serialize_str(&self.money().amount)
    }
}

/// A rate as its decimal text (`"0.075"`), which [`Rate::parse`] reads back.
impl Serialize for Rate {
    fn serialize<S: Serializer>(&self, ser: S) -> Result<S::Ok, S::Error> {
        ser.serialize_str(&self.to_string())
    }
}

impl<'de> Deserialize<'de> for Rate {
    fn deserialize<D: Deserializer<'de>>(de: D) -> Result<Self, D::Error> {
        #[derive(Deserialize)]
        #[serde(untagged)]
        enum Raw {
            Str(String),
            Num(serde_json::Number),
        }
        let raw = Raw::deserialize(de)?;
        let text = match &raw {
            Raw::Str(s) => s.clone(),
            Raw::Num(n) => n.to_string(),
        };
        Rate::parse(&text).map_err(de::Error::custom)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scaled_rounds_the_exact_fraction_half_away_from_zero() {
        // 5,000.00 × 287 / 365 = 3,931.506… → 3,931.51.
        assert_eq!(
            Amount::from_dollars(5_000).scaled(287, 365).cents(),
            393_151
        );
        // Exactly half a cent rounds away from zero, either sign.
        assert_eq!(Amount::from_cents(1).scaled(1, 2).cents(), 1);
        assert_eq!(Amount::from_cents(-1).scaled(1, 2).cents(), -1);
        assert_eq!(Amount::from_cents(1).scaled(1, -2).cents(), -1);
        assert_eq!(Amount::from_cents(10).scaled(1, 3).cents(), 3);
        assert_eq!(Amount::from_dollars(7).scaled(0, 31), Amount::ZERO);
        assert_eq!(Amount::from_dollars(7).scaled(3, 0), Amount::ZERO);
    }

    #[test]
    fn scaled_is_exact_at_the_limits_and_saturates_past_them() {
        // The product is exact in i128: a share of the largest amount.
        let max = Amount::from_cents(i64::MAX);
        assert_eq!(max.scaled(365, 365), max);
        assert_eq!(max.scaled(1, 2).cents(), i64::MAX / 2 + 1);
        assert_eq!(Amount::from_cents(i64::MIN).scaled(1, 1).cents(), i64::MIN);
        // Past the i64 range a result saturates instead of wrapping.
        assert_eq!(max.scaled(3, 2).cents(), i64::MAX);
        assert_eq!(max.scaled(-3, 2).cents(), i64::MIN);
        assert_eq!(Amount::from_cents(i64::MIN).scaled(2, 1).cents(), i64::MIN);
    }

    #[test]
    fn provider_precision_rounds_once_at_the_money_boundary() {
        // Valuations: sub-cent digits are the provider's precision, not a
        // stray digit — rounded half away from zero, once.
        assert_eq!(
            Amount::parse_valuation("4321.1276").unwrap().cents(),
            432_113
        );
        assert_eq!(Amount::parse_valuation("123.4567").unwrap().cents(), 12_346);
        assert_eq!(Amount::parse_valuation("0.005").unwrap().cents(), 1);
        assert_eq!(Amount::parse_valuation("-0.005").unwrap().cents(), -1);
        assert_eq!(Amount::parse_valuation("0.004999").unwrap().cents(), 0);
        // Cent-precision input is exact — identical to `parse`.
        assert_eq!(
            Amount::parse_valuation("$1,234.56").unwrap(),
            Amount::parse("1234.56").unwrap()
        );
        // Beyond six digits nobody publishes: a stray digit stays loud.
        assert!(Amount::parse_valuation("1.2345678").is_err());
        assert!(Amount::parse_valuation("abc").is_err());

        // A price × quantity rounds on the FULL product, never per factor:
        // 3 × 10.2996 = 30.8988 → $30.90, not 3 × $10.30 = $30.90 by luck —
        // pick a case where per-factor rounding would differ.
        let price = Amount::parse_micro_dollars("10.2996").unwrap();
        assert_eq!(
            Amount::from_micro_times_millionths(price, 3_000_000)
                .unwrap()
                .cents(),
            3_090
        );
        // 7 × 1.0049 = 7.0343 → 703¢; rounding the price first (1.00) → 700¢.
        let price = Amount::parse_micro_dollars("1.0049").unwrap();
        assert_eq!(
            Amount::from_micro_times_millionths(price, 7_000_000)
                .unwrap()
                .cents(),
            703
        );
    }

    #[test]
    fn parses_decimal_strings_exactly() {
        assert_eq!(Amount::parse("1234").unwrap().cents(), 123_400);
        assert_eq!(Amount::parse("1234.56").unwrap().cents(), 123_456);
        assert_eq!(Amount::parse("-12.34").unwrap().cents(), -1_234);
        assert_eq!(Amount::parse("$1,234.50").unwrap().cents(), 123_450);
        assert_eq!(Amount::parse("0.5").unwrap().cents(), 50);
        assert_eq!(Amount::parse(".05").unwrap().cents(), 5);
        // A third decimal place is a mistake worth surfacing, not rounding.
        assert!(Amount::parse("1.234").is_err());
        assert!(Amount::parse("abc").is_err());
        assert!(Amount::parse("").is_err());
    }

    #[test]
    fn float_dollars_convert_to_exact_cents_and_stay_loud_on_real_thirds() {
        // The provider's 2-decimal figure survives binary representation noise:
        // 1234.56 is stored as 1234.5599999999999, and must land on 123456.
        assert_eq!(Amount::from_f64_dollars(1234.56).unwrap().cents(), 123_456);
        assert_eq!(
            Amount::from_f64_dollars(54321.0).unwrap().cents(),
            5_432_100
        );
        assert_eq!(Amount::from_f64_dollars(-765.43).unwrap().cents(), -76_543);
        assert_eq!(Amount::from_f64_dollars(0.1 + 0.2).unwrap().cents(), 30);
        assert_eq!(Amount::from_f64_dollars(-0.0).unwrap(), Amount::ZERO);
        // A genuine third decimal is a mis-parse, not noise — loud, like parse().
        assert!(Amount::from_f64_dollars(12.345).is_err());
        // Non-finite and precision-losing magnitudes refuse rather than round.
        assert!(Amount::from_f64_dollars(f64::NAN).is_err());
        assert!(Amount::from_f64_dollars(f64::INFINITY).is_err());
        assert!(Amount::from_f64_dollars(1e13).is_err());
    }

    #[test]
    fn rates_are_exact_and_round_half_away_from_zero() {
        assert_eq!(Rate::parse("0.075").unwrap().millionths(), 75_000);
        assert_eq!(Rate::parse("0.009").unwrap().millionths(), 9_000);
        assert_eq!(Rate::parse("1.10").unwrap().millionths(), 1_100_000);
        // 7.5% of $1,000.07 = $75.00525 → 75.01 (half away from zero).
        assert_eq!(
            Rate::parse("0.075")
                .unwrap()
                .apply(Amount::parse("1000.07").unwrap()),
            Amount::parse("75.01").unwrap()
        );
        // Exactly-half rounds up in magnitude, symmetrically for negatives.
        assert_eq!(
            Rate::parse("0.5").unwrap().apply(Amount::from_cents(-3)),
            Amount::from_cents(-2)
        );
        assert_eq!(
            Rate::parse("0.5").unwrap().apply(Amount::from_cents(3)),
            Amount::from_cents(2)
        );
    }

    #[test]
    fn rate_renders_shortest_exact_decimal() {
        assert_eq!(Rate::parse("0.075").unwrap().to_string(), "0.075");
        assert_eq!(Rate::parse("0.20").unwrap().to_string(), "0.2");
        assert_eq!(Rate::parse("1.10").unwrap().to_string(), "1.1");
        assert_eq!(percent(Rate::parse("0.075").unwrap()), "7.5%");
        assert_eq!(percent(Rate::parse("0.038").unwrap()), "3.8%");
    }

    #[test]
    fn rate_times_multiplies_fractions_with_half_away_rounding() {
        let half = Rate::parse("0.5").unwrap();
        assert_eq!(half.times(half), Rate::parse("0.25").unwrap());
        // A 4.2% yield kept at 64.2% → 2.69640% exactly (in millionths: 26_964).
        let y = Rate::parse("0.042").unwrap();
        let keep = Rate::parse("0.642").unwrap();
        assert_eq!(y.times(keep), Rate::from_millionths(26_964));
        // Half-millionth products round away from zero, symmetrically.
        assert_eq!(
            Rate::from_millionths(3).times(half),
            Rate::from_millionths(2)
        );
        assert_eq!(
            Rate::from_millionths(-3).times(half),
            Rate::from_millionths(-2)
        );
        // One is the identity; zero annihilates.
        assert_eq!(y.times(Rate::parse("1").unwrap()), y);
        assert_eq!(y.times(Rate::from_millionths(0)), Rate::from_millionths(0));
    }

    #[test]
    fn rate_weighted_blends_in_one_sum_without_per_term_rounding() {
        let pct = |s: &str| Rate::parse(s).unwrap();
        // 25% of a 30% rate + 50% of a 15% rate = 7.5% + 7.5% = 15% exactly.
        assert_eq!(
            Rate::weighted(&[(250_000, pct("0.30")), (500_000, pct("0.15"))]),
            pct("0.15")
        );
        // One sum, one rounding: three thirds of 0.000001 each contribute
        // 1/3 millionth — per-term `times` would round each to 0, the single
        // sum rounds the true 1.0 millionth product correctly.
        let tiny = Rate::from_millionths(1);
        let third = 333_334; // just over a third, ×3 ≥ 1_000_000
        assert_eq!(
            Rate::weighted(&[(third, tiny), (third, tiny), (third, tiny)]),
            Rate::from_millionths(1)
        );
        assert_eq!(
            tiny.times(Rate::from_millionths(third)),
            Rate::from_millionths(0),
            "per-term rounding loses the sub-millionth thirds"
        );
        // Half-away symmetry on a negative blend (an exotic negative
        // marginal rate stays honest).
        assert_eq!(
            Rate::weighted(&[(500_000, Rate::from_millionths(-3))]),
            Rate::from_millionths(-2)
        );
        // Empty and zero-share terms contribute nothing.
        assert_eq!(Rate::weighted(&[]), Rate::from_millionths(0));
        assert_eq!(
            Rate::weighted(&[(0, pct("0.37"))]),
            Rate::from_millionths(0)
        );
    }

    #[test]
    fn from_percent_str_reads_a_provider_apr() {
        assert_eq!(
            Rate::from_percent_str("5.375%").unwrap().to_string(),
            "0.05375"
        );
        assert_eq!(
            Rate::from_percent_str("6.125%").unwrap().to_string(),
            "0.06125"
        );
        assert_eq!(
            Rate::from_percent_str(" 5.99% ").unwrap().to_string(),
            "0.0599"
        );
        // Bare number (no %) still parses as a percent.
        assert_eq!(Rate::from_percent_str("7").unwrap().to_string(), "0.07");
        assert!(Rate::from_percent_str("prime+1%").is_err());
    }

    #[test]
    fn after_deduction_is_the_apr_net_of_the_marginal_deduction() {
        let apr = Rate::from_percent_str("5.375%").unwrap();
        let marginal = Rate::parse("0.37").unwrap();
        // Fully deductible: 5.375% × (1 − 0.37) = 3.38625% (≈ 0.033863 by cents).
        let full = apr.after_deduction(marginal, Rate::parse("1").unwrap());
        assert_eq!(percent(full), "3.3863%");
        // Non-deductible interest is unchanged — the full APR is the paydown return.
        let none = apr.after_deduction(marginal, Rate::parse("0").unwrap());
        assert_eq!(none, apr);
        // A partially-deductible (phased-out) fraction sits between.
        let half = apr.after_deduction(marginal, Rate::parse("0.5").unwrap());
        assert!(none.millionths() > half.millionths() && half.millionths() > full.millionths());
    }

    #[test]
    fn split_preserves_the_total_and_loads_the_remainder_last() {
        let parts = Amount::from_cents(1_000).split(3);
        assert_eq!(parts.len(), 3);
        assert_eq!(parts.iter().copied().sum::<Amount>().cents(), 1_000);
        assert_eq!(parts[0].cents(), 333);
        assert_eq!(parts[2].cents(), 334);
        assert!(Amount::from_cents(10).split(0).is_empty());
    }

    #[test]
    fn micro_product_rounds_like_rate_apply_and_overflows_to_none() {
        let price = Amount::parse_micro_dollars("123.45").unwrap();
        // 0.5 × 123.45 = 61.725 → 61.73 (half away from zero).
        assert_eq!(
            Amount::from_micro_times_millionths(price, 500_000),
            Some(Amount::parse("61.73").unwrap())
        );
        // Whole quantities are exact.
        assert_eq!(
            Amount::from_micro_times_millionths(
                Amount::parse_micro_dollars("100.00").unwrap(),
                10_000_000
            ),
            Some(Amount::parse("1000.00").unwrap())
        );
        // Negative amounts keep half-away symmetry.
        assert_eq!(
            Amount::from_micro_times_millionths(
                Amount::parse_micro_dollars("-123.45").unwrap(),
                500_000
            ),
            Some(Amount::parse("-61.73").unwrap())
        );
        // The SAME rounding as Rate::apply, on a cent-precision figure.
        for (raw, qty) in [
            ("123.45", 500_000i64),
            ("0.05", 333_333),
            ("-7.77", 1_500_000),
        ] {
            let micro = Amount::parse_micro_dollars(raw).unwrap();
            let amount = Amount::parse(raw).unwrap();
            assert_eq!(
                Amount::from_micro_times_millionths(micro, qty),
                Some(Rate::from_millionths(qty).apply(amount)),
                "{raw} × {qty}"
            );
        }
        // Overflow degrades to None, never wraps.
        assert!(Amount::from_micro_times_millionths(MicroDollars(i64::MAX), i64::MAX).is_none());
    }

    #[test]
    fn rate_ratio_is_the_rounded_millionths_quotient_or_none() {
        // 25 ÷ 100 = 0.25 exactly.
        assert_eq!(
            Rate::ratio(Amount::from_dollars(25), Amount::from_dollars(100)),
            Some(Rate::from_millionths(250_000))
        );
        // Rounds half away from zero at the millionth: 1/3 down, 2/3 up.
        assert_eq!(
            Rate::ratio(Amount::from_dollars(1), Amount::from_dollars(3)),
            Some(Rate::from_millionths(333_333))
        );
        assert_eq!(
            Rate::ratio(Amount::from_dollars(2), Amount::from_dollars(3)),
            Some(Rate::from_millionths(666_667))
        );
        // A rate "of" a non-positive base has no meaning.
        assert!(Rate::ratio(Amount::from_dollars(1), Amount::ZERO).is_none());
        assert!(Rate::ratio(Amount::from_dollars(1), Amount::from_dollars(-5)).is_none());
        // A negative numerator keeps its sign (a refund-side ratio).
        assert_eq!(
            Rate::ratio(Amount::from_dollars(-1), Amount::from_dollars(4)),
            Some(Rate::from_millionths(-250_000))
        );
    }

    #[test]
    fn round_up_dollar_never_lands_under() {
        assert_eq!(
            Amount::parse("100.01").unwrap().round_up_dollar().cents(),
            10_100
        );
        assert_eq!(
            Amount::parse("100.00").unwrap().round_up_dollar().cents(),
            10_000
        );
        assert_eq!(
            Amount::parse("0.01").unwrap().round_up_dollar().cents(),
            100
        );
    }

    #[test]
    fn an_oversized_rate_is_refused_not_wrapped() {
        assert!(Rate::parse("99999999999999").is_err());
        assert!(Rate::parse("9223372036854.775808").is_err());
        assert_eq!(
            Rate::parse("9223372036853").unwrap().0,
            9_223_372_036_853_000_000
        );
    }
}
