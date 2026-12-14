//! How a realized-gains **book** is shown.
//!
//! The realized engine keeps one FIFO book per broker account
//! (`estimate::realized::transfer`): the login's default account is the
//! provider's own book (`rhd`), every other account is `<provider>:<account
//! number>`. The id is the engine's key and stays in JSON (`book`); a person
//! reads the book by its **label**:
//!
//! - the default account: the provider's display name, the registry entity
//!   whose `source_cli` the provider is (`Robinhood`), else the provider id;
//! - another account: that name, ` · `, then the account's nickname
//!   (`Robinhood · SPY`), else its kind (`Robinhood · individual`). Accounts
//!   of one kind are told apart by an ordinal when the account list dates
//!   every one of them (`individual (2)`: the default first, then by the day
//!   each opened), else by the last four digits (`individual …0002`). A
//!   label never shows the full account number.
//!
//! What is known of an account comes from the captures: each trades and
//! positions row's account tag (number, kind, default) and the provider's
//! account list (`account-list/v1`, captured beside its positions), which
//! alone carries the nickname and the opening date.

use std::collections::BTreeMap;

use crate::error::CliError;

use crate::accounts::{bare_label, last_four, AccountFacts};
use crate::estimate::realized::ProviderTrades;
use crate::store::{Entity, Store};

/// An account kind as a label reads it.
fn kind_label(kind: &str) -> String {
    match kind {
        "ira_roth" => "Roth IRA".into(),
        "ira_traditional" => "traditional IRA".into(),
        k if k.starts_with("joint") => "joint".into(),
        k => k.replace('_', " "),
    }
}

/// The labels of `provider`'s non-default accounts, by number. `name` is
/// the provider's display name; `accounts` everything the captures say of
/// its accounts (the default one included, so a kind it shares counts).
pub fn account_labels(
    name: &str,
    accounts: &BTreeMap<String, AccountFacts>,
) -> BTreeMap<String, String> {
    fn nickname(f: &AccountFacts) -> Option<&str> {
        f.nickname.as_deref().filter(|n| !n.trim().is_empty())
    }
    let mut out: BTreeMap<String, String> = BTreeMap::new();
    for (number, facts) in accounts.iter().filter(|(_, f)| !f.default) {
        let label = if let Some(nick) = nickname(facts) {
            format!("{name} · {}", nick.trim())
        } else if let Some(kind) = &facts.kind {
            // Every account of the kind, the default one first, then by the
            // day each opened: the ordinal is stable only when every one of
            // them is dated.
            let mut same: Vec<(&String, &AccountFacts)> = accounts
                .iter()
                .filter(|(_, f)| f.kind.as_deref() == Some(kind.as_str()))
                .collect();
            let base = format!("{name} · {}", kind_label(kind));
            if same.len() == 1 {
                base
            } else if same.iter().all(|(_, f)| f.opened.is_some() || f.default) {
                same.sort_by(|a, b| {
                    b.1.default
                        .cmp(&a.1.default)
                        .then(a.1.opened.cmp(&b.1.opened))
                        .then(a.0.cmp(b.0))
                });
                let at = same.iter().position(|(n, _)| *n == number).unwrap_or(0);
                format!("{base} ({})", at + 1)
            } else {
                format!("{base} {}", last_four(number))
            }
        } else {
            bare_label(name, number)
        };
        out.insert(number.clone(), label);
    }
    // Two accounts with one label (a shared nickname) would read as one
    // book: each adds its last four characters, and accounts that share
    // those too are then numbered in account-number order.
    for round in 0..2 {
        let mut seen: BTreeMap<String, usize> = BTreeMap::new();
        for label in out.values() {
            *seen.entry(label.clone()).or_default() += 1;
        }
        let mut nth: BTreeMap<String, usize> = BTreeMap::new();
        for (number, label) in &mut out {
            if seen.get(label.as_str()).is_none_or(|&n| n < 2) {
                continue;
            }
            let suffix = if round == 0 {
                let tail = last_four(number);
                if label.ends_with(&tail) {
                    continue;
                }
                tail
            } else {
                let n = nth.entry(label.clone()).or_default();
                *n += 1;
                format!("#{n}")
            };
            label.push_str(&format!(" {suffix}"));
        }
    }
    out
}

/// A provider's display name: the registry entity whose `source_cli` it is.
pub fn display_name(entities: &[Entity], provider: &str) -> Option<String> {
    entities
        .iter()
        .find(|e| e.source_cli.as_deref() == Some(provider))
        .map(|e| e.name.trim().to_string())
        .filter(|n| !n.is_empty())
}

/// Label each provider's books: its display name from the registry, and
/// its accounts' labels from what its trades rows and its latest positions
/// capture say of them. A registry that cannot be read leaves the provider
/// ids; a positions capture that cannot be read leaves the trades rows'
/// facts. Labels are display only, so neither failure fails the read. The
/// latest capture comes from `ahead` when the caller read it there.
pub fn attach(
    store: &Store,
    positions: &crate::positions::Dated,
    sources: &mut [ProviderTrades],
    ahead: &crate::positions::ReadAhead,
) -> Result<(), CliError> {
    if sources.is_empty() {
        return Ok(());
    }
    let entities = store.load_entities().unwrap_or_default();
    for pt in sources.iter_mut() {
        let mut accounts = pt.account_facts.clone();
        for number in &pt.default_accounts {
            accounts.entry(number.clone()).or_default().default = true;
        }
        if let Some(date) = positions.dates(&pt.provider).first() {
            if let Ok(Some(snap)) = ahead.snapshot(store, date, &pt.provider) {
                for (number, facts) in crate::positions::account_facts(&snap) {
                    accounts.entry(number).or_default().merge(&facts);
                }
            }
        }
        let name = display_name(&entities, &pt.provider);
        pt.account_labels = account_labels(name.as_deref().unwrap_or(&pt.provider), &accounts);
        pt.label = name;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn facts(
        kind: Option<&str>,
        nickname: Option<&str>,
        default: bool,
        opened: Option<&str>,
    ) -> AccountFacts {
        AccountFacts {
            kind: kind.map(str::to_string),
            nickname: nickname.map(str::to_string),
            default,
            opened: opened.map(str::to_string),
        }
    }

    fn labels(accounts: &[(&str, AccountFacts)]) -> BTreeMap<String, String> {
        let map = accounts
            .iter()
            .map(|(n, f)| (n.to_string(), f.clone()))
            .collect();
        account_labels("Robinhood", &map)
    }

    #[test]
    fn a_nickname_names_the_account() {
        let l = labels(&[
            ("SAMPLE01", facts(Some("individual"), None, true, None)),
            (
                "SAMPLE02",
                facts(Some("individual"), Some("Sample Nickname"), false, None),
            ),
        ]);
        assert_eq!(l["SAMPLE02"], "Robinhood · Sample Nickname");
        // The default account is the provider's own book: no label here.
        assert!(!l.contains_key("SAMPLE01"));
    }

    #[test]
    fn a_unique_kind_names_the_account() {
        let l = labels(&[
            ("SAMPLE01", facts(Some("individual"), None, true, None)),
            (
                "SAMPLE04",
                facts(Some("joint_tenancy_with_ros"), None, false, None),
            ),
            ("SAMPLE05", facts(Some("ira_roth"), None, false, None)),
        ]);
        assert_eq!(l["SAMPLE04"], "Robinhood · joint");
        assert_eq!(l["SAMPLE05"], "Robinhood · Roth IRA");
    }

    #[test]
    fn accounts_sharing_a_kind_take_an_ordinal_when_every_one_is_dated() {
        let l = labels(&[
            ("SAMPLE01", facts(Some("individual"), None, true, None)),
            (
                "SAMPLE03",
                facts(Some("individual"), None, false, Some("2025-01-02")),
            ),
            (
                "SAMPLE02",
                facts(Some("individual"), None, false, Some("2024-06-01")),
            ),
        ]);
        // The default first, then by the day each opened — not by number.
        assert_eq!(l["SAMPLE02"], "Robinhood · individual (2)");
        assert_eq!(l["SAMPLE03"], "Robinhood · individual (3)");
    }

    #[test]
    fn undated_accounts_sharing_a_kind_take_their_last_four_digits() {
        let l = labels(&[
            ("SAMPLE01", facts(Some("individual"), None, true, None)),
            ("SAMPLE0002", facts(Some("individual"), None, false, None)),
        ]);
        assert_eq!(l["SAMPLE0002"], "Robinhood · individual …0002");
    }

    #[test]
    fn accounts_sharing_a_nickname_and_last_four_are_numbered() {
        let l = labels(&[
            (
                "AAAA0002",
                facts(Some("individual"), Some("Twin"), false, None),
            ),
            (
                "BBBB0002",
                facts(Some("individual"), Some("Twin"), false, None),
            ),
            (
                "CCCC0003",
                facts(Some("individual"), Some("Twin"), false, None),
            ),
        ]);
        assert_eq!(l["AAAA0002"], "Robinhood · Twin …0002 #1");
        assert_eq!(l["BBBB0002"], "Robinhood · Twin …0002 #2");
        assert_eq!(l["CCCC0003"], "Robinhood · Twin …0003");
        let l = labels(&[
            ("SAMPLE01", facts(Some("individual"), None, true, None)),
            ("AAAA0002", facts(Some("individual"), None, false, None)),
            ("BBBB0002", facts(Some("individual"), None, false, None)),
        ]);
        assert_eq!(l["AAAA0002"], "Robinhood · individual …0002 #1");
        assert_eq!(l["BBBB0002"], "Robinhood · individual …0002 #2");
    }

    #[test]
    fn no_label_shows_the_full_account_number() {
        let l = labels(&[
            ("SAMPLE0001", facts(Some("individual"), None, true, None)),
            ("SAMPLE0002", facts(None, None, false, None)),
            ("SAMPLE0003", facts(Some("individual"), None, false, None)),
            (
                "SAMPLE0004",
                facts(Some("individual"), Some("Twin"), false, None),
            ),
            (
                "SAMPLE0005",
                facts(Some("individual"), Some("Twin"), false, None),
            ),
        ]);
        assert_eq!(l["SAMPLE0002"], "Robinhood · account …0002");
        assert_eq!(l["SAMPLE0004"], "Robinhood · Twin …0004");
        assert_eq!(l["SAMPLE0005"], "Robinhood · Twin …0005");
        for (number, label) in &l {
            assert!(!label.contains(number.as_str()), "{label}");
        }
        assert_eq!(
            crate::accounts::fallback_label("rhd:SAMPLE0009"),
            "rhd · account …0009"
        );
        assert_eq!(crate::accounts::fallback_label("rhd"), "rhd");
    }
}
