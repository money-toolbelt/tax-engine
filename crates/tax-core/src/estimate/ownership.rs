//! A `filing_split`'s two spouse blocks, and the taxpayer-share arithmetic
//! that divides a jointly held figure between them. The pull's routing
//! (`commands::split_fill`, `commands::schedule_e_fill`) writes the parts;
//! the rental projection (`estimate::rental_projection`) divides its
//! additions the same way, so the two never round apart.

use super::amount::{Amount, Rate};

/// One spouse block of the scenario's `filing_split`. The taxpayer is
/// `spouse_a`, the spouse is `spouse_b`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Side {
    A,
    B,
}

impl Side {
    pub const BOTH: [Side; 2] = [Side::A, Side::B];

    pub fn key(self) -> &'static str {
        match self {
            Side::A => "spouse_a",
            Side::B => "spouse_b",
        }
    }

    /// The figure path of `field` in this block.
    pub fn path(self, field: &str) -> String {
        format!("filing_split.{}.{field}", self.key())
    }
}

const WHOLE: i64 = 1_000_000;

/// `side`'s part of `total` when the taxpayer holds `fraction`: the
/// taxpayer's part rounded half away from zero to the cent, the spouse's
/// the remainder, so the parts always sum to `total`.
pub fn part(total: Amount, fraction: Rate, side: Side) -> Amount {
    let taxpayer = fraction.apply(total);
    match side {
        Side::A => taxpayer,
        Side::B => total - taxpayer,
    }
}

/// Does `side` hold any of an entity the taxpayer holds `fraction` of?
pub fn holds(fraction: Rate, side: Side) -> bool {
    match side {
        Side::A => fraction.millionths() > 0,
        Side::B => fraction.millionths() < WHOLE,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rate(m: i64) -> Rate {
        Rate::from_millionths(m)
    }

    /// The taxpayer's part rounds to the cent and the spouse takes the
    /// rest, so the parts always sum to the whole — negatives included.
    #[test]
    fn the_parts_sum_to_the_whole() {
        for cents in [0, 1, 99, 100_001, -333] {
            let total = Amount::from_cents(cents);
            for m in [0, 333_333, 500_000, 600_000, 1_000_000] {
                let (a, b) = (part(total, rate(m), Side::A), part(total, rate(m), Side::B));
                assert_eq!(a + b, total, "{cents} at {m}");
            }
        }
        assert_eq!(
            part(Amount::from_cents(101), rate(500_000), Side::A),
            Amount::from_cents(51)
        );
        assert!(holds(rate(1_000_000), Side::A) && !holds(rate(1_000_000), Side::B));
        assert!(!holds(rate(0), Side::A) && holds(rate(0), Side::B));
        assert!(holds(rate(500_000), Side::A) && holds(rate(500_000), Side::B));
    }
}
