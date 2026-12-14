//! The two DTO readers the predecessor took from its family's output
//! module: a JSON scalar as bare text, and an array field as rows. Nothing
//! here prints.

use serde_json::Value;

use crate::money::Money;

/// An array field of `payload` as rows; empty for a missing or wrongly-typed
/// field.
pub fn rows_of(payload: &Value, key: &str) -> Vec<Value> {
    payload
        .get(key)
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default()
}

/// A JSON scalar without quotes; null is empty. A `Money` object
/// (`{"amount", "currency"}`) reads as `$12.34` / `12.34 EUR`.
pub fn scalar(v: &Value) -> String {
    if let Some(money) = as_money(v) {
        return money;
    }
    match v {
        Value::String(s) => s.clone(),
        Value::Null => String::new(),
        other => other.to_string(),
    }
}

fn as_money(v: &Value) -> Option<String> {
    let map = v.as_object()?;
    if map.len() != 2 {
        return None;
    }
    let money = Money {
        amount: map.get("amount")?.as_str()?.to_string(),
        currency: map.get("currency")?.as_str()?.to_string(),
    };
    Some(money.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn scalars_read_bare() {
        assert_eq!(scalar(&json!("a")), "a");
        assert_eq!(scalar(&json!(null)), "");
        assert_eq!(scalar(&json!(3)), "3");
        assert_eq!(
            scalar(&json!({"amount": "1.50", "currency": "USD"})),
            "$1.50"
        );
        assert_eq!(rows_of(&json!({"r": [1, 2]}), "r").len(), 2);
        assert!(rows_of(&json!({"r": 1}), "r").is_empty());
    }
}
