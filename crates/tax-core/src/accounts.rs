//! Broker accounts as the captures name them: what is known of each
//! (`AccountFacts`), the realized engine's book ids (`<provider>` for the
//! login's default account, `<provider>:<account>` for another), and the
//! most of an account number any label shows (`last_four`). Neutral ground:
//! the engine, the capture readers and the label rules (`crate::books`) all
//! import it, and it imports none of them.

use std::collections::BTreeMap;

use serde_json::Value;

/// The schema of a provider's account list (`rhd accounts list --json`).
pub const ACCOUNT_LIST_SCHEMA: &str = "account-list/v1";

/// What the captures say of one account.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct AccountFacts {
    /// The provider's designation (`individual`, `ira_roth`, …).
    pub kind: Option<String>,
    /// The name the owner gave the account in the provider's app.
    pub nickname: Option<String>,
    /// The login's default account.
    pub default: bool,
    /// The day the account opened (ISO date).
    pub opened: Option<String>,
}

impl AccountFacts {
    /// Fill what `self` lacks from `other`; a default mark from either holds.
    pub fn merge(&mut self, other: &AccountFacts) {
        if self.kind.is_none() {
            self.kind.clone_from(&other.kind);
        }
        if self.nickname.is_none() {
            self.nickname.clone_from(&other.nickname);
        }
        if self.opened.is_none() {
            self.opened.clone_from(&other.opened);
        }
        self.default |= other.default;
    }
}

/// A book id's provider and, for a non-default account's book, its account.
pub fn split(book: &str) -> (&str, Option<&str>) {
    match book.split_once(':') {
        Some((provider, account)) => (provider, Some(account)),
        None => (book, None),
    }
}

/// The book id of a non-default account of `provider`.
pub fn book_id(provider: &str, account: &str) -> String {
    format!("{provider}:{account}")
}

/// An account number's last four characters, after an ellipsis: the most a
/// label shows of it. A number of eight characters or fewer shows only its
/// last half, so no label ever spells a whole (or most of a) number.
pub fn last_four(number: &str) -> String {
    let chars: Vec<char> = number.chars().collect();
    let shown = 4.min(chars.len() / 2);
    let tail: String = chars[chars.len() - shown..].iter().collect();
    format!("…{tail}")
}

/// The label of an account whose book has no known facts at all: the
/// provider's name and the account's last four digits.
pub fn bare_label(name: &str, number: &str) -> String {
    format!("{name} · account {}", last_four(number))
}

/// The label of a book no reader labelled: the provider id, and for an
/// account's book, its last four digits.
pub fn fallback_label(book: &str) -> String {
    match split(book) {
        (provider, Some(account)) => bare_label(provider, account),
        (provider, None) => provider.to_string(),
    }
}

/// What a provider's account list (`account-list/v1`) says of each account.
pub fn account_list_facts(dto: &Value) -> BTreeMap<String, AccountFacts> {
    let str_at = |row: &Value, key: &str| {
        row.get(key)
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string)
    };
    dto.get("items")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(|row| {
            let number = str_at(row, "account_number")?;
            Some((
                number,
                AccountFacts {
                    kind: str_at(row, "kind"),
                    nickname: str_at(row, "nickname"),
                    default: row.get("default").and_then(Value::as_bool) == Some(true),
                    // Only an ISO day orders the accounts; anything else is
                    // no date, and the account falls back to its last four.
                    opened: str_at(row, "created")
                        .map(|d| d.chars().take(10).collect::<String>())
                        .filter(|d| crate::core::time::iso_days(d).is_some()),
                },
            ))
        })
        .collect()
}

/// How one captured account answers to an owner's designation: its number
/// (m1f: its account id), its name in its feed, and its type.
#[derive(Debug, Clone, Copy, Default)]
pub struct DesignationKeys<'a> {
    pub number: Option<&'a str>,
    pub name: Option<&'a str>,
    pub kind: Option<&'a str>,
}

/// The rows an owner's designation (`ira.accounts`, `savings.accounts`)
/// names by its `account` — the one rule both resolve by. The text is
/// trimmed, then matched against each row's number; failing that its name,
/// exactly and then ignoring case (so `Foo` and `foo` are two accounts
/// unless only the case differs from what was typed); failing that its
/// type. The first tier with a hit answers; more than one hit there is for
/// the caller to refuse as ambiguous.
pub fn designated<R>(
    rows: &[R],
    account: &str,
    keys: impl Fn(&R) -> DesignationKeys<'_>,
) -> Vec<usize> {
    let wanted = account.trim();
    if wanted.is_empty() {
        return Vec::new();
    }
    let tiers: [&dyn Fn(DesignationKeys) -> bool; 4] = [
        &|k| k.number == Some(wanted),
        &|k| k.name == Some(wanted),
        &|k| k.name.is_some_and(|n| n.eq_ignore_ascii_case(wanted)),
        &|k| k.kind == Some(wanted),
    ];
    for tier in tiers {
        let hits: Vec<usize> = (0..rows.len()).filter(|&i| tier(keys(&rows[i]))).collect();
        if !hits.is_empty() {
            return hits;
        }
    }
    Vec::new()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn keyed<'a>(number: &'a str, name: &'a str, kind: &'a str) -> DesignationKeys<'a> {
        DesignationKeys {
            number: Some(number),
            name: Some(name),
            kind: Some(kind),
        }
    }

    #[test]
    fn a_designation_matches_number_then_name_then_type() {
        let rows = [
            keyed("acct-1111", "Sample Rollover", "ira_traditional"),
            keyed("acct-2222", "sample rollover", "ira_roth"),
            keyed("acct-3333", "Sample Taxable", "individual"),
        ];
        let find = |account: &str| designated(&rows, account, |r| *r);
        assert_eq!(find("acct-2222"), [1]);
        // An exact name wins over one that differs only in case.
        assert_eq!(find("Sample Rollover"), [0]);
        assert_eq!(find("  sample rollover "), [1], "trimmed");
        // Only case-insensitive hits: every one of them, for the caller to
        // refuse as ambiguous.
        assert_eq!(find("SAMPLE ROLLOVER"), [0, 1]);
        assert_eq!(find("SAMPLE TAXABLE"), [2]);
        assert_eq!(find("individual"), [2]);
        assert!(find("nothing").is_empty());
        assert!(find("   ").is_empty());
    }

    #[test]
    fn the_account_list_is_read() {
        let dto = serde_json::json!({
            "schema": "account-list/v1",
            "items": [
                { "account_number": "SAMPLE01", "kind": "individual", "default": true },
                { "account_number": "SAMPLE02", "kind": "individual",
                  "nickname": "Sample Nickname", "created": "2024-06-01" },
                { "kind": "individual" }
            ]
        });
        let f = account_list_facts(&dto);
        assert_eq!(f.len(), 2);
        assert!(f["SAMPLE01"].default);
        assert_eq!(f["SAMPLE02"].nickname.as_deref(), Some("Sample Nickname"));
        assert_eq!(f["SAMPLE02"].opened.as_deref(), Some("2024-06-01"));
    }

    #[test]
    fn a_book_id_splits_into_provider_and_account() {
        assert_eq!(split("rhd"), ("rhd", None));
        assert_eq!(split("rhd:SAMPLE02"), ("rhd", Some("SAMPLE02")));
        assert_eq!(book_id("rhd", "SAMPLE02"), "rhd:SAMPLE02");
    }
    #[test]
    fn a_short_number_shows_at_most_half_of_itself() {
        assert_eq!(last_four("SAMPLE0002"), "…0002");
        assert_eq!(last_four("12345678"), "…5678");
        assert_eq!(last_four("123456"), "…456");
        assert_eq!(last_four("1234"), "…34");
        assert_eq!(last_four("7"), "…");
    }

    #[test]
    fn a_created_value_that_is_no_iso_day_dates_nothing() {
        let dto = serde_json::json!({ "items": [
            { "account_number": "SAMPLE02", "kind": "individual", "created": "06/01/2024" },
            { "account_number": "SAMPLE03", "kind": "individual", "created": "2024-06-01T00:00:00Z" }
        ]});
        let f = account_list_facts(&dto);
        assert_eq!(f["SAMPLE02"].opened, None);
        assert_eq!(f["SAMPLE03"].opened.as_deref(), Some("2024-06-01"));
    }
}
