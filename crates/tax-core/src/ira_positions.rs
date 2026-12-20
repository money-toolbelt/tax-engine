//! The **December 31 value** of each person's traditional IRAs, derived
//! from the captured financial positions — the machine feed for the
//! scenario's `ira.<owner>.year_end_value` (Form 8606 line 6). Pure over the
//! chosen snapshots, the entity registry, the owner's designations, the
//! filing status and the date. The predecessor's `tax pull` IRA fill picked
//! the snapshots and landed the result; here the IRA year-end check
//! (`commands::ira_fill`, arriving with the estimate command) picks them.
//!
//! **Which capture.** § 408(d)(2) values a person's IRAs at the close of
//! the calendar year. A capture is dated by its figures
//! ([`positions::data_as_of`]): an offline feed's stored import is as old as
//! the feed says, whenever it was pulled. Per provider, the capture whose
//! figures are earliest from December 31 to [`YEAR_END_WINDOW_DAYS`] after
//! it is the year-end reading ([`Reading::YearEnd`]); without one, the
//! capture whose figures are nearest December 31 stands in, provisionally
//! ([`Reading::Provisional`]) — the estimate names it as such until a
//! capture with figures in the window replaces it, however late it is
//! pulled ([`pick`]).
//!
//! **Which accounts.** Line 6 counts every traditional, SEP and SIMPLE IRA
//! (a rollover IRA is a traditional one); a Roth IRA, a taxable account, a
//! 401(k) and an inherited IRA (its own Form 8606, per decedent) are out.
//! The type strings are each provider's own vocabulary, so each position
//! source declares how its feeds name an IRA ([`IraRule`]). A type the rule
//! does not know is not an IRA: it is named ([`Placement::UnknownType`]),
//! never counted. A designation (`ira.accounts`) counts an account its
//! provider's feed does not type as an IRA, and is refused on one the feed
//! types as a Roth IRA or a non-IRA account.
//!
//! **Whose.** An IRA belongs to one person ([`Attribution`]), in order: the
//! owner's designation; the provider's entity owner (the entity's `owner`,
//! which the predecessor set with `tax entities update --owner`; a `joint`
//! entity says nothing about one person's IRA); a
//! return with one person on it (single, head of household); and, on a
//! married return, the taxpayer when every unattributed traditional IRA
//! sits in one provider login — one login is one person's, and the CLIs are
//! the owner's — a default the fill names. Anything else is
//! [`Placement::Unattributed`].
//!
//! **Complete or refuse.** An unattributed traditional IRA, a designation
//! that does not resolve to exactly one captured account, a chosen capture
//! that does not read as a snapshot (of a provider whose feeds type an IRA,
//! or one a designation names), a positions feed that cannot be read as
//! accounts (a row names no account) while a row is stamped a traditional
//! IRA, a page-capped positions feed the accounts would be read from, and,
//! under a rule that reads no positions ([`IraRule::Untyped`],
//! [`IraRule::ByType`]), a positions row stamped `is_retirement` (a
//! retirement account that can be neither typed nor valued) make every
//! person's figure incomplete — the IRA could be either's —
//! so each is named and both figures are refused ([`Derivation::blockers`],
//! [`OwnerValueError::Refused`]). An unreadable capture of a provider that
//! could hold no counted IRA, a capture that lists no account at all, and
//! an unreadable capture nearer December 31 that was passed over for a
//! readable one ([`Inputs::passed_over`], for any provider) are only named
//! ([`Derivation::unread`]). An IRA of the person with no
//! readable balance refuses that person's figure, unless its capture's net
//! worth proves it empty ([`positions::UnpricedBound`]): m1f lists an
//! account M1 cannot price with no balance, and its unmatched Invest
//! remainder is the most every such account holds together, since no
//! account holds less than nothing. Within [`positions::UNPRICED_TOLERANCE`]
//! of zero, the IRA is counted as $0.00 and named
//! ([`Derivation::unpriced_zeroed`]); a remainder farther from zero, or
//! none, refuses as before. A provider whose entities are all `closed` counts only a
//! year-end reading: a provisional one is money that has left.
//!
//! **Which feed.** A provider whose accounts are read by account
//! ([`IraRule::ByAccount`], m1f) is read from the best feed its capture
//! holds ([`AccountFeed`]): the account list, else per-account net-worth
//! rows, else its per-symbol rows grouped by account — a capture taken
//! before the account list was captured still names and types each
//! account, valued by its holdings' market values (cash not yet invested
//! is then not in it, and the fill says so) — else its product lines, whose
//! lumped investment total is of unknown type. An account of unknown type
//! that may hold money is listed by [`Derivation::unknown_types`]: it could
//! be a traditional IRA missing from line 6.

use std::collections::{BTreeMap, BTreeSet};

use serde_json::Value;

use crate::estimate::amount::{Amount, Rate};
use crate::estimate::retirement::IraOwner;
use crate::estimate::scenario::IraAccountDesignation;
use crate::positions::{self, PositionKind};
use crate::store::{cli_owner, cli_status, CliOwner, Entity, EntityStatus};

/// The schema a provider's account list answers (`<cli> accounts list`).
const ACCOUNT_LIST: &str = crate::accounts::ACCOUNT_LIST_SCHEMA;

/// What one account is, for Form 8606 line 6.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum IraClass {
    /// A traditional, SEP or SIMPLE IRA: in line 6.
    Traditional,
    /// A Roth IRA: out of line 6.
    Roth,
    /// Not an IRA line 6 counts (taxable, cash, a 401(k), an inherited IRA).
    NotIra,
}

/// How a position source's feeds name an IRA.
#[derive(Clone, Copy)]
pub enum IraRule {
    /// No feed of the provider names an account's IRA type: a bank, a loan
    /// servicer, a brokerage whose account type says only cash or margin
    /// (schw). Only a designation counts one of its accounts.
    Untyped,
    /// Each `net-worth/v1` account by its `type`; `None` is a type the rule
    /// does not know.
    ByType(fn(&str) -> Option<IraClass>),
    /// Each account of the best per-account feed the capture holds
    /// ([`AccountFeed`]): the account list (`registration`, valued by
    /// `total_value`; the brokerage profile's `brokerage-account-list/v1`
    /// by `equity`), else per-account `net-worth/v1` rows (`type`), else
    /// the per-symbol rows grouped by account (`account_type`, else
    /// `registration`, valued by their market values), else the product
    /// lines of a lumped `net-worth/v1` (m1f before it split its Invest
    /// line by account). `None` is a type the rule does not know.
    ByAccount(fn(&str) -> Option<IraClass>),
}

/// Which feed a capture's accounts were read from, under
/// [`IraRule::ByAccount`] — and so what an account's balance includes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AccountFeed {
    /// `account-list/v1` (or the brokerage profile's
    /// `brokerage-account-list/v1`): each account's own total, cash
    /// included.
    AccountList,
    /// `net-worth/v1` rows carrying an `account_id`: each account's own
    /// total, cash included.
    NetWorthAccounts,
    /// `position-list/v1` grouped by account: the market value of each
    /// account's holdings — cash not yet invested is not in it.
    Positions,
    /// `net-worth/v1` product lines (`Invest`, `Earn`, …): no account of
    /// its own, so an investment total is of unknown type.
    ProductLines,
    /// The provider's own account rows (`net-worth/v1` or the brokerage
    /// account list), under a by-type or untyped rule.
    Accounts,
}

impl AccountFeed {
    pub fn as_str(self) -> &'static str {
        match self {
            AccountFeed::AccountList => "account list",
            AccountFeed::NetWorthAccounts => "net worth by account",
            AccountFeed::Positions => "positions by account",
            AccountFeed::ProductLines => "net worth by product line",
            AccountFeed::Accounts => "accounts",
        }
    }
}

/// robinhood-cli's account designations (`net-worth/v1` `type`, the same
/// string `account-list/v1` names `kind` — robinhood-cli docs/api.md §3.2):
/// `ira_traditional` and `ira_roth`; `individual` and the joint
/// registrations are taxable. `cash` and `margin` are the coarser
/// designation rhd falls back to when the richer one is absent, and an IRA
/// can carry either, so they are not known.
pub fn rhd_ira(account_type: &str) -> Option<IraClass> {
    let t = account_type.to_ascii_lowercase();
    match t.as_str() {
        "ira_traditional" => Some(IraClass::Traditional),
        "ira_roth" => Some(IraClass::Roth),
        "individual" | "custodial" => Some(IraClass::NotIra),
        t if t.starts_with("joint") => Some(IraClass::NotIra),
        _ => None,
    }
}

/// m1-cli's account types, in both its spellings (m1-cli docs/api.md):
/// M1's `registration` (`AccountRegistrationEnum`) and the family
/// `account_type` m1-cli derives from it (robinhood-cli's vocabulary).
/// `TRADITIONAL_IRA`/`ira_traditional` (a rollover IRA is registered so —
/// M1 has no rollover registration) and `SEP_IRA`/`ira_sep` are in line 6,
/// `ROTH_IRA`/`ira_roth` is not, and the taxable and entity registrations
/// are not IRAs. Of the product lines a lumped `net-worth/v1` lists, Earn
/// (savings), Spend (checking) and Borrow (a credit line) hold no IRA;
/// `Invest` is every investment account in one figure, so it is not known,
/// and neither is `OTHER`.
pub fn m1f_ira(kind: &str) -> Option<IraClass> {
    match kind {
        "TRADITIONAL_IRA" | "SEP_IRA" | "ira_traditional" | "ira_sep" => {
            Some(IraClass::Traditional)
        }
        "ROTH_IRA" | "ira_roth" => Some(IraClass::Roth),
        "INDIVIDUAL" | "JOINT" | "CRYPTO" | "CUSTODIAL" | "PARTNERSHIP" | "LLC" | "CORPORATION"
        | "TRUST" | "individual" | "joint" | "crypto" | "custodial" | "partnership" | "llc"
        | "corporation" | "trust" => Some(IraClass::NotIra),
        "Earn" | "Spend" | "Borrow" => Some(IraClass::NotIra),
        _ => None,
    }
}

/// etrade-cli's `registration`, E*TRADE's `accountType` verbatim
/// (etrade-cli docs/api.md §3.1, about ninety values). A traditional IRA
/// (`IRA`, its rollover and minor forms), a SEP (`SEPIRA`, `SARSEPIRA`)
/// and a SIMPLE IRA are in line 6; the Roth forms are not; an inherited
/// IRA (the `BENF` forms, its own Form 8606 per decedent), an employer plan
/// (`INDIVIDUAL_K`, the pension and profit-sharing plans) and the taxable
/// registrations are not IRAs. Every other value is not known: named,
/// never counted.
pub fn etrd_ira(registration: &str) -> Option<IraClass> {
    match registration {
        "IRA" | "IRA_ROLLOVER" | "IRA_MINOR" | "TRD_IRA_MINORS" | "SEPIRA" | "SARSEPIRA"
        | "SIMPLE_IRA" => Some(IraClass::Traditional),
        "ROTHIRA" | "CONVERSION_ROTH_IRA" | "ROTH_IRA_MINORS" => Some(IraClass::Roth),
        r if r.starts_with("BENF") => Some(IraClass::NotIra),
        "INDIVIDUAL" | "JOINT" | "JTTEN" | "JTWROS" | "TIC" | "COMM_PROP" | "CUSTODIAL"
        | "TRUST" | "ESTATE" | "CORPORATION" | "PARTNERSHIP" | "COVERDELL_ESA" | "INDIVIDUAL_K"
        | "ROTH_INDIVIDUAL_K" | "MONEY_PURCHASE" | "PROFIT_SHARING" => Some(IraClass::NotIra),
        _ => None,
    }
}

/// fidelity-cli's account kinds, in both its spellings (fidelity-cli
/// `account::KINDS`): the registration (`IRA`, `ROLLOVER_IRA`, …) and the
/// family `type` (`ira_traditional`, `ira_rollover`, …). A traditional,
/// rollover, SEP or SIMPLE IRA is in line 6; a Roth IRA is not; an
/// inherited IRA, an HSA, an employer plan, a 529 and the taxable, custodial
/// and trust accounts are not IRAs. `unknown` (a kind fid could not tell
/// from the account's name) is not known.
pub fn fid_ira(kind: &str) -> Option<IraClass> {
    match kind {
        "IRA" | "ROLLOVER_IRA" | "SEP_IRA" | "SIMPLE_IRA" | "ira_traditional" | "ira_rollover"
        | "ira_sep" | "ira_simple" => Some(IraClass::Traditional),
        "ROTH_IRA" | "ira_roth" => Some(IraClass::Roth),
        "INHERITED_IRA" | "HSA" | "EMPLOYER_PLAN" | "EDUCATION_529" | "CUSTODIAL" | "TRUST"
        | "JOINT" | "INDIVIDUAL" | "ira_inherited" | "hsa" | "401k" | "403b" | "457b" | "529"
        | "custodial" | "trust" | "joint" | "individual" => Some(IraClass::NotIra),
        _ => None,
    }
}

/// wealthfront-cli's `accountType`, verbatim: the cash and taxable
/// registrations are not IRAs. No capture has shown how it spells an IRA
/// (the predecessor's docs/integrations/cli-gaps.md), so every other type — an IRA among
/// them — is not known; a designation counts one.
pub fn wfr_ira(account_type: &str) -> Option<IraClass> {
    match account_type {
        "PERSONAL_CASH" | "JOINT_CASH" | "TRUST_CASH" | "JOINT" | "INDIVIDUAL" | "TRUST"
        | "TAXABLE_INVESTMENT" => Some(IraClass::NotIra),
        _ => None,
    }
}

/// Which capture of a provider the year's value reads.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Reading {
    /// Dated from December 31 through [`YEAR_END_WINDOW_DAYS`] after it: the
    /// year-end balance.
    YearEnd,
    /// Any other date, before or after December 31, standing in for the
    /// year-end balance.
    Provisional,
}

impl Reading {
    pub fn as_str(self) -> &'static str {
        match self {
            Reading::YearEnd => "year_end",
            Reading::Provisional => "provisional",
        }
    }
}

/// December 31 of `year`, as an ISO date.
pub fn year_end(year: u16) -> String {
    format!("{year}-12-31")
}

pub use crate::estimate::scenario::YEAR_END_WINDOW_DAYS;

/// Days from December 31 of `year` to `as_of` (negative before it); `None`
/// for a date that is not ISO.
fn days_after_year_end(as_of: &str, year: u16) -> Option<i64> {
    Some(crate::core::time::iso_days(as_of)? - crate::core::time::iso_days(&year_end(year))?)
}

/// The reading a capture whose figures are dated `as_of` is for `year`:
/// year-end from December 31 through [`YEAR_END_WINDOW_DAYS`] after it,
/// else provisional (an unreadable date too: nothing says it is the
/// year-end balance).
pub fn reading_of(as_of: &str, year: u16) -> Reading {
    if crate::estimate::scenario::in_year_end_window(as_of, year) {
        Reading::YearEnd
    } else {
        Reading::Provisional
    }
}

/// One capture a provider's year-end value could read: the date directory
/// it is stored under (the pull's date) and the date its figures are as of
/// ([`positions::data_as_of`]). The two differ for an offline feed, whose
/// stored import is as old as the feed says. A capture whose figures cannot
/// be read (a torn file, another version, another login's) is a candidate
/// all the same, dated by its directory ([`Candidate::unread`]). An
/// unreadable year-end capture is chosen over any provisional one, and
/// reported unreadable (refusing the figure if its provider could hold a
/// counted IRA), never read from an older capture in its place. Among
/// provisional captures, a readable one is chosen over an unreadable one.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Candidate {
    pub dir: String,
    pub data: String,
    /// Whether its figures read; `false` for [`Candidate::unread`].
    pub readable: bool,
}

impl Candidate {
    /// A readable capture: its directory date and its figures' date.
    pub fn read(dir: &str, data: &str) -> Self {
        Candidate {
            dir: dir.to_string(),
            data: data.to_string(),
            readable: true,
        }
    }

    /// A capture whose figures cannot be read: dated by its directory.
    pub fn unread(dir: &str) -> Self {
        Candidate {
            dir: dir.to_string(),
            data: dir.to_string(),
            readable: false,
        }
    }
}

/// The capture the year's value reads, among a provider's `candidates`
/// (any order), judged by each one's figures' date: the earliest in the
/// year-end window ([`reading_of`]), a readable one first; else, among the
/// readable captures (all of them when none reads), whichever of the latest
/// before December 31 and the earliest after it is nearer December 31 (the
/// one before on a tie), provisionally. Of captures with the same figures'
/// date, the latest pull is read. An unreadable provisional capture is
/// therefore chosen only when no capture reads, and any readable pull
/// takes its place; the unreadable captures passed over that way are
/// [`passed_over`]'s to name. Returns the chosen capture's directory date
/// and its reading; `None` without candidates.
pub fn pick(candidates: &[Candidate], year: u16) -> Option<(&str, Reading)> {
    let end = year_end(year);
    // Earliest figures' date, then the latest pull.
    let earliest = |a: &&Candidate, b: &&Candidate| a.data.cmp(&b.data).then(b.dir.cmp(&a.dir));
    let in_window: Vec<&Candidate> = candidates
        .iter()
        .filter(|c| reading_of(&c.data, year) == Reading::YearEnd)
        .collect();
    let in_window = in_window
        .iter()
        .copied()
        .filter(|c| c.readable)
        .min_by(earliest)
        .or_else(|| in_window.iter().copied().min_by(earliest));
    let any_readable = candidates.iter().any(|c| c.readable);
    let usable: Vec<&Candidate> = candidates
        .iter()
        .filter(|c| c.readable || !any_readable)
        .collect();
    let chosen = match in_window {
        Some(c) => c,
        None => {
            let before = usable
                .iter()
                .copied()
                .filter(|c| c.data.as_str() < end.as_str())
                .max_by(|a, b| a.data.cmp(&b.data).then(a.dir.cmp(&b.dir)));
            let after = usable
                .iter()
                .copied()
                .filter(|c| c.data.as_str() >= end.as_str())
                .min_by(earliest);
            let distance =
                |c: &Candidate| days_after_year_end(&c.data, year).map_or(i64::MAX, i64::abs);
            match (before, after) {
                (Some(b), Some(a)) if distance(a) < distance(b) => a,
                (b, a) => b.or(a)?,
            }
        }
    };
    Some((chosen.dir.as_str(), reading_of(&chosen.data, year)))
}

/// The unreadable candidates [`pick`] passed over for `chosen` (a directory
/// date it returned) whose dates are nearer December 31 than the chosen
/// one's figures, before or after it: a capture under another version,
/// say, that the reader cannot read yet.
pub fn passed_over<'a>(candidates: &'a [Candidate], year: u16, chosen: &str) -> Vec<&'a Candidate> {
    let distance = |c: &Candidate| days_after_year_end(&c.data, year).map_or(i64::MAX, i64::abs);
    let Some(picked) = candidates.iter().find(|c| c.dir == chosen) else {
        return Vec::new();
    };
    let bound = distance(picked);
    candidates
        .iter()
        .filter(|c| !c.readable && c.dir != chosen && distance(c) < bound)
        .collect()
}

/// How an IRA's owner was decided.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Attribution {
    /// The owner's `ira.accounts` designation.
    Designation,
    /// The provider's entity owner (`tax entities update --owner`).
    EntityOwner,
    /// A return with one person on it (single, head of household).
    OnePerson,
    /// The default on a married return: the one login holding every
    /// unattributed traditional IRA is the taxpayer's.
    OneLogin,
}

impl Attribution {
    pub fn as_str(self) -> &'static str {
        match self {
            Attribution::Designation => "designation",
            Attribution::EntityOwner => "entity owner",
            Attribution::OnePerson => "one person on the return",
            Attribution::OneLogin => "default: the one login with IRAs",
        }
    }
}

/// Where one captured account lands.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Placement {
    /// A traditional, SEP or SIMPLE IRA, in its owner's line 6.
    Ira { owner: IraOwner, by: Attribution },
    /// A traditional IRA no rule attributes to one person, and why.
    Unattributed(String),
    /// A Roth IRA: out of line 6.
    Roth,
    /// Not an IRA line 6 counts.
    NotIra,
    /// A type the provider's rule does not know: not an IRA, and named.
    UnknownType,
    /// The provider's feeds name no IRA type: counted only if designated.
    Untyped,
}

impl Placement {
    pub fn as_str(&self) -> &'static str {
        match self {
            Placement::Ira { .. } => "traditional IRA",
            Placement::Unattributed(_) => "traditional IRA, owner unknown",
            Placement::Roth => "Roth IRA (not in line 6)",
            Placement::NotIra => "not an IRA",
            Placement::UnknownType => "unknown type (not read as an IRA)",
            Placement::Untyped => "not typed by its feed (not read as an IRA)",
        }
    }
}

/// One account of a component.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Account {
    /// The account number (m1f: its account id), when the feed names one.
    pub account: Option<String>,
    /// The account's name in its feed (m1f: the owner's nickname for it).
    pub name: Option<String>,
    pub account_type: Option<String>,
    /// `None`: the feed carries no readable balance.
    pub total: Option<Amount>,
    /// With no readable balance, the capture's unmatched remainder when it
    /// proves the account empty ([`positions::UnpricedBound::proof_of_empty`]):
    /// the account is then read as holding $0.00.
    pub unpriced_bound: Option<Amount>,
    pub placement: Placement,
    /// The designation's label.
    pub label: Option<String>,
}

impl Account {
    /// How a message names the account: its name, else its number, else its
    /// type.
    pub fn display(&self) -> &str {
        self.name
            .as_deref()
            .or(self.account.as_deref())
            .or(self.account_type.as_deref())
            .unwrap_or("<unnamed>")
    }
}

/// One provider's chosen capture.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Component {
    pub provider: String,
    pub as_of: String,
    pub reading: Reading,
    /// Days from `as_of` to the pull date.
    pub age_days: Option<i64>,
    /// The provider's cadence ([`positions::age_threshold`]) and its basis.
    pub threshold_days: i64,
    pub basis: String,
    /// The feed the accounts were read from.
    pub feed: AccountFeed,
    pub accounts: Vec<Account>,
    /// The capture's feeds whose CLI warned they may be incomplete
    /// ([`crate::feed_warning::of_capture`]): an IRA such a feed left out is
    /// missing from the sum.
    pub warned: Vec<crate::feed_warning::Warned>,
}

impl Component {
    /// A provisional reading older than its cadence (a year-end reading's
    /// age does not matter: it is the balance of its date).
    pub fn stale(&self) -> bool {
        self.reading == Reading::Provisional
            && self.age_days.is_none_or(|d| d > self.threshold_days)
    }

    fn holds(&self, owner: IraOwner) -> bool {
        self.accounts
            .iter()
            .any(|a| matches!(a.placement, Placement::Ira { owner: o, .. } if o == owner))
    }
}

/// One designation, resolved against the chosen captures — or why not.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Resolution {
    pub designation: IraAccountDesignation,
    /// `(as_of, balance)` of the one account it names.
    pub result: Result<(String, Option<Amount>), String>,
}

/// The derivation: every component with its accounts placed, the
/// designations resolved, and what was left out.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Derivation {
    pub year: u16,
    pub components: Vec<Component>,
    pub designations: Vec<Resolution>,
    /// (provider, why) for a capture left out on purpose.
    pub excluded: Vec<(String, String)>,
    /// (provider, why) for what a capture leaves unread without making a
    /// figure incomplete: a capture whose feeds list no account at all; an
    /// unreadable capture of a provider that could hold no counted IRA; an
    /// unreadable capture nearer December 31 that was passed over for a
    /// readable one ([`Inputs::passed_over`], for any provider); a
    /// positions feed passed over because a row names no account, when no
    /// row is stamped a traditional IRA (with one, it is a blocker); and an
    /// account whose positions disagree on its type, read as of unknown
    /// type.
    pub unread: Vec<(String, String)>,
    /// What makes every person's figure incomplete.
    pub blockers: Vec<String>,
}

/// One person's December 31 value as derived.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OwnerValue {
    /// Σ the person's captured traditional IRAs.
    pub total: Amount,
    /// The oldest contributing capture's date (the stamp's `as_of`).
    pub as_of: String,
    /// Each contributing provider's capture date.
    pub captures: BTreeMap<String, String>,
    /// Year-end when every contributing capture is.
    pub reading: Reading,
}

/// Why a person has no December 31 value.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum OwnerValueError {
    /// The sum would be incomplete or wrong; each cause named.
    Refused(Vec<String>),
    /// Nothing to sum, and why.
    NotDerived(String),
}

impl OwnerValueError {
    /// The fill's landing tag for it (`refused`, `not-derived`).
    pub fn landing(&self) -> &'static str {
        match self {
            OwnerValueError::Refused(_) => "refused",
            OwnerValueError::NotDerived(_) => "not-derived",
        }
    }
}

impl std::fmt::Display for OwnerValueError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            OwnerValueError::Refused(causes) => write!(
                f,
                "refused: {} — the sum would be incomplete",
                causes.join("; ")
            ),
            OwnerValueError::NotDerived(why) => write!(f, "not derived: {why}"),
        }
    }
}

impl Derivation {
    /// The person's value, or why there is none.
    pub fn owner_value(&self, owner: IraOwner) -> Result<OwnerValue, OwnerValueError> {
        let mut causes = self.blockers.clone();
        let mut total = Amount::ZERO;
        let mut captures = BTreeMap::new();
        let mut reading = Reading::YearEnd;
        for c in self.components.iter().filter(|c| c.holds(owner)) {
            captures.insert(c.provider.clone(), c.as_of.clone());
            if c.reading == Reading::Provisional {
                reading = Reading::Provisional;
            }
            for a in &c.accounts {
                if !matches!(a.placement, Placement::Ira { owner: o, .. } if o == owner) {
                    continue;
                }
                match (a.total, a.unpriced_bound) {
                    (Some(t), _) => total += t,
                    // Proved empty: counted as zero, and named.
                    (None, Some(_)) => {}
                    (None, None) => causes.push(format!(
                        "`{}` IRA `{}` has no readable balance in its capture ({})",
                        c.provider,
                        a.display(),
                        c.as_of
                    )),
                }
            }
        }
        if !causes.is_empty() {
            return Err(OwnerValueError::Refused(causes));
        }
        let Some(as_of) = captures.values().min().cloned() else {
            return Err(OwnerValueError::NotDerived(format!(
                "no captured traditional, SEP or SIMPLE IRA is the {}'s — an account the feeds \
                 do not type as one counts once designated in `ira.accounts`",
                owner.as_str()
            )));
        };
        Ok(OwnerValue {
            total,
            as_of,
            captures,
            reading,
        })
    }

    /// The captured accounts whose type the provider's rule does not know
    /// ([`Placement::UnknownType`]) and that may hold money — any of them
    /// could be a traditional IRA missing from line 6. An account read as
    /// holding exactly zero cannot change the sum and is left out, and so is
    /// one its capture proves empty (`unpriced_bound`: designated, it would
    /// count $0.00); one with no readable balance otherwise is kept.
    pub fn unknown_types(&self) -> Vec<(&Component, &Account)> {
        self.components
            .iter()
            .flat_map(|c| c.accounts.iter().map(move |a| (c, a)))
            .filter(|(_, a)| a.placement == Placement::UnknownType)
            .filter(|(_, a)| match a.total {
                Some(t) => !t.is_zero(),
                None => a.unpriced_bound.is_none(),
            })
            .collect()
    }

    /// Each component's IRAs counted as $0.00 for want of a balance because
    /// the capture proves them empty (`unpriced_bound`), with the remainder
    /// that proves it; components with none are left out.
    pub fn unpriced_zeroed(&self) -> Vec<(&Component, Vec<&Account>, Amount)> {
        self.components
            .iter()
            .filter_map(|c| {
                let zeroed: Vec<&Account> = c
                    .accounts
                    .iter()
                    .filter(|a| matches!(a.placement, Placement::Ira { .. }))
                    .filter(|a| a.total.is_none())
                    .filter(|a| a.unpriced_bound.is_some())
                    .collect();
                let bound = zeroed.first()?.unpriced_bound?;
                Some((c, zeroed, bound))
            })
            .collect()
    }

    /// Every warned feed among the components.
    pub fn warned(&self) -> impl Iterator<Item = &crate::feed_warning::Warned> {
        self.components.iter().flat_map(|c| c.warned.iter())
    }

    /// The providers whose IRAs fell to the taxpayer by the one-login
    /// default.
    pub fn defaulted(&self) -> Vec<&str> {
        self.components
            .iter()
            .filter(|c| {
                c.accounts.iter().any(|a| {
                    matches!(
                        a.placement,
                        Placement::Ira {
                            by: Attribution::OneLogin,
                            ..
                        }
                    )
                })
            })
            .map(|c| c.provider.as_str())
            .collect()
    }
}

/// The unattributed traditional IRAs, grouped by why: each reason once,
/// with every account it holds back (`` `rhd` `SAMPLE2222` ``).
pub fn unattributed(components: &[Component]) -> BTreeMap<String, Vec<String>> {
    let mut out: BTreeMap<String, Vec<String>> = BTreeMap::new();
    for c in components {
        for a in &c.accounts {
            if let Placement::Unattributed(why) = &a.placement {
                let name = a.display();
                out.entry(why.clone())
                    .or_default()
                    .push(format!("`{}` `{name}`", c.provider));
            }
        }
    }
    out
}

/// A row of a provider's accounts, as the IRA rule reads it.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Row {
    account: Option<String>,
    name: Option<String>,
    kind: Option<String>,
    total: Option<Amount>,
}

fn str_at<'a>(v: &'a Value, key: &str) -> Option<&'a str> {
    v.get(key)
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
}

fn money_at(v: &Value, key: &str) -> Option<Amount> {
    v.get(key)
        .and_then(|m| m.get("amount"))
        .and_then(Value::as_str)
        .and_then(|raw| Amount::parse_valuation(raw).ok())
}

/// The items of one of the snapshot's feeds, when it holds any.
fn items<'a>(snap: &'a Value, schema: &str, key: &str) -> Option<&'a Vec<Value>> {
    snap.get("sources")
        .and_then(|s| s.get(schema))
        .and_then(|d| d.get(key))
        .and_then(Value::as_array)
        .filter(|rows| !rows.is_empty())
}

/// `account-list/v1`: each account with its `registration` and its own
/// `total_value`.
fn account_list_rows(snap: &Value) -> Option<Vec<Row>> {
    let list = items(snap, ACCOUNT_LIST, "items")?;
    Some(
        list.iter()
            .map(|item| Row {
                account: str_at(item, "id").map(str::to_string),
                name: str_at(item, "name").map(str::to_string),
                kind: str_at(item, "registration")
                    .or_else(|| str_at(item, "account_type"))
                    .map(str::to_string),
                total: money_at(item, "total_value"),
            })
            .collect(),
    )
}

/// The brokerage profile's `brokerage-account-list/v1` (etrd, fid, vgd, lnc): each
/// account by its masked `account_number` (else its `id`), its
/// `registration` (else its `type`), and its `equity`, which holds its
/// cash.
fn brokerage_account_rows(snap: &Value) -> Option<Vec<Row>> {
    let list = items(snap, crate::brokerage::ACCOUNTS_SCHEMA, "items")?;
    Some(
        list.iter()
            .map(|item| Row {
                account: str_at(item, "account_number")
                    .or_else(|| str_at(item, "id"))
                    .map(str::to_string),
                name: str_at(item, "name").map(str::to_string),
                kind: str_at(item, "registration")
                    .or_else(|| str_at(item, "type"))
                    .map(str::to_string),
                total: money_at(item, "equity"),
            })
            .collect(),
    )
}

/// `net-worth/v1` rows, when at least one is an account of its own (it
/// carries an `account_id`): the account rows, plus any product line or
/// remainder row beside them, each by its `type`.
fn net_worth_account_rows(snap: &Value) -> Option<Vec<Row>> {
    let rows = items(snap, "net-worth/v1", "accounts")?;
    if !rows.iter().any(|r| str_at(r, "account_id").is_some()) {
        return None;
    }
    Some(rows.iter().map(net_worth_row).collect())
}

fn net_worth_row(r: &Value) -> Row {
    Row {
        account: str_at(r, "account_id")
            .or_else(|| str_at(r, "account_number"))
            .map(str::to_string),
        name: str_at(r, "name").map(str::to_string),
        kind: str_at(r, "type").map(str::to_string),
        total: money_at(r, "total"),
    }
}

/// The positions feed read as accounts ([`position_account_rows`]).
#[derive(Debug, PartialEq, Eq)]
struct PositionAccounts {
    rows: Vec<Row>,
    /// One note per account whose rows disagree on its type: it is read as
    /// of unknown type, never as the first row's.
    conflicts: Vec<String>,
}

/// `position-list/v1` grouped by the account each row names (`account_id`,
/// else `account_name`), in first-seen order: each account's type from its
/// rows' `account_type`, else `registration`, and its value the sum of its
/// rows' `market_value` — `None` when any row lacks one. A capture from
/// before the account list was captured reads this way.
///
/// `None` without the feed. `Some(Err)` when a row names no account at all:
/// its holding could belong to any account (an IRA among them), so the feed
/// cannot value accounts and is not read as one.
fn position_account_rows(snap: &Value) -> Option<Result<PositionAccounts, String>> {
    let list = items(snap, "position-list/v1", "items")?;
    let unnamed = list
        .iter()
        .filter(|r| str_at(r, "account_id").is_none() && str_at(r, "account_name").is_none())
        .count();
    if unnamed > 0 {
        return Some(Err(format!(
            "{unnamed} of its {} positions name no account (no `account_id` or \
             `account_name`), so its accounts cannot be told apart from them",
            list.len()
        )));
    }
    let mut out: Vec<Row> = Vec::new();
    // Each account's types as its rows give them, in first-seen order.
    let mut kinds: Vec<Vec<String>> = Vec::new();
    let mut index: BTreeMap<(Option<String>, Option<String>), usize> = BTreeMap::new();
    for r in list {
        let account = str_at(r, "account_id").map(str::to_string);
        let name = str_at(r, "account_name").map(str::to_string);
        let key = match &account {
            Some(_) => (account.clone(), None),
            None => (None, name.clone()),
        };
        let i = *index.entry(key).or_insert_with(|| {
            out.push(Row {
                account: account.clone(),
                name: name.clone(),
                kind: None,
                total: Some(Amount::ZERO),
            });
            kinds.push(Vec::new());
            out.len() - 1
        });
        let kind = str_at(r, "account_type").or_else(|| str_at(r, "registration"));
        if let Some(k) = kind.filter(|k| !kinds[i].iter().any(|seen| seen == k)) {
            kinds[i].push(k.to_string());
        }
        let row = &mut out[i];
        if row.name.is_none() {
            row.name = name;
        }
        row.total = match (row.total, money_at(r, "market_value")) {
            (Some(sum), Some(v)) => Some(sum + v),
            _ => None,
        };
    }
    let mut conflicts = Vec::new();
    for (row, kinds) in out.iter_mut().zip(kinds) {
        match kinds.as_slice() {
            [one] => row.kind = Some(one.clone()),
            [] => {}
            many => conflicts.push(format!(
                "account `{}`'s positions disagree on its type (`{}`), so it is read as of \
                 unknown type",
                row.name
                    .as_deref()
                    .or(row.account.as_deref())
                    .unwrap_or("<unnamed>"),
                many.join("`, `")
            )),
        }
    }
    Some(Ok(PositionAccounts {
        rows: out,
        conflicts,
    }))
}

/// A capture's accounts as one feed lists them ([`rows`]).
struct FeedRows {
    rows: Vec<Row>,
    feed: AccountFeed,
    /// What the reading leaves uncertain, each named in the derivation's
    /// `unread`: a feed passed over, an account of conflicting type.
    notes: Vec<String>,
    /// What makes every person's figure incomplete, each pushed into the
    /// derivation's `blockers`: a positions feed passed over while one of
    /// its rows is stamped a traditional IRA — an IRA held that no feed of
    /// the capture can value — or because it is page-capped; or, under a
    /// rule that reads no positions, a row stamped `is_retirement`.
    blockers: Vec<String>,
}

/// Whether any `position-list/v1` row is stamped (its `account_type`, else
/// its `registration`) with a type the rule classes as a traditional IRA.
fn positions_show_traditional(snap: &Value, classify: fn(&str) -> Option<IraClass>) -> bool {
    items(snap, "position-list/v1", "items")
        .into_iter()
        .flatten()
        .filter_map(|r| str_at(r, "account_type").or_else(|| str_at(r, "registration")))
        .any(|kind| classify(kind) == Some(IraClass::Traditional))
}

/// The snapshot's accounts under its rule, and the feed they came from: for
/// [`IraRule::ByAccount`], the best per-account feed the capture holds;
/// else the rows the Accounts view lists.
fn rows(snap: &Value, rule: IraRule) -> FeedRows {
    let accounts_view = |feed| {
        let rows = positions::account_rows(snap)
            .unwrap_or_default()
            .iter()
            .map(|r| Row {
                account: str_at(r, "account_number").map(str::to_string),
                name: str_at(r, "name").map(str::to_string),
                kind: str_at(r, "type").map(str::to_string),
                total: money_at(r, "total"),
            })
            .collect();
        FeedRows {
            rows,
            feed,
            notes: Vec::new(),
            blockers: Vec::new(),
        }
    };
    let feed = |rows, feed| FeedRows {
        rows,
        feed,
        notes: Vec::new(),
        blockers: Vec::new(),
    };
    match rule {
        IraRule::ByAccount(classify) => {
            if let Some(rows) = account_list_rows(snap).or_else(|| brokerage_account_rows(snap)) {
                return feed(rows, AccountFeed::AccountList);
            }
            if let Some(rows) = net_worth_account_rows(snap) {
                return feed(rows, AccountFeed::NetWorthAccounts);
            }
            if positions::per_symbol_capped(snap) && position_account_rows(snap).is_some() {
                // A page-capped feed leaves out rows, a traditional IRA's
                // among them: no account it lists is whole, and one it cut
                // off entirely is not listed at all.
                let mut out = accounts_view(AccountFeed::ProductLines);
                out.blockers.push(
                    "its positions are page-capped (`truncated`), so no account can be valued \
                     from them and a traditional IRA among the rows cut off cannot be seen"
                        .to_string(),
                );
                return out;
            }
            match position_account_rows(snap) {
                Some(Ok(p)) => FeedRows {
                    notes: p.conflicts,
                    ..feed(p.rows, AccountFeed::Positions)
                },
                Some(Err(why)) => {
                    let passed_over = format!(
                        "its positions are not read as accounts: {why}; its product lines are \
                         read instead"
                    );
                    let mut out = accounts_view(AccountFeed::ProductLines);
                    // A traditional IRA among the positions is an IRA held
                    // that nothing here can value: every figure refuses.
                    if positions_show_traditional(snap, classify) {
                        out.blockers.push(format!(
                            "{passed_over}, and its positions hold a traditional IRA, so that \
                             IRA cannot be valued"
                        ));
                    } else {
                        out.notes.push(passed_over);
                    }
                    out
                }
                None => accounts_view(AccountFeed::ProductLines),
            }
        }
        IraRule::Untyped | IraRule::ByType(_) => {
            let mut out = accounts_view(AccountFeed::Accounts);
            // The positions are no account feed under this rule, so a
            // retirement account among them is held and seen by nothing
            // here: it cannot be typed, valued or designated.
            let retirement = positions_show_retirement(snap);
            if retirement > 0 {
                out.blockers.push(format!(
                    "{retirement} of its positions are stamped as held in a retirement \
                     account (`is_retirement`), which this provider's accounts do not list, \
                     so a traditional IRA among them can be neither typed nor valued"
                ));
            }
            out
        }
    }
}

/// How many `position-list/v1` rows are stamped `is_retirement: true`.
fn positions_show_retirement(snap: &Value) -> usize {
    items(snap, "position-list/v1", "items")
        .into_iter()
        .flatten()
        .filter(|r| r.get("is_retirement").and_then(Value::as_bool) == Some(true))
        .count()
}

/// The rule's class for a row's type (`None`: untyped, or unknown).
fn class_of(rule: IraRule, kind: Option<&str>) -> Option<IraClass> {
    match (rule, kind) {
        (IraRule::ByType(f) | IraRule::ByAccount(f), Some(k)) => f(k),
        _ => None,
    }
}

/// The rows a designation names, by the rule every designation shares
/// ([`crate::accounts::designated`]): number (m1f: account id), then name,
/// then type.
fn matching(rows: &[Row], account: &str) -> Vec<usize> {
    crate::accounts::designated(rows, account, |r| crate::accounts::DesignationKeys {
        number: r.account.as_deref(),
        name: r.name.as_deref(),
        kind: r.kind.as_deref(),
    })
}

fn age(as_of: &str, today: &str) -> Option<i64> {
    Some(crate::core::time::iso_days(today)? - crate::core::time::iso_days(as_of)?)
}

/// What the inputs to [`derive`] are.
pub struct Inputs<'a> {
    pub year: u16,
    /// One capture per provider: the one [`pick`] chose.
    pub snapshots: &'a [Value],
    pub entities: &'a [Entity],
    /// The pull date.
    pub today: &'a str,
    /// A married return (joint or separate): two people's IRAs may be
    /// captured.
    pub married: bool,
    pub designations: &'a [IraAccountDesignation],
    /// The captures [`pick`] chose that did not read as a position
    /// snapshot, each with why ([`positions::read_snapshots_why`]). A
    /// closed provider's provisional capture is excluded (its designations
    /// do not resolve). Any other is a blocker when the provider's feeds
    /// type an IRA or a designation names it, else only named; a
    /// designation naming it points at the capture and its remedy.
    pub unreadable: &'a [positions::LeftOut],
    /// The unreadable captures [`pick`] passed over for a readable one
    /// farther from December 31 ([`passed_over`]), each with why: named in
    /// `unread` (a closed provider's are not), since had they read the value
    /// would read them.
    pub passed_over: &'a [positions::LeftOut],
}

/// Derive every person's December 31 value from the chosen captures (see
/// the module doc for the rules).
pub fn derive(inputs: &Inputs) -> Derivation {
    let Inputs {
        year,
        snapshots,
        entities,
        today,
        married,
        designations,
        unreadable,
        passed_over,
    } = *inputs;
    let mut components: Vec<Component> = Vec::new();
    let mut excluded: Vec<(String, String)> = Vec::new();
    let mut unread: Vec<(String, String)> = Vec::new();
    let mut blockers: Vec<String> = Vec::new();
    // The closed providers whose provisional capture did not read: their
    // designations are refused below as a closed provider's are.
    let mut closed_unread: Vec<&str> = Vec::new();
    for positions::LeftOut {
        provider,
        as_of,
        why,
    } in passed_over
    {
        // A closed provider's older reading is excluded, not read.
        if cli_status(entities, provider) == Some(EntityStatus::Closed) {
            continue;
        }
        // A lost dated capture is not replaced by the next pull's newest.
        let remedy = match why {
            positions::LeftOutWhy::Unparsed | positions::LeftOutWhy::NotASnapshot => {
                "restore the file from a copy if one exists".to_string()
            }
            good => good.remedy(),
        };
        unread.push((
            provider.clone(),
            format!(
                "its capture of {as_of} (`{}`), nearer December 31, is left out: {} — \
                 {remedy}; the value reads another capture, farther from December 31, until \
                 this one reads",
                positions::rel(as_of, provider),
                why.reason(),
            ),
        ));
    }
    // The open providers whose chosen capture did not read, and why: a
    // designation naming one points at that capture, not at a new pull.
    let mut open_unread: Vec<(&str, String)> = Vec::new();
    for positions::LeftOut {
        provider,
        as_of,
        why,
    } in unreadable
    {
        // A closed provider's provisional reading is money that has left,
        // whether its file reads: excluded, as a readable one is.
        if cli_status(entities, provider) == Some(EntityStatus::Closed)
            && reading_of(as_of, year) == Reading::Provisional
        {
            closed_unread.push(provider.as_str());
            excluded.push((
                provider.clone(),
                format!(
                    "entity closed — its last reading ({as_of}) is not a year-end reading, \
                     money that has left"
                ),
            ));
            continue;
        }
        let by_hand = "state the December 31 value by hand (`tax note figure \
                       ira.<owner>.year_end_value`)";
        // A good file (another version, another login's) keeps its own
        // remedy. A lost year-end capture is the one this year's value
        // reads, so a new pull does not replace it; a lost provisional one
        // is chosen only when no capture reads ([`pick`]), so any readable
        // pull takes its place.
        let remedy = match why {
            positions::LeftOutWhy::Unparsed | positions::LeftOutWhy::NotASnapshot => {
                match reading_of(as_of, year) {
                    Reading::YearEnd => format!(
                        "restore the file from a copy if one exists — it is the capture this \
                         year's value reads, so a new pull does not replace it; otherwise \
                         {by_hand}"
                    ),
                    Reading::Provisional => format!(
                        "restore the file from a copy if one exists, or pull again: any capture \
                         that reads takes its place; otherwise {by_hand}"
                    ),
                }
            }
            positions::LeftOutWhy::OtherLogin(sentence) => format!("{sentence}; or {by_hand}"),
            good => good.remedy(),
        };
        let problem = format!(
            "its capture of {as_of} (`{}`) is left out: {} — {remedy}",
            positions::rel(as_of, provider),
            why.reason()
        );
        // Only a provider whose feeds type an IRA, or one a designation
        // names, could hold an IRA the sum would miss.
        let types_iras =
            positions::source_for(provider).is_some_and(|s| !matches!(s.ira, IraRule::Untyped));
        let designated = designations.iter().any(|d| d.provider == *provider);
        open_unread.push((provider.as_str(), problem.clone()));
        if types_iras || designated {
            blockers.push(format!(
                "`{provider}`: {problem}, so whatever IRAs it holds cannot be counted"
            ));
        } else {
            unread.push((
                provider.clone(),
                format!(
                    "{problem}; its feeds type no IRA and no designation names it, so the sum \
                     does not need it"
                ),
            ));
        }
    }
    let mut resolutions: Vec<Resolution> = designations
        .iter()
        .map(|d| Resolution {
            designation: d.clone(),
            result: Err(format!(
                "no captured position for `{}` — capture it with `tax pull --only positions \
                 --provider {}`",
                d.provider, d.provider
            )),
        })
        .collect();
    for r in resolutions
        .iter_mut()
        .filter(|r| closed_unread.contains(&r.designation.provider.as_str()))
    {
        r.result = Err(format!(
            "`{}`'s entity is closed and it has no year-end capture — designate where the IRA \
             is now",
            r.designation.provider
        ));
    }
    for r in resolutions.iter_mut() {
        if let Some((_, problem)) = open_unread
            .iter()
            .find(|(p, _)| *p == r.designation.provider.as_str())
        {
            r.result = Err(format!("`{}`: {problem}", r.designation.provider));
        }
    }
    // (component index, account index) of each undesignated traditional IRA
    // no entity owner places.
    let mut pending: Vec<(usize, usize)> = Vec::new();

    for snap in snapshots {
        if str_at(snap, "kind") != Some(PositionKind::Asset.as_str()) {
            continue;
        }
        let Some(provider) = str_at(snap, "provider") else {
            continue;
        };
        let as_of = positions::data_as_of(snap);
        let reading = reading_of(&as_of, year);
        let mine: Vec<usize> = (0..designations.len())
            .filter(|&i| designations[i].provider == provider)
            .collect();
        if cli_status(entities, provider) == Some(EntityStatus::Closed)
            && reading == Reading::Provisional
        {
            for &i in &mine {
                resolutions[i].result = Err(format!(
                    "`{provider}`'s entity is closed and it has no year-end capture — designate \
                     where the IRA is now"
                ));
            }
            excluded.push((
                provider.to_string(),
                format!(
                    "entity closed — its last reading ({as_of}) is not a year-end reading, money \
                     that has left"
                ),
            ));
            continue;
        }
        let rule = positions::source_for(provider).map_or(IraRule::Untyped, |s| s.ira);
        let bound = positions::unpriced_bound(snap);
        let FeedRows {
            rows,
            feed,
            notes,
            blockers: feed_blockers,
        } = rows(snap, rule);
        for note in notes {
            unread.push((
                provider.to_string(),
                format!("the capture ({as_of}): {note}"),
            ));
        }
        for why in feed_blockers {
            blockers.push(format!("`{provider}`'s capture ({as_of}): {why}"));
        }
        if rows.is_empty() && !matches!(rule, IraRule::Untyped) {
            let feeds = match rule {
                IraRule::ByAccount(_) => "no account list, net worth or positions",
                _ => "no net worth or account list",
            };
            unread.push((
                provider.to_string(),
                format!(
                    "the capture ({as_of}) lists no account — {feeds} — so whatever IRAs it \
                     holds cannot be read; update `{provider}` and pull again"
                ),
            ));
        }

        // Which row each designation names; a row two designations name is
        // neither's.
        let mut claimed: BTreeMap<usize, usize> = BTreeMap::new();
        for &i in &mine {
            let d = &designations[i];
            let hits = matching(&rows, &d.account);
            resolutions[i].result = match hits.as_slice() {
                [] => Err(format!(
                    "no `{provider}` account `{}` in its capture ({as_of}) — name an account \
                     number, name or type the `ira_fill` report lists",
                    d.account
                )),
                [row] => match claimed.get(row) {
                    Some(&other) => {
                        let why = format!(
                            "`{provider}` `{}` is the same account as `{}` — designate it once",
                            d.account, designations[other].account
                        );
                        resolutions[other].result = Err(why.clone());
                        Err(why)
                    }
                    None => {
                        claimed.insert(*row, i);
                        let r = &rows[*row];
                        match class_of(rule, r.kind.as_deref()) {
                            Some(IraClass::Roth) => Err(format!(
                                "`{provider}` `{}` is a Roth IRA by its type (`{}`) — line 6 \
                                 counts traditional, SEP and SIMPLE IRAs only",
                                d.account,
                                r.kind.as_deref().unwrap_or_default()
                            )),
                            Some(IraClass::NotIra) => Err(format!(
                                "`{provider}` `{}` is not an IRA by its type (`{}`)",
                                d.account,
                                r.kind.as_deref().unwrap_or_default()
                            )),
                            Some(IraClass::Traditional) | None => Ok((as_of.clone(), r.total)),
                        }
                    }
                },
                many => Err(format!(
                    "{} `{provider}` accounts answer to `{}` in its capture ({as_of}) — name \
                     one by its account number",
                    many.len(),
                    d.account
                )),
            };
        }

        let owner_by_entity = match cli_owner(entities, provider) {
            CliOwner::Unattributed => None,
            CliOwner::Fraction(f) if f == Rate::from_millionths(1_000_000) => {
                Some(Ok(IraOwner::Taxpayer))
            }
            CliOwner::Fraction(f) if f == Rate::from_millionths(0) => Some(Ok(IraOwner::Spouse)),
            CliOwner::Fraction(_) => Some(Err(format!(
                "`{provider}`'s entity is joint, and an IRA is one person's — designate it in \
                 `ira.accounts`"
            ))),
            CliOwner::Conflict(why) => Some(Err(why)),
        };
        let mut accounts: Vec<Account> = Vec::new();
        for (r, row) in rows.iter().enumerate() {
            let designated = claimed.get(&r).map(|&i| &resolutions[i]);
            let placement = match designated {
                Some(res) if res.result.is_ok() => Placement::Ira {
                    owner: res.designation.owner,
                    by: Attribution::Designation,
                },
                // A refused designation is named among the designations;
                // the account itself is placed by its type below, so it
                // is neither counted nor silently dropped.
                _ => match (rule, class_of(rule, row.kind.as_deref())) {
                    (IraRule::Untyped, _) => Placement::Untyped,
                    (_, None) => Placement::UnknownType,
                    (_, Some(IraClass::Roth)) => Placement::Roth,
                    (_, Some(IraClass::NotIra)) => Placement::NotIra,
                    (_, Some(IraClass::Traditional)) => match &owner_by_entity {
                        Some(Ok(owner)) => Placement::Ira {
                            owner: *owner,
                            by: Attribution::EntityOwner,
                        },
                        Some(Err(why)) => Placement::Unattributed(why.clone()),
                        None => {
                            pending.push((components.len(), accounts.len()));
                            // Placed below, once every login is known.
                            Placement::Unattributed(String::new())
                        }
                    },
                },
            };
            accounts.push(Account {
                account: row.account.clone(),
                name: row.name.clone(),
                account_type: row.kind.clone(),
                total: row.total,
                unpriced_bound: bound
                    .as_ref()
                    .and_then(|b| b.proof_of_empty(row.total, row.account.as_deref())),
                placement,
                label: designated.and_then(|res| res.designation.label.clone()),
            });
        }
        let (threshold_days, basis) = positions::age_threshold(entities, provider, "asset");
        components.push(Component {
            provider: provider.to_string(),
            age_days: age(&as_of, today),
            as_of,
            reading,
            threshold_days,
            basis,
            feed,
            accounts,
            warned: crate::feed_warning::of_capture(snap),
        });
    }

    // The defaults, for the traditional IRAs neither a designation nor an
    // entity owner placed.
    let logins: BTreeSet<&str> = pending
        .iter()
        .map(|&(c, _)| components[c].provider.as_str())
        .collect();
    let spouse_designated_there = logins.iter().any(|p| {
        designations
            .iter()
            .any(|d| d.provider == *p && d.owner == IraOwner::Spouse)
    });
    let default = if !married {
        Ok(Attribution::OnePerson)
    } else if logins.len() == 1 && !spouse_designated_there {
        Ok(Attribution::OneLogin)
    } else if spouse_designated_there && logins.len() == 1 {
        Err(format!(
            "a spouse's IRA is designated at `{}`, so its other traditional IRAs could be \
             either person's — designate each in `ira.accounts`",
            logins.iter().next().copied().unwrap_or_default()
        ))
    } else {
        Err(format!(
            "{} logins ({}) hold traditional IRAs no designation or entity owner attributes, \
             and either person's could be among them — designate each in `ira.accounts`, or \
             set each entity's owner (`tax entities update <id> --owner taxpayer|spouse`)",
            logins.len(),
            logins.iter().copied().collect::<Vec<_>>().join(", ")
        ))
    };
    for (c, a) in pending {
        components[c].accounts[a].placement = match &default {
            Ok(by) => Placement::Ira {
                owner: IraOwner::Taxpayer,
                by: *by,
            },
            Err(why) => Placement::Unattributed(why.clone()),
        };
    }

    for (why, accounts) in unattributed(&components) {
        blockers.push(format!(
            "traditional IRA {} with no owner: {why}",
            accounts.join(", ")
        ));
    }
    for r in &resolutions {
        if let Err(why) = &r.result {
            blockers.push(format!(
                "the {}'s designation `{}` `{}` did not resolve: {why}",
                r.designation.owner.as_str(),
                r.designation.provider,
                r.designation.account
            ));
        }
    }
    components.sort_by(|a, b| a.provider.cmp(&b.provider));
    Derivation {
        year,
        components,
        designations: resolutions,
        excluded,
        unread,
        blockers,
    }
}

#[cfg(test)]
pub(crate) mod tests;
