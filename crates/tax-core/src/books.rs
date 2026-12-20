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
//!   (`Robinhood · Sample`), else its kind (`Robinhood · individual`). Accounts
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
mod tests;
