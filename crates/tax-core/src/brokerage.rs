//! The family **brokerage profile**: the three DTOs schwab-cli defined and
//! every later brokerage CLI conforms to, field for field —
//! `position-list/v1` (per-symbol holdings: `average_price`, `open_pl`,
//! `asset_type`, and where the broker serves them `cost_basis`,
//! `basis_known` and tax `lots`), `brokerage-account-list/v1` (each
//! account's `equity` and `cash`) and `brokerage-transaction-list/v1`
//! (typed rows: `TRADE` with its `position_effect`, `DIVIDEND_OR_INTEREST`,
//! …).
//!
//! A broker on the profile is declared once, here. The three capture
//! registries build their entries from it (`positions::brokerage_source`,
//! `trades::brokerage_source`, `income::brokerage_source`), so the commands,
//! the cost keys, the trade lift and the income reader are one each, and a
//! [`Brokerage`] holds only what differs between brokers: whether its rows
//! stamp each account's tax status, how its account list names an IRA,
//! which transaction types carry its income ([`IncomeFeed`]), and how each
//! income row says what it is. A new broker on the profile is a new const
//! here and one line in each registry.
//!
//! A 529 plan's CLI is on the profile too (fpp, florida-prepaid-cli): its
//! rows carry the family's 529 tag, it has no income feed
//! ([`IncomeFeed::None`]: a 529's earnings stay in the unit price and are not
//! income, § 529(c)(1)), and its transaction capture keeps every row
//! ([`TransactionFeed::Every`]) because the plan's contributions and
//! withdrawals are what tax-cli reads from it (the gift ledger, Form 1099-Q).
//!
//! Neutral ground, like `crate::stamps`: it imports no capture store.

use serde_json::Value;

use crate::estimate::investment_income::IncomeKind;
use crate::ira_positions::{self, IraRule};
use crate::stamps::{self, AccountStamp};

/// The profile's per-symbol holdings feed (`<cli> positions list`).
pub const POSITIONS_SCHEMA: &str = "position-list/v1";
/// The profile's account list (`<cli> accounts list`).
pub const ACCOUNTS_SCHEMA: &str = "brokerage-account-list/v1";
/// The profile's transaction feed (`<cli> transactions list`).
pub const TRANSACTIONS_SCHEMA: &str = "brokerage-transaction-list/v1";

/// Which transaction types carry a broker's income: the `--type` values the
/// income capture asks for, and the only types its reader accepts.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum IncomeFeed {
    /// Every dividend, interest payment and fund distribution is a
    /// `DIVIDEND_OR_INTEREST` row, told apart by its wording (schw, etrd:
    /// Schwab's vocabulary has no other income type).
    Combined,
    /// Fund distributions have types of their own beside
    /// `DIVIDEND_OR_INTEREST` (fid): `CAPITAL_GAIN_DISTRIBUTION`, long and
    /// short, `TAX_EXEMPT_INTEREST` and `RETURN_OF_CAPITAL`; and so does the
    /// tax withheld from them, `TAX_WITHHOLDING` (foreign tax paid, federal,
    /// state and nonresident withholding).
    Typed,
    /// No income feed at all: a 529 plan's earnings accrue inside its unit
    /// value and are not income of the owner or the beneficiary while they
    /// stay in the plan (§ 529(c)(1)), and its CLI lists no dividend or
    /// interest row (fpp). The income registry leaves such a broker out.
    None,
}

impl IncomeFeed {
    pub const fn types(self) -> &'static [&'static str] {
        match self {
            IncomeFeed::None => &[],
            IncomeFeed::Combined => &["DIVIDEND_OR_INTEREST"],
            IncomeFeed::Typed => &[
                "DIVIDEND_OR_INTEREST",
                "CAPITAL_GAIN_DISTRIBUTION",
                "TAX_EXEMPT_INTEREST",
                "RETURN_OF_CAPITAL",
                "TAX_WITHHOLDING",
            ],
        }
    }
}

/// Which of a broker's transaction rows the trades capture keeps.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TransactionFeed {
    /// The `TRADE` rows (`--type TRADE`, the read realized gains need):
    /// schw, etrd, vgd, lnc.
    Trades,
    /// The `TRADE` rows and the `RECEIVE_AND_DELIVER` ones (`--type TRADE
    /// --type RECEIVE_AND_DELIVER`): an option's expiry, exercise or
    /// assignment, and a split's rows, which the realized replay reads
    /// beside the trades (fid). A broker moves here once its CLI takes the
    /// two types in one read and posts those rows on the family's shape
    /// (the predecessor's docs/integrations/cli-gaps.md, "Corporate actions and option
    /// events").
    TradesAndDeliveries,
    /// Every row, unfiltered (no `--type`): a 529 plan's CLI, whose `--type`
    /// vocabulary is its own (fpp: `contribution`, `withdrawal`, `buy`,
    /// `sell`, `other`) and whose cash rows are what tax-cli reads (a
    /// contribution is a gift to the beneficiary, § 529(c)(2)(A); a
    /// withdrawal is reported on Form 1099-Q). Its trades realize nothing.
    Every,
}

/// One broker on the profile: what its feeds say that another broker's do
/// not.
pub struct Brokerage {
    /// The CLI's binary, the entity registry's `source_cli`.
    pub cli: &'static str,
    /// The account reading its rows carry ([`AccountStamp`]): each row's
    /// account and whose return that account's income is. `None` for a
    /// broker whose rows name no account's tax status (schw: Schwab's
    /// account type says only cash or margin), so its rows are
    /// `Unreported` — read as taxable, with the broker named.
    pub account: Option<AccountStamp>,
    /// How its account list names a traditional IRA, for Form 8606 line 6
    /// ([`IraRule`]).
    pub ira: IraRule,
    /// The transaction types its income rows come under.
    pub income_feed: IncomeFeed,
    /// What one of its income rows is: a dividend, interest, a fund
    /// distribution, or none of these (`Unclassified`, which the income
    /// summation refuses).
    pub income: fn(&Value) -> IncomeKind,
    /// Its transaction feed is known to serve rows it could not stamp with
    /// the account's tax status, and says so (etrd: a row naming an
    /// account its account list does not describe, warned
    /// `account-unstamped`; an etrd from before it stamped transactions at
    /// all). Such a row reads `Unstamped`; the income fill sets it aside
    /// with a note instead of refusing every provider's figures over one
    /// broker's rows. A stamped row reads by its stamp as usual.
    pub sets_aside_unstamped: bool,
    /// Which of its transaction rows the trades capture keeps.
    pub transactions: TransactionFeed,
}

/// Schwab (schwab-cli): the profile's origin. Its rows carry no account
/// tax status, and its income rows say which they are only in Schwab's
/// description.
pub const SCHW: Brokerage = Brokerage {
    cli: "schw",
    account: None,
    ira: IraRule::Untyped,
    income_feed: IncomeFeed::Combined,
    income: income_by_description,
    sets_aside_unstamped: false,
    transactions: TransactionFeed::Trades,
};

/// E*TRADE (etrade-cli): every position and transaction row carries its
/// account's `account_id` and `account_number`, and `account_type`,
/// `registration` (E*TRADE's `accountType`) and `is_retirement` copied
/// from its account list, all three or none. A row naming an account the
/// list does not describe carries none of the three, under an
/// `account-unstamped` warning: unstamped is the absence of `registration`
/// and `is_retirement` ([`stamps::etrd`]), not of `account_type`.
pub const ETRD: Brokerage = Brokerage {
    cli: "etrd",
    account: Some(stamps::ETRD),
    ira: IraRule::ByAccount(ira_positions::etrd_ira),
    income_feed: IncomeFeed::Combined,
    income: etrd_income,
    sets_aside_unstamped: true,
    transactions: TransactionFeed::Trades,
};

/// Fidelity (fidelity-cli, offline: it serves the Positions and History CSV
/// exports `fid import` read): every row carries the account tag
/// (`account_number`, `account_kind`, `registration`, `is_retirement`).
pub const FID: Brokerage = Brokerage {
    cli: "fid",
    account: Some(stamps::FID),
    ira: IraRule::ByAccount(ira_positions::fid_ira),
    income_feed: IncomeFeed::Typed,
    income: fid_income,
    sets_aside_unstamped: false,
    transactions: TransactionFeed::TradesAndDeliveries,
};

/// Vanguard (vanguard-cli, a portal CLI: the person signs in by hand in
/// Chrome with `vgd auth login`, and a read exits 3 once the session has
/// ended, after 10 to 15 idle minutes). It reads one login, the one the
/// registry's `source_profile` names. Its
/// account kinds are fidelity-cli's table, so every row carries the same
/// account tag ([`stamps::VGD`]), the IRA rule is fid's, and its income rows
/// carry fid's types and activity words. Its employer plans (401(k),
/// 403(b)) are `EMPLOYER_PLAN`, retirement, and not IRAs.
pub const VGD: Brokerage = Brokerage {
    cli: "vgd",
    account: Some(stamps::VGD),
    ira: IraRule::ByAccount(ira_positions::fid_ira),
    income_feed: IncomeFeed::Typed,
    income: vgd_income,
    sets_aside_unstamped: false,
    transactions: TransactionFeed::Trades,
};

/// Lincoln Financial (lincoln-cli, offline: it serves the snapshot of its
/// last `lnc import`, which reads pages the account holder saved by hand;
/// Lincoln's terms bar automated access, so tax-cli never runs the import).
/// Every row carries fidelity-cli's account tag ([`stamps::LNC`]): its plans
/// are `EMPLOYER_PLAN` and retirement, an IRA `IRA` or `ROTH_IRA`, so the
/// IRA rule is fid's. Earnings inside a plan are not income until paid out,
/// so it has no income feed; its history carries no `TRADE` row.
pub const LNC: Brokerage = Brokerage {
    cli: "lnc",
    account: Some(stamps::LNC),
    ira: IraRule::ByAccount(ira_positions::fid_ira),
    income_feed: IncomeFeed::None,
    income: plan_no_income,
    sets_aside_unstamped: false,
    transactions: TransactionFeed::Trades,
};

/// The Florida 529 Savings Plan (florida-prepaid-cli, a portal CLI: exit 3
/// when the session the portal ends after about an hour idle is gone, signed
/// in again with `fpp auth login --browser`). Every row carries the family's
/// 529 tag and the plan number's last four as `account_id`; dates are US
/// Eastern calendar dates. Its earnings are not income, so it has no income
/// feed, and its transaction capture keeps every row for the plan's cash
/// flows (contributions, withdrawals).
pub const FPP: Brokerage = Brokerage {
    cli: "fpp",
    account: Some(stamps::FPP),
    ira: IraRule::Untyped,
    income_feed: IncomeFeed::None,
    income: no_income,
    sets_aside_unstamped: false,
    transactions: TransactionFeed::Every,
};

/// Every broker on the profile.
pub const BROKERAGES: &[Brokerage] = &[SCHW, ETRD, FID, VGD, LNC, FPP];

/// The income reading of a broker with no income feed: never asked, and a
/// row that reaches it anyway is no income tax-cli can class.
fn no_income(_row: &Value) -> IncomeKind {
    IncomeKind::Unclassified(
        "a 529 plan's row: its earnings are not income while they stay in the plan \
         (§ 529(c)(1))"
            .into(),
    )
}

/// The income reading of a retirement plan's CLI (lnc): never asked, since
/// earnings inside a qualified plan or an IRA are not income until they are
/// paid out (§ 402(a), § 408(d)), and the payout is reported on a 1099-R.
fn plan_no_income(_row: &Value) -> IncomeKind {
    IncomeKind::Unclassified(
        "a retirement plan's row: its earnings are not income while they stay in the plan \
         (§ 402(a), § 408(d))"
            .into(),
    )
}

/// The profile entry for a `source_cli`, when the broker is on the profile.
pub fn profile(cli: &str) -> Option<&'static Brokerage> {
    BROKERAGES.iter().find(|b| b.cli == cli)
}

/// A text's lowercase alphanumeric words.
fn words(text: &str) -> Vec<String> {
    text.to_lowercase()
        .split(|c: char| !c.is_ascii_alphanumeric())
        .filter(|w| !w.is_empty())
        .map(str::to_string)
        .collect()
}

fn str_of<'a>(row: &'a Value, key: &str) -> Option<&'a str> {
    row.get(key)
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
}

const CAPITAL: &[&str] = &["cap", "capital"];
const GAIN: &[&str] = &["gain", "gains", "gn"];
const LONG: &[&str] = &["long", "lt"];
const SHORT: &[&str] = &["short", "st"];
const DISTRIBUTION: &[&str] = &["dist", "distr", "distrib", "distribution", "distributions"];
const INTEREST: &[&str] = &["interest", "int"];
const DIVIDEND: &[&str] = &["dividend", "dividends", "div"];

/// Every index at which `parts` (each a set of spellings) match as a run
/// of adjacent words: "CAP GAIN", "RETURN OF CAPITAL" as phrases, never as
/// words scattered through a security's name.
fn phrase_at(w: &[String], parts: &[&[&str]]) -> Vec<usize> {
    w.windows(parts.len())
        .enumerate()
        .filter(|(_, run)| {
            run.iter()
                .zip(parts)
                .all(|(word, spellings)| spellings.contains(&word.as_str()))
        })
        .map(|(at, _)| at)
        .collect()
}

fn phrase(w: &[String], parts: &[&[&str]]) -> bool {
    !phrase_at(w, parts).is_empty()
}

/// The term the two-word capital-gain phrase at `at` states beside itself,
/// as `(long, short)`: directly before it ("LT CAP GAIN", "SHORT-TERM CAP
/// GAIN"), or after it as the wording's last words ("CAP GAIN DIST LT",
/// "CAPITAL GAIN LONG TERM"). Nowhere else: a description carries the
/// security's name, and a "SHORT TERM BOND FUND" or a "LONG-TERM TREASURY
/// ETF" says nothing about the distribution it paid.
fn term_beside(w: &[String], at: usize) -> (bool, bool) {
    let is = |word: &String, term: &[&str]| term.contains(&word.as_str());
    let before = match at {
        0 => None,
        _ if at >= 2 && w[at - 1] == "term" => Some(&w[at - 2]),
        _ => Some(&w[at - 1]),
    };
    let mut rest = &w[at + 2..];
    if let Some((first, tail)) = rest.split_first() {
        if DISTRIBUTION.contains(&first.as_str()) {
            rest = tail;
        }
    }
    let after = match rest {
        [word] => Some(word),
        [word, term] if term == "term" => Some(word),
        _ => None,
    };
    let stated =
        |term: &[&str]| before.is_some_and(|b| is(b, term)) || after.is_some_and(|a| is(a, term));
    (stated(LONG), stated(SHORT))
}

/// A fund distribution named by the words of a row's wording: a
/// capital-gain distribution with its term, or a return of capital.
/// `Some(Unclassified)` for a capital-gain distribution whose term the
/// wording does not state beside it, or states both ways (box 2a or box 1a
/// is the whole question, so it is never guessed); `None` when the wording
/// names no distribution.
fn distribution_by_words(w: &[String], wording: &str) -> Option<IncomeKind> {
    let gains = phrase_at(w, &[CAPITAL, GAIN]);
    if !gains.is_empty() {
        let (long, short) = gains
            .iter()
            .map(|&at| term_beside(w, at))
            .fold((false, false), |(l, s), (al, as_)| (l || al, s || as_));
        return Some(match (long, short) {
            (true, false) => IncomeKind::CapitalGainLong,
            (false, true) => IncomeKind::CapitalGainShort,
            _ => IncomeKind::Unclassified(format!(
                "`{wording}`: a capital-gain distribution whose term (long, box 2a; short, box \
                 1a) the wording does not state beside it"
            )),
        });
    }
    // "RETURN OF CAPITAL" with its "of": "TOTAL RETURN CAPITAL" is a name.
    if phrase(w, &[&["return", "rtn"], &["of"], CAPITAL]) {
        return Some(IncomeKind::ReturnOfCapital);
    }
    None
}

const TAX: &[&str] = &["tax", "taxes"];
const WITHHELD: &[&str] = &["withheld", "withholding", "wh"];
const PAID_OR_WITHHELD: &[&str] = &["paid", "withheld", "withholding", "wh"];

/// Tax withheld from a payment, named by the words of a row's wording:
/// foreign tax paid ("FOREIGN TAX PAID", "FOREIGN TAX WITHHELD"), federal
/// backup withholding ("BACKUP WITHHOLDING", "FED TAX W/H", "FEDERAL TAX
/// WITHHELD"), state tax withheld ("STATE TAX W/H") or tax withheld at the
/// nonresident rate ("NRA TAX", "NON-RESIDENT TAX"). `Some(Unclassified)`
/// for a tax withheld whose kind the wording does not state ("TAX
/// WITHHELD"): which box it is, and whether it is a federal payment, is the
/// whole question, so it is never guessed. `None` when the wording names no
/// tax withheld. Each is a phrase, so a security's name ("… TAX-EXEMPT BOND
/// FUND", "… TAX MANAGED FUND") names none of them.
fn withholding_by_words(w: &[String], wording: &str) -> Option<IncomeKind> {
    // "W/H" reads as the words "w" and "h": one word for the phrases.
    let mut joined: Vec<String> = Vec::with_capacity(w.len());
    let mut rest = w;
    while let Some((first, tail)) = rest.split_first() {
        match tail.split_first() {
            Some((h, after)) if first == "w" && h == "h" => {
                joined.push("wh".to_string());
                rest = after;
            }
            _ => {
                joined.push(first.clone());
                rest = tail;
            }
        }
    }
    let w = joined.as_slice();
    let nonresident =
        phrase(w, &[&["nra", "nonresident"], TAX]) || phrase(w, &[&["non"], &["resident"], TAX]);
    if phrase(w, &[&["foreign"], TAX, PAID_OR_WITHHELD]) {
        Some(IncomeKind::ForeignTax)
    } else if phrase(w, &[&["backup"], WITHHELD])
        || phrase(w, &[&["fed", "federal"], TAX, WITHHELD])
        || phrase(w, &[&["federal"], WITHHELD])
    {
        Some(IncomeKind::BackupWithholding)
    } else if phrase(w, &[&["state"], TAX, WITHHELD]) {
        Some(IncomeKind::StateWithholding(None))
    } else if nonresident {
        Some(IncomeKind::NonresidentWithholding)
    } else if phrase(w, &[TAX, WITHHELD]) {
        Some(IncomeKind::Unclassified(format!(
            "`{wording}`: a tax withheld whose kind (foreign, federal backup, state or \
             nonresident) the wording does not state"
        )))
    } else {
        None
    }
}

/// The fifty states and the District of Columbia, by USPS code and name:
/// the words a row's wording can name a state by.
const US_STATES: &[(&str, &str)] = &[
    ("AL", "alabama"),
    ("AK", "alaska"),
    ("AZ", "arizona"),
    ("AR", "arkansas"),
    ("CA", "california"),
    ("CO", "colorado"),
    ("CT", "connecticut"),
    ("DE", "delaware"),
    ("DC", "district of columbia"),
    ("FL", "florida"),
    ("GA", "georgia"),
    ("HI", "hawaii"),
    ("ID", "idaho"),
    ("IL", "illinois"),
    ("IN", "indiana"),
    ("IA", "iowa"),
    ("KS", "kansas"),
    ("KY", "kentucky"),
    ("LA", "louisiana"),
    ("ME", "maine"),
    ("MD", "maryland"),
    ("MA", "massachusetts"),
    ("MI", "michigan"),
    ("MN", "minnesota"),
    ("MS", "mississippi"),
    ("MO", "missouri"),
    ("MT", "montana"),
    ("NE", "nebraska"),
    ("NV", "nevada"),
    ("NH", "new hampshire"),
    ("NJ", "new jersey"),
    ("NM", "new mexico"),
    ("NY", "new york"),
    ("NC", "north carolina"),
    ("ND", "north dakota"),
    ("OH", "ohio"),
    ("OK", "oklahoma"),
    ("OR", "oregon"),
    ("PA", "pennsylvania"),
    ("RI", "rhode island"),
    ("SC", "south carolina"),
    ("SD", "south dakota"),
    ("TN", "tennessee"),
    ("TX", "texas"),
    ("UT", "utah"),
    ("VT", "vermont"),
    ("VA", "virginia"),
    ("WA", "washington"),
    ("WV", "west virginia"),
    ("WI", "wisconsin"),
    ("WY", "wyoming"),
];

/// The state named by the words of `w` that start at `at` (`ends: false`)
/// or end at it (`ends: true`): a state's name, or its USPS code. The
/// longer name wins ("west virginia" over "virginia").
fn state_at(w: &[String], at: usize, ends: bool) -> Option<&'static str> {
    let run_is = |want: &[&str]| {
        let start = if ends {
            match (at + 1).checked_sub(want.len()) {
                Some(start) => start,
                None => return false,
            }
        } else {
            at
        };
        w.get(start..start + want.len())
            .is_some_and(|run| run.iter().zip(want).all(|(word, want)| word == want))
    };
    let mut by_length: Vec<&(&str, &str)> = US_STATES.iter().collect();
    by_length.sort_by_key(|(_, name)| std::cmp::Reverse(name.split(' ').count()));
    by_length
        .into_iter()
        .find(|(code, name)| {
            let name: Vec<&str> = name.split(' ').collect();
            run_is(&name) || run_is(&[code.to_ascii_lowercase().as_str()])
        })
        .map(|(code, _)| *code)
}

/// The state a state-tax-withheld row names: the one USPS code or state
/// name directly before its "state tax" phrase ("MA STATE TAX W/H",
/// "MASSACHUSETTS STATE TAX WITHHELD") or directly after it ("STATE TAX
/// W/H MA"), in its description or its activity wording (etrd's). The
/// payer's statement carries the state beside the tax (1099-DIV box 14,
/// 1099-INT box 15, 1099-R box 15); a feed carries it, if at all, only in
/// these words. The security the tax was withheld on is no part of it: its
/// name (`security_description`) and its symbol are taken out first, so a
/// Massachusetts muni fund, or a ticker that spells a state's code, never
/// reads as the state. `None` when no wording names a state there, or two
/// name different ones: whose payment it is is never guessed.
pub fn named_state(row: &Value) -> Option<String> {
    let security = str_of(row, "security_description").map(str::to_lowercase);
    let legs = row
        .get("items")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .map(|leg| str_of(leg, "symbol"));
    let symbols: Vec<String> = std::iter::once(str_of(row, "symbol"))
        .chain(legs)
        .flatten()
        .map(str::to_lowercase)
        .collect();
    let mut named: Vec<&'static str> = Vec::new();
    for text in [str_of(row, "description"), str_of(row, "activity_type")]
        .into_iter()
        .flatten()
    {
        let mut text = text.to_lowercase();
        if let Some(security) = security.as_deref() {
            text = text.replace(security, " ");
        }
        let mut w: Vec<String> = words(&text)
            .into_iter()
            .filter(|word| !symbols.contains(word))
            .collect();
        // "W/H" reads as the words "w" and "h": one word, as the phrase
        // reader joins it.
        let mut i = 0;
        while i + 1 < w.len() {
            if w[i] == "w" && w[i + 1] == "h" {
                w[i] = "wh".into();
                w.remove(i + 1);
            }
            i += 1;
        }
        for at in (0..w.len()).filter(|&i| w[i] == "state") {
            let mut end = at + 1;
            while w
                .get(end)
                .is_some_and(|x| TAX.contains(&x.as_str()) || WITHHELD.contains(&x.as_str()))
            {
                end += 1;
            }
            if end == at + 1 {
                continue;
            }
            let before = at.checked_sub(1).and_then(|b| state_at(&w, b, true));
            named.extend(before.into_iter().chain(state_at(&w, end, false)));
        }
    }
    named.sort_unstable();
    named.dedup();
    match named.as_slice() {
        [one] => Some((*one).to_string()),
        _ => None,
    }
}

/// A row classed by the words of its description, Schwab's only signal:
/// Schwab abbreviates ("BANK INT 010126-013126", "CASH DIV"), so whole
/// words are matched. A row described by a security's name ("EXAMPLE
/// SHORT MATURITY ACTIVE EXCHANGE-TRADED FUND") is that security's
/// distribution — 1099-DIV territory, an ordinary
/// dividend under the summation's all-ordinary reading — recognized by
/// fund-name words (fund, etf, trust). A description matching both classes,
/// or neither, is unclassified (fail closed), never first-match-wins.
///
/// Schwab files fund distributions under `DIVIDEND_OR_INTEREST` too. A
/// description that names one as a phrase ("LONG TERM CAP GAIN", "RETURN
/// OF CAPITAL") reads as that distribution, and a capital gain without its
/// term beside it refuses. Tax-exempt interest needs the phrase "EXEMPT
/// INT" and no dividend-class word: a fund's name with "tax-exempt" in it
/// says nothing about which box its distribution lands in, so it stays a
/// dividend or interest, or refuses when it reads as both. Tax withheld
/// reads by its phrase ([`withholding_by_words`]) before the class words,
/// so a "FOREIGN TAX PAID SAMPLE INTL ETF" row is the tax, not a dividend.
pub fn income_by_description(row: &Value) -> IncomeKind {
    let description = str_of(row, "description").unwrap_or_default();
    let w = words(description);
    if let Some(kind) = distribution_by_words(&w, description) {
        return kind;
    }
    if let Some(kind) = withholding_by_words(&w, description) {
        return kind;
    }
    let has = |wanted: &[&str]| w.iter().any(|t| wanted.contains(&t.as_str()));
    let is_div = has(DIVIDEND) || has(&["fund", "etf", "trust"]);
    let is_int = has(INTEREST);
    let is_exempt = phrase(&w, &[&["exempt"], INTEREST]);
    match (is_div, is_int) {
        (true, false) => IncomeKind::Dividend,
        (false, true) if is_exempt => IncomeKind::TaxExemptInterest,
        (false, true) => IncomeKind::Interest,
        _ => IncomeKind::Unclassified(description.to_string()),
    }
}

/// An etrd row, classed by E*TRADE's own wording (`activity_type`:
/// "Dividend", "Qualified Dividend", "Interest Income", …). E*TRADE
/// publishes no table of its wordings (etrade-cli docs/api.md §3.4), and
/// etrd files a capital-gain distribution under `income_kind: dividend`,
/// so the wording decides here. A capital-gain distribution reads by the
/// term stated beside it (long is box 2a, short is box 1a); one whose
/// wording states no term there refuses. A return of capital reads as
/// one; tax-exempt interest needs "EXEMPT" directly before an interest or
/// dividend word (an exempt-interest dividend is box 12 too), and a muni
/// word directly before one ("MUNI BOND INTEREST") with no exempt word
/// refuses, since a taxable muni exists. Each is a phrase, so a security's
/// name in the wording ("… TAX-EXEMPT BOND FUND", "… MUNICIPAL BOND FUND")
/// triggers none of them. Margin interest is an expense, not income, and
/// refuses; so does a wording that is neither a dividend nor interest, or
/// both. Tax withheld reads by its phrase ([`withholding_by_words`]): etrd
/// files a wording with "Dividend" or "Interest" in it under
/// `DIVIDEND_OR_INTEREST` ("Foreign Tax Paid On Dividend"), and any other
/// under `OTHER`, which the income read does not ask for. The class etrd
/// states (`income_kind`) must agree with the wording: a fund distribution
/// is etrd's `dividend`, tax-exempt interest and tax withheld either class.
/// A row with no wording is read by its description, as Schwab's are.
pub fn etrd_income(row: &Value) -> IncomeKind {
    let Some(wording) = str_of(row, "activity_type") else {
        return income_by_description(row);
    };
    let w = words(wording);
    let has = |wanted: &[&str]| w.iter().any(|t| wanted.contains(&t.as_str()));
    let is_div = has(DIVIDEND);
    let is_int = has(INTEREST);
    let income_word: Vec<&str> = INTEREST.iter().chain(DIVIDEND).copied().collect();
    let muni = ["muni", "municipal"];
    let read = if has(&["margin"]) {
        None
    } else if let Some(kind) = distribution_by_words(&w, wording) {
        Some(kind)
    } else if let Some(kind) = withholding_by_words(&w, wording) {
        Some(kind)
    } else if phrase(&w, &[&["exempt"], &income_word]) {
        Some(IncomeKind::TaxExemptInterest)
    } else if phrase(&w, &[&muni, &income_word])
        || phrase(&w, &[&muni, &["bond", "bonds"], &income_word])
    {
        // A municipal payment with no exempt word: a taxable muni pays
        // taxable interest, so the wording does not say which.
        None
    } else {
        match (is_div, is_int) {
            (true, false) => Some(IncomeKind::Dividend),
            (false, true) => Some(IncomeKind::Interest),
            _ => None,
        }
    };
    let stated = str_of(row, "income_kind");
    let agrees = |read: &IncomeKind| match stated {
        Some("dividend") => !matches!(read, IncomeKind::Interest),
        Some("interest") => matches!(
            read,
            IncomeKind::Interest
                | IncomeKind::TaxExemptInterest
                | IncomeKind::ForeignTax
                | IncomeKind::BackupWithholding
                | IncomeKind::StateWithholding(_)
                | IncomeKind::NonresidentWithholding
        ),
        _ => true,
    };
    match read {
        Some(IncomeKind::Unclassified(why)) => {
            IncomeKind::Unclassified(format!("etrd row worded {why}"))
        }
        Some(read) if !agrees(&read) => IncomeKind::Unclassified(format!(
            "etrd row worded `{wording}` but stated `{}`",
            stated.unwrap_or_default()
        )),
        Some(read) => read,
        None => IncomeKind::Unclassified(format!("etrd row worded `{wording}`")),
    }
}

/// A row classed by the word its CLI gives it (`activity_type`),
/// which must agree with the row's `type` when the row carries one
/// (fidelity-cli docs/api.md, "Types"): `dividend` and `interest` are
/// `DIVIDEND_OR_INTEREST`; `capital_gain_long` and `capital_gain_short` are
/// `CAPITAL_GAIN_DISTRIBUTION`; `tax_exempt_interest` and
/// `return_of_capital` have types of their own; `foreign_tax`,
/// `federal_withholding`, `state_withholding` and `nonresident_tax` are
/// `TAX_WITHHOLDING`. Any other word refuses.
fn income_by_activity(cli: &str, row: &Value) -> IncomeKind {
    let activity = str_of(row, "activity_type");
    let (kind, of_type) = match activity {
        Some("dividend") => (IncomeKind::Dividend, "DIVIDEND_OR_INTEREST"),
        Some("interest") => (IncomeKind::Interest, "DIVIDEND_OR_INTEREST"),
        Some("capital_gain_long") => (IncomeKind::CapitalGainLong, "CAPITAL_GAIN_DISTRIBUTION"),
        Some("capital_gain_short") => (IncomeKind::CapitalGainShort, "CAPITAL_GAIN_DISTRIBUTION"),
        Some("tax_exempt_interest") => (IncomeKind::TaxExemptInterest, "TAX_EXEMPT_INTEREST"),
        Some("return_of_capital") => (IncomeKind::ReturnOfCapital, "RETURN_OF_CAPITAL"),
        Some("foreign_tax") => (IncomeKind::ForeignTax, "TAX_WITHHOLDING"),
        Some("federal_withholding") => (IncomeKind::BackupWithholding, "TAX_WITHHOLDING"),
        Some("state_withholding") => (IncomeKind::StateWithholding(None), "TAX_WITHHOLDING"),
        Some("nonresident_tax") => (IncomeKind::NonresidentWithholding, "TAX_WITHHOLDING"),
        other => {
            return IncomeKind::Unclassified(format!(
                "{cli} row of activity `{}`",
                other.unwrap_or("none")
            ))
        }
    };
    match str_of(row, "type") {
        Some(t) if t != of_type => IncomeKind::Unclassified(format!(
            "{cli} row of type `{t}` with activity `{}`",
            activity.unwrap_or_default()
        )),
        _ => kind,
    }
}

/// A fid row ([`income_by_activity`]).
pub fn fid_income(row: &Value) -> IncomeKind {
    income_by_activity("fid", row)
}

/// A vgd row: vanguard-cli gives its income rows fidelity-cli's types and
/// activity words ([`income_by_activity`]). A capital gain whose wording
/// gives no term (`capital_gain`) refuses, never guessed long or short.
pub fn vgd_income(row: &Value) -> IncomeKind {
    income_by_activity("vgd", row)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn every_broker_on_the_profile_is_found_by_its_cli() {
        for cli in ["schw", "etrd", "fid", "vgd", "lnc", "fpp"] {
            assert_eq!(profile(cli).map(|b| b.cli), Some(cli));
        }
        assert!(profile("rhd").is_none(), "rhd has its own DTOs");
    }

    #[test]
    fn etrd_rows_are_classed_by_e_trade_wording() {
        let row = |wording: &str, kind: Option<&str>| {
            let mut r = json!({ "type": "DIVIDEND_OR_INTEREST", "activity_type": wording,
                                "description": "DUMMY CORP" });
            if let Some(k) = kind {
                r["income_kind"] = json!(k);
            }
            etrd_income(&r)
        };
        assert_eq!(
            row("Qualified Dividend", Some("dividend")),
            IncomeKind::Dividend
        );
        assert_eq!(row("Dividend Reinvestment", None), IncomeKind::Dividend);
        assert_eq!(
            row("Interest Income", Some("interest")),
            IncomeKind::Interest
        );
        // etrd files a capital-gain distribution under dividend: the
        // wording's term decides the box, and no term refuses.
        assert_eq!(
            row("Long Term Cap Gain", Some("dividend")),
            IncomeKind::CapitalGainLong
        );
        assert_eq!(
            row("ST Capital Gain Distribution", Some("dividend")),
            IncomeKind::CapitalGainShort
        );
        assert!(matches!(
            row("Capital Gain", Some("dividend")),
            IncomeKind::Unclassified(e) if e.contains("term")
        ));
        assert_eq!(row("Return Of Capital", None), IncomeKind::ReturnOfCapital);
        assert_eq!(
            row("Tax Exempt Interest", Some("interest")),
            IncomeKind::TaxExemptInterest
        );
        assert_eq!(
            row("Tax-Exempt Dividend", Some("dividend")),
            IncomeKind::TaxExemptInterest
        );
        // Margin interest is an expense, and a muni payment with no exempt
        // word may be a taxable muni's.
        for wording in [
            "Margin Interest",
            "Muni Bond Interest",
            "Municipal Interest",
        ] {
            assert!(matches!(
                row(wording, Some("interest")),
                IncomeKind::Unclassified(_)
            ));
        }
        // A security's name in the wording states no term, no return of
        // capital, no exempt interest and no muni payment.
        for (name_only, stated) in [
            ("Sample Short Term Bond Fund Cap Gain", "dividend"),
            ("Sample Long-Term Treasury ETF Cap Gain", "dividend"),
        ] {
            assert!(
                matches!(row(name_only, Some(stated)), IncomeKind::Unclassified(ref e) if e.contains("term")),
                "{name_only}"
            );
        }
        assert_eq!(
            row("Sample Fund ST Cap Gain Dist", Some("dividend")),
            IncomeKind::CapitalGainShort
        );
        assert_eq!(row("LT Cap Gain", None), IncomeKind::CapitalGainLong);
        for name_only in [
            "Dividend Sample Total Return Capital Fund",
            "Dividend Sample Tax-Exempt Bond Fund",
            "Dividend Sample Municipal Bond Fund",
        ] {
            assert_eq!(
                row(name_only, Some("dividend")),
                IncomeKind::Dividend,
                "{name_only}"
            );
        }
        assert_eq!(
            row("Interest Sample Tax-Exempt Reserves", Some("interest")),
            IncomeKind::Interest
        );
        // The stated class must agree with the wording.
        assert!(matches!(
            row("Dividend", Some("interest")),
            IncomeKind::Unclassified(_)
        ));
        assert!(matches!(
            row("Long Term Cap Gain", Some("interest")),
            IncomeKind::Unclassified(_)
        ));
        // No wording: the description decides, as Schwab's does.
        let bare = json!({ "type": "DIVIDEND_OR_INTEREST",
                           "description": "DUMMY CORP QUALIFIED DIVIDEND" });
        assert_eq!(etrd_income(&bare), IncomeKind::Dividend);
    }

    #[test]
    fn fid_rows_are_classed_by_their_activity() {
        let row = |activity: &str| fid_income(&json!({ "activity_type": activity }));
        assert_eq!(row("dividend"), IncomeKind::Dividend);
        assert_eq!(row("interest"), IncomeKind::Interest);
        assert!(matches!(row("reinvestment"), IncomeKind::Unclassified(_)));
        assert!(matches!(
            fid_income(&json!({})),
            IncomeKind::Unclassified(_)
        ));
        // fid's own distribution types, each under the type it belongs to.
        let typed =
            |t: &str, activity: &str| fid_income(&json!({ "type": t, "activity_type": activity }));
        for (t, activity, kind) in [
            ("DIVIDEND_OR_INTEREST", "dividend", IncomeKind::Dividend),
            (
                "CAPITAL_GAIN_DISTRIBUTION",
                "capital_gain_long",
                IncomeKind::CapitalGainLong,
            ),
            (
                "CAPITAL_GAIN_DISTRIBUTION",
                "capital_gain_short",
                IncomeKind::CapitalGainShort,
            ),
            (
                "TAX_EXEMPT_INTEREST",
                "tax_exempt_interest",
                IncomeKind::TaxExemptInterest,
            ),
            (
                "RETURN_OF_CAPITAL",
                "return_of_capital",
                IncomeKind::ReturnOfCapital,
            ),
        ] {
            assert_eq!(typed(t, activity), kind, "{t} {activity}");
        }
        // An activity under another type's name refuses.
        assert!(matches!(
            typed("DIVIDEND_OR_INTEREST", "capital_gain_long"),
            IncomeKind::Unclassified(e) if e.contains("DIVIDEND_OR_INTEREST")
        ));
    }

    /// Schwab's description reading names a distribution only by its phrase;
    /// a fund's name keeps reading as its dividend.
    #[test]
    fn schw_descriptions_name_fund_distributions_by_phrase() {
        let read = |d: &str| income_by_description(&json!({ "description": d }));
        assert_eq!(read("LONG TERM CAP GAIN"), IncomeKind::CapitalGainLong);
        assert_eq!(
            read("SAMPLE FUND ST CAP GAIN DIST"),
            IncomeKind::CapitalGainShort
        );
        assert!(matches!(
            read("SAMPLE FUND CAP GAIN"),
            IncomeKind::Unclassified(_)
        ));
        assert_eq!(
            read("RETURN OF CAPITAL SAMPLE TRUST"),
            IncomeKind::ReturnOfCapital
        );
        assert_eq!(read("MUNI EXEMPT INT"), IncomeKind::TaxExemptInterest);
        // A fund name with "tax-exempt" in it is that fund's dividend; with
        // an interest word as well it reads as both classes and refuses.
        assert_eq!(read("SAMPLE TAX-EXEMPT BOND ETF"), IncomeKind::Dividend);
        assert!(matches!(
            read("SAMPLE TAX-EXEMPT INTEREST FUND"),
            IncomeKind::Unclassified(_)
        ));
        // Capital and gain apart are a name, not the phrase.
        assert_eq!(
            read("SAMPLE CAPITAL APPRECIATION GAIN FUND"),
            IncomeKind::Dividend
        );
        // The term is read beside the phrase, never from the fund's name.
        assert_eq!(read("LT CAP GAIN"), IncomeKind::CapitalGainLong);
        assert_eq!(read("CAP GAIN DIST LT"), IncomeKind::CapitalGainLong);
        assert_eq!(
            read("SAMPLE TREASURY FUND CAPITAL GAIN SHORT TERM"),
            IncomeKind::CapitalGainShort
        );
        assert_eq!(
            read("LT CAP GAIN SAMPLE CAPITAL GAINS FUND"),
            IncomeKind::CapitalGainLong
        );
        for name_only in [
            "SAMPLE SHORT TERM BOND FUND CAP GAIN",
            "SAMPLE LONG-TERM TREASURY ETF CAP GAIN",
            "CAP GAIN SAMPLE SHORT TERM BOND FUND",
            "CAP GAIN DIST SAMPLE LT TREASURY ETF",
        ] {
            assert!(
                matches!(read(name_only), IncomeKind::Unclassified(ref e) if e.contains("term")),
                "{name_only}"
            );
        }
        // A term stated both ways beside the phrase refuses.
        assert!(matches!(
            read("LT CAP GAIN ST"),
            IncomeKind::Unclassified(_)
        ));
        // Return of capital needs its "of"; "tax-exempt" in a name is no
        // "EXEMPT INT".
        assert_eq!(
            read("SAMPLE TOTAL RETURN CAPITAL FUND"),
            IncomeKind::Dividend
        );
        assert_eq!(read("SAMPLE TAX-EXEMPT RESERVES INT"), IncomeKind::Interest);
        // The shapes read before distributions were classed are unchanged.
        assert_eq!(read("CASH DIVIDEND"), IncomeKind::Dividend);
        assert_eq!(read("BANK INT 010126-013126"), IncomeKind::Interest);
    }

    /// A 529 plan's CLI has no income feed and keeps every transaction row;
    /// every other broker reads its income and its `TRADE` rows (fid its
    /// `RECEIVE_AND_DELIVER` ones too).
    #[test]
    fn the_529_plan_reads_no_income_and_every_transaction() {
        assert!(FPP.income_feed.types().is_empty());
        assert_eq!(FPP.transactions, TransactionFeed::Every);
        assert!(matches!(
            (FPP.income)(&json!({})),
            IncomeKind::Unclassified(_)
        ));
        for b in [&SCHW, &ETRD, &FID, &VGD] {
            // fid's trades come with its deliveries: expiries, exercises,
            // assignments and splits.
            let want = if b.cli == "fid" {
                TransactionFeed::TradesAndDeliveries
            } else {
                TransactionFeed::Trades
            };
            assert_eq!(b.transactions, want, "{}", b.cli);
            assert!(!b.income_feed.types().is_empty(), "{}", b.cli);
        }
    }

    /// lnc reads no income and only `TRADE` rows; its plans stamp as
    /// retirement and are not IRAs, its IRAs are, and a row it could not
    /// tell is not counted as the household's taxable account.
    #[test]
    fn lnc_reads_plans_as_retirement_with_no_income() {
        assert!(LNC.income_feed.types().is_empty());
        assert_eq!(LNC.transactions, TransactionFeed::Trades);
        match (LNC.income)(&json!({})) {
            IncomeKind::Unclassified(why) => assert!(why.contains("retirement plan"), "{why}"),
            other => panic!("{other:?}"),
        }
        assert_eq!(
            ira_positions::fid_ira("EMPLOYER_PLAN"),
            Some(ira_positions::IraClass::NotIra)
        );
        assert_eq!(
            ira_positions::fid_ira("ROTH_IRA"),
            Some(ira_positions::IraClass::Roth)
        );
        let plan = json!({ "registration": "EMPLOYER_PLAN", "is_retirement": true });
        assert_eq!((stamps::LNC.tax)(&plan), (stamps::FID.tax)(&plan));
        let odd = json!({ "registration": "INDIVIDUAL", "is_retirement": false });
        assert_ne!((stamps::LNC.tax)(&odd), (stamps::FID.tax)(&odd));
    }

    /// vgd's income rows read by fid's words, named as vgd's; a capital
    /// gain with no term refuses; its stamp is fid's.
    #[test]
    fn vgd_reads_as_fid_does() {
        let row = |t: &str, a: &str| json!({ "type": t, "activity_type": a });
        assert!(matches!(
            vgd_income(&row("CAPITAL_GAIN_DISTRIBUTION", "capital_gain_long")),
            IncomeKind::CapitalGainLong
        ));
        assert!(matches!(
            vgd_income(&row("DIVIDEND_OR_INTEREST", "dividend")),
            IncomeKind::Dividend
        ));
        match vgd_income(&row("CAPITAL_GAIN_DISTRIBUTION", "capital_gain")) {
            IncomeKind::Unclassified(why) => assert!(why.starts_with("vgd row"), "{why}"),
            other => panic!("{other:?}"),
        }
        assert_eq!(
            ira_positions::fid_ira("EMPLOYER_PLAN"),
            Some(ira_positions::IraClass::NotIra)
        );
        let plan = json!({ "registration": "EMPLOYER_PLAN", "is_retirement": true });
        assert_eq!((stamps::VGD.tax)(&plan), (stamps::FID.tax)(&plan));
        let taxable = json!({ "registration": "INDIVIDUAL", "is_retirement": false });
        assert_eq!((stamps::VGD.tax)(&taxable), (stamps::FID.tax)(&taxable));
    }

    #[test]
    fn only_fid_and_vgd_ask_for_their_distribution_types() {
        assert_eq!(SCHW.income_feed.types(), ["DIVIDEND_OR_INTEREST"]);
        assert_eq!(ETRD.income_feed.types(), ["DIVIDEND_OR_INTEREST"]);
        assert_eq!(VGD.income_feed.types(), FID.income_feed.types());
        assert_eq!(
            FID.income_feed.types(),
            [
                "DIVIDEND_OR_INTEREST",
                "CAPITAL_GAIN_DISTRIBUTION",
                "TAX_EXEMPT_INTEREST",
                "RETURN_OF_CAPITAL",
                "TAX_WITHHOLDING"
            ]
        );
    }

    /// fid's `TAX_WITHHOLDING` activities, each its own kind under that type
    /// only.
    #[test]
    fn fid_tax_withholding_activities_are_their_own_kinds() {
        let typed =
            |t: &str, activity: &str| fid_income(&json!({ "type": t, "activity_type": activity }));
        for (activity, kind) in [
            ("foreign_tax", IncomeKind::ForeignTax),
            ("federal_withholding", IncomeKind::BackupWithholding),
            ("state_withholding", IncomeKind::StateWithholding(None)),
            ("nonresident_tax", IncomeKind::NonresidentWithholding),
        ] {
            assert!(kind.is_tax_withheld());
            assert_eq!(typed("TAX_WITHHOLDING", activity), kind, "{activity}");
            assert!(matches!(
                typed("DIVIDEND_OR_INTEREST", activity),
                IncomeKind::Unclassified(_)
            ));
        }
        assert!(!IncomeKind::Dividend.is_tax_withheld());
    }

    /// Tax withheld read by its phrase, on Schwab's descriptions and
    /// E*TRADE's wording: a fund's name with "tax" in it names none, and a
    /// tax withheld of no stated kind refuses.
    #[test]
    fn tax_withheld_is_read_by_its_phrase() {
        let read = |d: &str| income_by_description(&json!({ "description": d }));
        for (description, kind) in [
            ("FOREIGN TAX PAID SAMPLE INTL ETF", IncomeKind::ForeignTax),
            ("FOREIGN TAX WITHHELD", IncomeKind::ForeignTax),
            ("BACKUP WITHHOLDING", IncomeKind::BackupWithholding),
            ("FED TAX W/H SAMPLE CORP", IncomeKind::BackupWithholding),
            ("FEDERAL TAX WITHHELD", IncomeKind::BackupWithholding),
            ("STATE TAX W/H", IncomeKind::StateWithholding(None)),
            ("NRA TAX ADJ", IncomeKind::NonresidentWithholding),
            ("NON-RESIDENT TAX", IncomeKind::NonresidentWithholding),
        ] {
            assert_eq!(read(description), kind, "{description}");
        }
        assert!(matches!(
            read("TAX WITHHELD"),
            IncomeKind::Unclassified(e) if e.contains("does not state")
        ));
        for name_only in [
            "SAMPLE TAX MANAGED FUND",
            "SAMPLE FOREIGN TAX-ADVANTAGED FUND",
            "SAMPLE TAX-EXEMPT BOND ETF",
        ] {
            assert_eq!(read(name_only), IncomeKind::Dividend, "{name_only}");
        }

        let etrd = |wording: &str, kind: &str| {
            etrd_income(
                &json!({ "type": "DIVIDEND_OR_INTEREST", "activity_type": wording,
                                 "income_kind": kind, "description": "DUMMY CORP" }),
            )
        };
        assert_eq!(
            etrd("Foreign Tax Paid On Dividend", "dividend"),
            IncomeKind::ForeignTax
        );
        assert_eq!(
            etrd("Backup Withholding On Interest", "interest"),
            IncomeKind::BackupWithholding
        );
    }

    /// The state a state-tax row names, read beside its phrase: before it or
    /// after it, by code or by name, never from the security's name or
    /// symbol, and never when the wording names none or two.
    #[test]
    fn a_state_tax_row_names_its_state_beside_the_phrase() {
        let state = |row: Value| named_state(&row);
        for (description, want) in [
            ("STATE TAX W/H MA", Some("MA")),
            ("MA STATE TAX W/H", Some("MA")),
            ("STATE TAX WITHHELD - MASSACHUSETTS", Some("MA")),
            ("NEW YORK STATE TAX WITHHELD", Some("NY")),
            ("WEST VIRGINIA STATE TAX W/H", Some("WV")),
            ("STATE TAX W/H (Cash)", None),
            ("STATE TAX W/H", None),
            ("STATE TAX W/H MA NY", Some("MA")),
            ("NY STATE TAX W/H MA", None),
            ("MASSACHUSETTS MUNI FUND DIVIDEND", None),
        ] {
            assert_eq!(
                state(json!({ "description": description })).as_deref(),
                want,
                "{description}"
            );
        }
        // fid's shape: the security's name and its symbol are taken out, so
        // neither reads as the state; the state beside the phrase still does.
        let fid = |description: &str, security: &str, symbol: &str| {
            state(
                json!({ "description": description, "security_description": security,
                          "symbol": symbol, "activity_type": "state_withholding",
                          "items": [{ "symbol": symbol }] }),
            )
        };
        assert_eq!(
            fid(
                "STATE TAX W/H MASSACHUSETTS MUNI FUND (EXMAX) (Cash)",
                "MASSACHUSETTS MUNI FUND",
                "EXMAX"
            ),
            None
        );
        assert_eq!(
            fid(
                "STATE TAX W/H SAMPLE CARD CO (MA) (Cash)",
                "SAMPLE CARD CO",
                "MA"
            ),
            None,
            "a ticker that spells a code"
        );
        assert_eq!(
            fid(
                "STATE TAX W/H MA EXAMPLE INTERNATIONAL ETF (EXINT) (Cash)",
                "EXAMPLE INTERNATIONAL ETF",
                "EXINT"
            )
            .as_deref(),
            Some("MA")
        );
        // etrd's wording is read too.
        assert_eq!(
            state(json!({ "activity_type": "MA State Tax Withholding",
                          "description": "DUMMY CORP" }))
            .as_deref(),
            Some("MA")
        );
    }
}
