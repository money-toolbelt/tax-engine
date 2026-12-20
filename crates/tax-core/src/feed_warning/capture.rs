//! The warnings a stored capture carries, by the feed each came on.

use super::*;

/// The feed a schema names, in words.
pub fn feed_name(schema: &str) -> &str {
    match schema {
        crate::brokerage::POSITIONS_SCHEMA => "positions",
        crate::brokerage::ACCOUNTS_SCHEMA => "accounts",
        crate::brokerage::TRANSACTIONS_SCHEMA => "transactions",
        other => other,
    }
}

/// Every warned feed in a stored capture (`sources.<schema>`), in schema
/// order: one entry per source DTO that carries a warning.
pub fn of_capture(snap: &Value) -> Vec<Warned> {
    let provider = snap.get("provider").and_then(Value::as_str).unwrap_or("?");
    snap.get("sources")
        .and_then(Value::as_object)
        .into_iter()
        .flatten()
        .filter_map(|(schema, dto)| {
            let warnings = of(dto);
            (!warnings.is_empty()).then(|| Warned {
                provider: provider.to_string(),
                feed: feed_name(schema).to_string(),
                warnings,
            })
        })
        .collect()
}

/// The clause a capture's pull note carries when a feed it stored warned:
/// `; the CLI warned the feed may be incomplete (transactions: short-read:
/// …)`. Empty with nothing warned. The collector's write side; kept for its
/// tests until the collector owns it.
#[cfg(test)]
pub(super) fn capture_clause<'a>(dtos: impl IntoIterator<Item = (&'a str, &'a Value)>) -> String {
    let said: Vec<String> = dtos
        .into_iter()
        .flat_map(|(schema, dto)| {
            of(dto)
                .into_iter()
                .map(move |w| format!("{}: {w}", feed_name(schema)))
        })
        .collect();
    if said.is_empty() {
        String::new()
    } else {
        format!(
            "; the CLI warned the feed may be incomplete ({})",
            said.join("; ")
        )
    }
}

#[cfg(test)]
mod tests;
