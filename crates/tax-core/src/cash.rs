//! The household's **cash reserves** derived from the captured financial
//! positions — the machine feed for the scenario's `savings.cash_on_hand`
//! (the emergency reserve) and `savings.tax_earmarked` (the April tax
//! reserve). Pure over the stored snapshots, the entity registry, the
//! owner's account designations and the date. The predecessor's `tax pull`
//! savings fill (`commands::savings_fill` in tax-cli) landed the result; a
//! front end of tax-core takes its place.
//!
//! **Roles.** Accounts have jobs, so "sum every cash account" is wrong. The
//! owner designates accounts in `savings.accounts` (provider, account,
//! role): `emergency` counts in `cash_on_hand`, `tax_reserve` in
//! `tax_earmarked`, `goal` (a home fund) in neither. The two figures never
//! share an account — `estimate::savings` treats the earmark as separate
//! from cash on hand, so one account in both would be counted twice.
//!
//! **Undesignated accounts** are placed by type: a cash-type account
//! (checking, savings, money market, cash management — money spendable at
//! par today) is emergency cash by default; anything else (investment,
//! retirement, a credit line) is in neither figure. The default keeps a
//! newly opened bank account counted the day it is captured instead of
//! silently left out, and the report lists every account with its
//! placement, so a default is never mistaken for a designation. The type
//! strings are each provider's own vocabulary (`net-worth/v1` carries them
//! verbatim and no family profile normalizes them), so each position source
//! declares its classifier ([`CashRule`]): `cash` is a bank balance at one
//! provider and a non-margin brokerage account at another.
//!
//! **Fail closed.** An undesignated account whose type its provider's
//! classifier does not know, a cash account with no readable balance, a
//! classifying provider whose snapshot lists no accounts, a snapshot from a
//! provider the registry no longer carries (a designation of one of its
//! accounts does not resolve either), and a provider whose newest capture
//! the read left out ([`positions::LeftOut`]) are each named
//! ([`Unclassified`]). A designation that matches no captured account,
//! several, or an account another designation claims is named too
//! ([`Resolution`]) — never read as zero. Each makes a figure incomplete,
//! so the fill refuses it. A designated account with no readable balance
//! refuses too, unless its capture's net worth proves it empty
//! ([`positions::UnpricedBound`]: m1f lists an account M1 cannot price with
//! no balance, and its unmatched Invest remainder, within
//! [`positions::UNPRICED_TOLERANCE`] of zero, is all such accounts hold
//! together): it is then read as $0.00 and named. An undesignated account
//! with no balance needs no such proof — the cash rules place m1f's
//! investment accounts in neither figure, and its cash product lines always
//! carry their totals.
//!
//! **Staleness.** Each component carries the date its figures are as of
//! ([`positions::data_as_of`]: an offline feed's own date, else the
//! capture's). A provider
//! whose newest capture is older than its account cadence
//! ([`positions::age_threshold`], the rule the predecessor's `tax positions`
//! warned by) is `stale`,
//! with its age. A provider whose entities are all `closed` is
//! excluded and named: its last reading is money that has left.

use std::collections::BTreeMap;

use serde_json::Value;

use crate::estimate::amount::Amount;
use crate::estimate::scenario::{AccountDesignation, AccountRole};
use crate::positions::{self, PositionKind};
use crate::store::{cli_status, Entity, EntityStatus};

/// What one account is by its type alone.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AccountClass {
    /// Checking, savings, money-market or cash management: spendable at par.
    Cash,
    /// Invested (brokerage, retirement) or borrowed (a credit line).
    NotCash,
}

/// How a position source's accounts divide into cash and not-cash.
#[derive(Clone, Copy)]
pub enum CashRule {
    /// None of its accounts is cash: a loan servicer, or a brokerage whose
    /// feeds list brokerage accounts only (rhd's `cash` designation is a
    /// non-margin brokerage account, not a bank balance).
    NoCash,
    /// Each account by its `type`, in the provider's vocabulary; `None` is
    /// a type the classifier does not know (named, never guessed).
    ByType(fn(&str) -> Option<AccountClass>),
}

/// sofi-cli's `net-worth/v1` types (`accounts::kind_of`): `checking`,
/// `savings`, else the provider's raw type lowercased.
pub fn sfi_class(account_type: &str) -> Option<AccountClass> {
    match account_type {
        "checking" | "savings" => Some(AccountClass::Cash),
        _ => None,
    }
}

/// wealthfront-cli's `accountType`, verbatim (wealthfront-cli docs/api.md
/// §3.5): the `_CASH` registrations are its cash accounts; the taxable and
/// retirement registrations are invested, and so are the `_STOCK` ones —
/// its stock-investing (self-directed brokerage) accounts, such as
/// `PERSONAL_STOCK`.
pub fn wfr_class(account_type: &str) -> Option<AccountClass> {
    match account_type {
        "PERSONAL_CASH" | "JOINT_CASH" | "TRUST_CASH" => Some(AccountClass::Cash),
        "JOINT" | "INDIVIDUAL" | "TRUST" | "TAXABLE_INVESTMENT" => Some(AccountClass::NotCash),
        t if t.ends_with("_STOCK") => Some(AccountClass::NotCash),
        t if t.contains("IRA") || t.contains("401K") || t.contains("529") => {
            Some(AccountClass::NotCash)
        }
        _ => None,
    }
}

/// m1-cli's `net-worth/v1` row types (m1-cli docs/api.md): the product
/// lines (`accountTotals[].type`) — Spend (checking) and Earn (high-yield
/// savings) are cash; Invest is invested; Borrow is a credit line, owed
/// rather than held — and, from m1-cli 0.2.0, the investment accounts the
/// Invest line is split into, each typed in the family spelling
/// (`ira_traditional`, `ira_roth`, `individual`, …): invested, whatever
/// the registration.
pub fn m1f_class(account_type: &str) -> Option<AccountClass> {
    match account_type {
        "Spend" | "Earn" => Some(AccountClass::Cash),
        "Invest" | "Borrow" => Some(AccountClass::NotCash),
        "individual" | "joint" | "custodial" | "trust" | "crypto" | "partnership" | "llc"
        | "corporation" | "other" => Some(AccountClass::NotCash),
        t if t.starts_with("ira_") => Some(AccountClass::NotCash),
        _ => None,
    }
}

/// Where one account's balance lands.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Placement {
    /// Designated, or an undesignated cash-type account: `cash_on_hand`.
    Emergency { designated: bool },
    /// Designated `tax_reserve`: `tax_earmarked`.
    TaxReserve,
    /// Designated `goal`: neither figure.
    Goal,
    /// Undesignated and not cash: neither figure.
    NotCash,
}

impl Placement {
    pub fn as_str(self) -> &'static str {
        match self {
            Placement::Emergency { designated: true } => "emergency",
            Placement::Emergency { designated: false } => "emergency (undesignated cash)",
            Placement::TaxReserve => "tax_reserve",
            Placement::Goal => "goal",
            Placement::NotCash => "not cash",
        }
    }
}

/// One account of a component.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Account {
    pub account_number: Option<String>,
    pub account_type: Option<String>,
    pub total: Amount,
    /// A designated account with no balance in its capture, read as $0.00
    /// because the capture proves it empty: the unmatched remainder that
    /// does ([`positions::UnpricedBound::proof_of_empty`]).
    pub unpriced_bound: Option<Amount>,
    pub placement: Placement,
    /// The designation's label, when it carries one.
    pub label: Option<String>,
}

/// One provider's newest capture, as it feeds the figures.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Component {
    pub provider: String,
    pub as_of: String,
    /// Days from `as_of` to the pull date (`None` for an unreadable date).
    pub age_days: Option<i64>,
    /// The provider's cadence ([`positions::age_threshold`]) and the kind
    /// it came from.
    pub threshold_days: i64,
    pub basis: String,
    pub entity_status: Option<EntityStatus>,
    pub accounts: Vec<Account>,
    /// The capture's feeds whose CLI warned they may be incomplete
    /// ([`crate::feed_warning::of_capture`]): an account such a feed left out
    /// is in neither figure.
    pub warned: Vec<crate::feed_warning::Warned>,
}

impl Component {
    /// Σ the accounts placed `placement` matches.
    fn sum(&self, keep: impl Fn(Placement) -> bool) -> Amount {
        self.accounts
            .iter()
            .filter(|a| keep(a.placement))
            .map(|a| a.total)
            .sum()
    }

    /// Its emergency cash.
    pub fn cash(&self) -> Amount {
        self.sum(|p| matches!(p, Placement::Emergency { .. }))
    }

    /// Its tax-reserve balance.
    pub fn reserve(&self) -> Amount {
        self.sum(|p| p == Placement::TaxReserve)
    }

    fn holds(&self, keep: impl Fn(Placement) -> bool) -> bool {
        self.accounts.iter().any(|a| keep(a.placement))
    }

    pub fn holds_cash(&self) -> bool {
        self.holds(|p| matches!(p, Placement::Emergency { .. }))
    }

    pub fn holds_reserve(&self) -> bool {
        self.holds(|p| p == Placement::TaxReserve)
    }

    /// Older than its cadence (an unreadable date is stale too: nothing
    /// says it is current).
    pub fn stale(&self) -> bool {
        self.age_days.is_none_or(|d| d > self.threshold_days)
    }
}

/// An account (or a whole snapshot) the figures cannot place.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Unclassified {
    pub provider: String,
    pub as_of: String,
    pub account_type: Option<String>,
    /// The balance as published, verbatim, when there is one.
    pub total: Option<String>,
    pub reason: String,
}

/// One designation, resolved against the captures — or why it did not.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Resolution {
    pub designation: AccountDesignation,
    /// `(as_of, balance)` of the one account it names.
    pub result: Result<(String, Amount), String>,
    /// That account's class by its type alone (`None`: unresolved, or a
    /// type its provider's rule does not know) — what says whether an
    /// `overflow_to_emergency` reserve is spendable cash.
    pub class: Option<AccountClass>,
}

/// The derivation: both figures and everything they read, left out or
/// could not place.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Derivation {
    /// Σ every emergency account: `cash_on_hand`.
    pub cash: Amount,
    /// Σ every tax-reserve account: `tax_earmarked`.
    pub reserve: Amount,
    /// Every asset provider's newest capture.
    pub components: Vec<Component>,
    pub unclassified: Vec<Unclassified>,
    /// (provider, why) for a capture left out on purpose.
    pub excluded: Vec<(String, String)>,
    /// Every designation, in the scenario's order.
    pub designations: Vec<Resolution>,
}

impl Derivation {
    fn dated<'a>(
        &'a self,
        keep: impl Fn(&Component) -> bool + 'a,
    ) -> impl Iterator<Item = &'a Component> {
        self.components.iter().filter(move |c| keep(c))
    }

    /// The components that hold emergency cash.
    pub fn cash_components(&self) -> impl Iterator<Item = &Component> {
        self.dated(Component::holds_cash)
    }

    /// The components that hold a tax-reserve account.
    pub fn reserve_components(&self) -> impl Iterator<Item = &Component> {
        self.dated(Component::holds_reserve)
    }

    /// Does any designation name a tax-reserve account?
    pub fn reserve_designated(&self) -> bool {
        self.designations
            .iter()
            .any(|r| r.designation.role == AccountRole::TaxReserve)
    }

    /// Every warned feed among the components.
    pub fn warned(&self) -> impl Iterator<Item = &crate::feed_warning::Warned> {
        self.components.iter().flat_map(|c| c.warned.iter())
    }

    /// The designations that did not resolve.
    pub fn unresolved(&self) -> Vec<&Resolution> {
        self.designations
            .iter()
            .filter(|r| r.result.is_err())
            .collect()
    }
}

/// The oldest `as_of` of a set of components — a figure's stamp date — and
/// each provider's own.
pub fn dates<'a>(
    components: impl Iterator<Item = &'a Component>,
) -> (Option<String>, BTreeMap<String, String>) {
    let captures: BTreeMap<String, String> = components
        .map(|c| (c.provider.clone(), c.as_of.clone()))
        .collect();
    (captures.values().min().cloned(), captures)
}

fn age(as_of: &str, today: &str) -> Option<i64> {
    let (a, t) = (
        crate::core::time::iso_days(as_of)?,
        crate::core::time::iso_days(today)?,
    );
    Some(t - a)
}

/// A row's balance: `total` is a `Money` object.
fn row_total(row: &Value) -> Option<(String, Amount)> {
    let raw = row.get("total")?.get("amount")?.as_str()?;
    Amount::parse_valuation(raw)
        .ok()
        .map(|a| (raw.to_string(), a))
}

fn field<'a>(row: &'a Value, key: &str) -> Option<&'a str> {
    row.get(key).and_then(Value::as_str)
}

/// An account's class by its type under its provider's rule.
fn class_of(rule: CashRule, account_type: Option<&str>) -> Option<AccountClass> {
    match (rule, account_type) {
        (CashRule::NoCash, _) => Some(AccountClass::NotCash),
        (CashRule::ByType(classify), Some(t)) => classify(t),
        (CashRule::ByType(_), None) => None,
    }
}

/// The rows a designation names, by the rule every designation shares
/// ([`crate::accounts::designated`]): number, then name, then type.
fn matching(rows: &[Value], account: &str) -> Vec<usize> {
    crate::accounts::designated(rows, account, |r| crate::accounts::DesignationKeys {
        number: field(r, "account_number"),
        name: field(r, "name"),
        kind: field(r, "type"),
    })
}

/// Leave out a provider whose entities are all closed: its designations
/// do not resolve, and its last reading is named as not counted.
fn close(
    resolutions: &mut [Resolution],
    excluded: &mut Vec<(String, String)>,
    provider: &str,
    as_of: &str,
) {
    for r in resolutions
        .iter_mut()
        .filter(|r| r.designation.provider == provider)
    {
        r.result = Err(format!(
            "`{provider}`'s entity is closed — its accounts are no longer captured; \
             designate where the money is now"
        ));
    }
    excluded.push((
        provider.to_string(),
        format!("entity closed — its last reading ({as_of}) is not counted"),
    ));
}

/// Derive both figures from the newest snapshot per provider (`snapshots`,
/// as `positions::read_latest_snapshots` reads them, with this pull's fresh
/// captures in place of the stored ones) and the providers whose newest
/// capture that read left out (`left_out`). Debt snapshots are skipped.
pub fn derive(
    snapshots: &[Value],
    left_out: &[positions::LeftOut],
    entities: &[Entity],
    today: &str,
    designations: &[AccountDesignation],
) -> Derivation {
    let mut components: Vec<Component> = Vec::new();
    let mut unclassified: Vec<Unclassified> = Vec::new();
    let mut excluded: Vec<(String, String)> = Vec::new();
    let mut resolutions: Vec<Resolution> = designations
        .iter()
        .map(|d| Resolution {
            designation: d.clone(),
            class: None,
            result: Err(format!(
                "no captured position for `{}` — capture it with `tax pull --only positions \
                 --provider {}`",
                d.provider, d.provider
            )),
        })
        .collect();
    // A left-out capture could hold any account, a cash one among them.
    for l in left_out {
        if positions::source_for(&l.provider).is_some_and(|s| s.kind == PositionKind::Debt) {
            continue;
        }
        // A closed provider's money has left, whether its last file reads.
        if cli_status(entities, &l.provider) == Some(EntityStatus::Closed) {
            close(&mut resolutions, &mut excluded, &l.provider, &l.as_of);
            continue;
        }
        let why = format!(
            "its newest capture ({}) is left out: {} — {}",
            l.as_of,
            l.why.reason(),
            l.why.remedy()
        );
        for r in resolutions
            .iter_mut()
            .filter(|r| r.designation.provider == l.provider)
        {
            r.result = Err(format!("`{}`: {why}", l.provider));
        }
        unclassified.push(Unclassified {
            provider: l.provider.clone(),
            as_of: l.as_of.clone(),
            account_type: None,
            total: None,
            reason: why,
        });
    }

    for snap in snapshots {
        if field(snap, "kind") != Some(PositionKind::Asset.as_str()) {
            continue;
        }
        let Some(provider) = field(snap, "provider") else {
            continue;
        };
        let as_of = positions::data_as_of(snap);
        let mine: Vec<usize> = (0..designations.len())
            .filter(|&i| designations[i].provider == provider)
            .collect();
        let status = cli_status(entities, provider);
        if status == Some(EntityStatus::Closed) {
            close(&mut resolutions, &mut excluded, provider, &as_of);
            continue;
        }
        let unplaced =
            |account_type: Option<&str>, total: Option<String>, reason: String| Unclassified {
                provider: provider.to_string(),
                as_of: as_of.clone(),
                account_type: account_type.map(str::to_string),
                total,
                reason,
            };
        let rows = positions::account_rows(snap).unwrap_or_default();
        // A row with no balance that the capture proves empty, and the
        // remainder that does.
        let bound = positions::unpriced_bound(snap);
        let proven_empty = |row: &Value| {
            bound.as_ref().and_then(|b| {
                b.proof_of_empty(row_total(row).map(|(_, a)| a), field(row, "account_number"))
            })
        };

        // Which row each designation names; a row two designations name is
        // neither's.
        let mut claimed: BTreeMap<usize, usize> = BTreeMap::new(); // row → designation
        for &i in &mine {
            let account = &designations[i].account;
            let hits = matching(&rows, account);
            resolutions[i].result = match hits.as_slice() {
                [] => Err(format!(
                    "no `{provider}` account `{account}` in its newest capture ({as_of}) — \
                     name an account number, name or type its positions capture lists"
                )),
                [row] => match claimed.get(row) {
                    Some(&other) => {
                        let why = format!(
                            "`{provider}` `{account}` is the same account as `{}` — designate \
                             it once",
                            designations[other].account
                        );
                        resolutions[other].result = Err(why.clone());
                        Err(why)
                    }
                    None => {
                        claimed.insert(*row, i);
                        match (row_total(&rows[*row]), proven_empty(&rows[*row])) {
                            (Some((_, amount)), _) => Ok((as_of.clone(), amount)),
                            (None, Some(_)) => Ok((as_of.clone(), Amount::ZERO)),
                            (None, None) => Err(format!(
                                "`{provider}` `{account}` has no readable balance in its newest \
                                 capture ({as_of})"
                            )),
                        }
                    }
                },
                many => Err(format!(
                    "{} `{provider}` accounts answer to `{account}` in its newest capture \
                     ({as_of}) — name one by its account number",
                    many.len()
                )),
            };
        }

        let Some(source) = positions::source_for(provider) else {
            // No component is built, so a designation resolved here would
            // read as counted while its balance is in neither figure.
            for &i in claimed.values() {
                if resolutions[i].result.is_ok() {
                    resolutions[i].result = Err(format!(
                        "`{provider}` is not a provider the position registry carries, so its \
                         capture ({as_of}) is not read"
                    ));
                }
            }
            unclassified.push(unplaced(
                None,
                None,
                "a stored snapshot from a provider the position registry no longer \
                 carries — no rule says which of its accounts are cash"
                    .into(),
            ));
            continue;
        };
        for (&row, &i) in &claimed {
            if resolutions[i].result.is_ok() {
                resolutions[i].class = class_of(source.cash, field(&rows[row], "type"));
            }
        }
        if let (CashRule::ByType(_), true) = (source.cash, rows.is_empty()) {
            unclassified.push(unplaced(
                None,
                None,
                "the snapshot lists no accounts, so its cash cannot be told from its \
                 investments"
                    .into(),
            ));
        }

        let mut accounts: Vec<Account> = Vec::new();
        for (r, row) in rows.iter().enumerate() {
            let account_type = field(row, "type");
            let total = row_total(row);
            let designated = claimed
                .get(&r)
                .map(|&i| &resolutions[i])
                .filter(|res| res.result.is_ok());
            let placement = match designated {
                Some(res) => match res.designation.role {
                    AccountRole::Emergency => Placement::Emergency { designated: true },
                    AccountRole::TaxReserve => Placement::TaxReserve,
                    AccountRole::Goal => Placement::Goal,
                },
                None => {
                    let class = class_of(source.cash, account_type);
                    match (class, &total) {
                        (Some(AccountClass::NotCash), _) => Placement::NotCash,
                        (Some(AccountClass::Cash), Some(_)) => {
                            Placement::Emergency { designated: false }
                        }
                        (Some(AccountClass::Cash), None) => {
                            unclassified.push(unplaced(
                                account_type,
                                None,
                                "a cash account with no readable balance".into(),
                            ));
                            continue;
                        }
                        (None, _) => {
                            unclassified.push(unplaced(
                                account_type,
                                total.as_ref().map(|(raw, _)| raw.clone()),
                                // The maintainer's fix is a type in the
                                // provider's classifier (`CashRule`).
                                format!(
                                    "`{provider}` account type `{}` is not supported yet — \
                                     designate the account's role in `savings.accounts`",
                                    account_type.unwrap_or("<none>")
                                ),
                            ));
                            continue;
                        }
                    }
                }
            };
            let (amount, unpriced_bound) = match (total, proven_empty(row)) {
                (Some((_, amount)), _) => (amount, None),
                (None, Some(bound)) if designated.is_some() => (Amount::ZERO, Some(bound)),
                // A designated row with no balance: its designation says so.
                // An undesignated one is in neither figure.
                _ => continue,
            };
            accounts.push(Account {
                account_number: field(row, "account_number").map(str::to_string),
                account_type: account_type.map(str::to_string),
                total: amount,
                unpriced_bound,
                placement,
                label: designated.and_then(|res| res.designation.label.clone()),
            });
        }
        let (threshold_days, basis) = positions::age_threshold(entities, provider, "asset");
        components.push(Component {
            provider: provider.to_string(),
            age_days: age(&as_of, today),
            as_of,
            threshold_days,
            basis,
            entity_status: status,
            accounts,
            warned: crate::feed_warning::of_capture(snap),
        });
    }
    components.sort_by(|a, b| a.provider.cmp(&b.provider));
    Derivation {
        cash: components.iter().map(Component::cash).sum(),
        reserve: components.iter().map(Component::reserve).sum(),
        components,
        unclassified,
        excluded,
        designations: resolutions,
    }
}

#[cfg(test)]
pub(crate) mod tests;
