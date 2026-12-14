//! Money on the wire: a string-decimal amount and its currency, never a
//! float (`{"amount": "123.45", "currency": "USD"}`). Arithmetic happens on
//! [`crate::estimate::amount::Amount`]; this type is only how a figure is
//! printed in a DTO.

use std::fmt;

use serde::{Deserialize, Serialize};

/// `{"amount": "123.45", "currency": "USD"}`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Money {
    pub amount: String,
    pub currency: String,
}

impl Money {
    pub fn usd(amount: impl Into<String>) -> Self {
        Money {
            amount: amount.into(),
            currency: "USD".into(),
        }
    }

    /// Build from cents. Integer arithmetic throughout.
    pub fn from_cents(cents: i64) -> Self {
        Money::usd(format!(
            "{}{}.{:02}",
            if cents < 0 { "-" } else { "" },
            (cents / 100).abs(),
            (cents % 100).abs()
        ))
    }
}

impl fmt::Display for Money {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if self.currency == "USD" {
            write!(f, "${}", self.amount)
        } else {
            write!(f, "{} {}", self.amount, self.currency)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn serializes_as_string_decimal() {
        let m = Money::usd("1234.50");
        assert_eq!(
            serde_json::to_string(&m).unwrap(),
            r#"{"amount":"1234.50","currency":"USD"}"#
        );
        assert_eq!(m.to_string(), "$1234.50");
    }

    #[test]
    fn cents_print_with_their_sign_whatever_the_dollar_part() {
        for (cents, amount) in [
            (0, "0.00"),
            (5, "0.05"),
            (-5, "-0.05"),
            (100, "1.00"),
            (-12_345, "-123.45"),
            (i64::MAX, "92233720368547758.07"),
            (i64::MIN, "-92233720368547758.08"),
        ] {
            assert_eq!(Money::from_cents(cents).amount, amount, "{cents}");
        }
    }
}
