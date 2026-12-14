//! The household **burn rate**: classify settled bank transactions and
//! average the complete calendar months they cover. Pure and offline-tested
//! (the engine house rule) — it never sees a provider payload; the capture
//! layer (`crate::spending`) lifts each stored capture into typed
//! [`ProviderTxns`] first.
//!
//! **What is not spending.** Money in (pay, refunds, interest), transfers
//! between the household's own accounts (a savings vault, a brokerage or
//! robo deposit), income-tax payments (the tax-reserve rung owns those), and
//! credit-card payoffs (a payoff moves a balance; the card's purchases are
//! the spending, and a bank feed cannot see them — the payoff total is
//! reported beside the rate so the gap is visible, never silently dropped).
//!
//! **Classification policy lives in the data root.** Built-in rules know
//! only generic words (a tax agency's descriptor, "credit card", "vault",
//! "mortgage", "utility") and public institution names. The owner's own
//! payees are [`Rules`] (`spending/rules.json`), checked before the
//! built-ins. An outflow nothing matches is **unclassified** and counts
//! toward the essential rate — overstating a safety floor is the safer
//! error — and the largest unclassified descriptions are listed so a rule
//! can be written for them.

use std::collections::BTreeMap;

use serde::Deserialize;

use super::amount::Amount;
use super::savings::DerivedBurn;
use crate::core::time::{days_in_month, Ymd};

/// The rules file's schema.
pub const RULES_SCHEMA: &str = "tax-spending-rules/v1";
/// How many unclassified descriptions the summary lists.
const TOP_UNCLASSIFIED: usize = 10;

/// What a transaction is, for the burn rate.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Category {
    /// A month of essentials: housing, utilities, insurance, food at home,
    /// loan payments, care.
    Essential,
    /// Spending that could stop in an emergency.
    Discretionary,
    /// Money moving between the household's own accounts (a vault, a
    /// brokerage or robo deposit) — not spending.
    OwnTransfer,
    /// An income-tax payment — not spending (the tax-reserve rung owns it).
    TaxPayment,
    /// A credit-card payoff — not spending (the card's purchases are).
    CardPayoff,
    /// Money in — never spending. Not a rule target.
    #[serde(skip)]
    Inflow,
    /// An outflow no rule matched — counted as essential.
    #[serde(skip)]
    Unclassified,
}

impl Category {
    pub fn id(self) -> &'static str {
        match self {
            Category::Essential => "essential",
            Category::Discretionary => "discretionary",
            Category::OwnTransfer => "own_transfer",
            Category::TaxPayment => "tax_payment",
            Category::CardPayoff => "card_payoff",
            Category::Inflow => "inflow",
            Category::Unclassified => "unclassified",
        }
    }
}

/// One owner rule: a case-insensitive substring of the description or
/// merchant, and the category it means.
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Rule {
    #[serde(rename = "match")]
    pub pattern: String,
    pub category: Category,
}

/// The owner's ordered rules (`spending/rules.json`); first match wins.
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Rules {
    pub schema: String,
    #[serde(default)]
    pub rules: Vec<Rule>,
}

impl Rules {
    /// Parse a rules file, refusing a wrong schema or an empty pattern.
    pub fn parse(text: &str) -> Result<Rules, String> {
        let rules: Rules =
            serde_json::from_str(text).map_err(|e| format!("not a spending rules file: {e}"))?;
        if rules.schema != RULES_SCHEMA {
            return Err(format!("schema `{}` is not `{RULES_SCHEMA}`", rules.schema));
        }
        if let Some(i) = rules.rules.iter().position(|r| r.pattern.trim().is_empty()) {
            return Err(format!("rule {i} has an empty `match`"));
        }
        Ok(rules)
    }

    fn matching(&self, hay: &str) -> Option<Category> {
        self.rules
            .iter()
            .find(|r| hay.contains(&r.pattern.to_lowercase()))
            .map(|r| r.category)
    }
}

/// Built-in words, checked after the owner's rules, in this order (a tax
/// agency's descriptor before anything else; a card payoff before the
/// word "payment" could mean a bill). Generic words and public institution
/// names only — never a household's own payee.
const BUILT_INS: &[(Category, &[&str])] = &[
    (
        Category::TaxPayment,
        &[
            "irs ",
            "usataxpymt",
            "us treasury tax",
            "eftps",
            "dept of revenue",
            "department of revenue",
        ],
    ),
    (
        Category::CardPayoff,
        &[
            "credit card",
            "credit crd",
            "card payment",
            "card pmt",
            "crcardpmt",
            "cardmember",
            "amex epayment",
            "american express",
            "discover e-payment",
            "capital one",
            "applecard",
            "barclaycard",
        ],
    ),
    (
        Category::OwnTransfer,
        &[
            "vault",
            "to savings",
            "from savings",
            "to checking",
            "from checking",
            "roundup",
            "round up",
            "robinhood",
            "schwab",
            "wealthfront",
            "betterment",
            "m1 finance",
            "fidelity",
            "vanguard",
            "coinbase",
            "alpaca",
        ],
    ),
    (
        Category::Essential,
        &[
            "mortgage",
            "rent",
            "loan",
            "insurance",
            "utilit",
            "electric",
            "water",
            "sewer",
            "internet",
            "wireless",
            "grocer",
            "pharmacy",
            "hoa",
            "daycare",
            "childcare",
            "medical",
            "dental",
            "tuition",
        ],
    ),
];

/// One settled row, typed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Txn {
    /// The feed's row id, when it carries one (deduction review keys on it).
    pub id: Option<String>,
    pub date: Option<String>,
    /// Signed: negative is money out.
    pub amount: Amount,
    pub description: String,
    pub merchant: Option<String>,
}

impl Txn {
    /// The text the classifiers match: description and merchant, lowercased
    /// and padded so a word-boundary pattern (`irs `) matches at the end
    /// too. Shared with deduction detection, so a rule matches the same way
    /// in `spending/rules.json` and `deductions/rules.json`.
    pub fn haystack(&self) -> String {
        format!(
            " {} {} ",
            self.description,
            self.merchant.as_deref().unwrap_or_default()
        )
        .to_lowercase()
    }
}

/// One provider's settled rows with the span its capture covers.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProviderTxns {
    pub provider: String,
    /// The capture window's first day.
    pub since: Ymd,
    /// The capture date.
    pub as_of: Ymd,
    pub rows: Vec<Txn>,
}

/// Classify one row: money in is an inflow; an outflow takes the owner's
/// first matching rule, else the first built-in, else unclassified.
pub fn classify(tx: &Txn, rules: &Rules) -> Category {
    if !tx.amount.is_negative() {
        return Category::Inflow;
    }
    let hay = tx.haystack();
    if let Some(c) = rules.matching(&hay) {
        return c;
    }
    for (category, words) in BUILT_INS {
        if words.iter().any(|w| matches_word(&hay, w)) {
            return *category;
        }
    }
    Category::Unclassified
}

/// A built-in word matches at a word start (a leading space or punctuation
/// in the padded haystack), so `rent` never claims "current".
pub fn matches_word(hay: &str, word: &str) -> bool {
    hay.match_indices(word).any(|(i, _)| {
        hay[..i]
            .chars()
            .next_back()
            .is_none_or(|c| !c.is_ascii_alphanumeric())
    })
}

/// The burn-rate analysis over every capture: the rate itself plus the
/// per-category totals and what could not be placed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Spending {
    /// `None` when no complete month falls inside every capture's window.
    pub burn: Option<DerivedBurn>,
    /// Window totals per category (outflows as positive magnitudes; inflows
    /// as received).
    pub totals: BTreeMap<Category, Amount>,
    /// Settled rows with no readable date — outside every window, counted.
    pub undated: usize,
    /// The largest unclassified descriptions in the window, with totals —
    /// what a rule in `spending/rules.json` would classify.
    pub unclassified_top: Vec<(String, Amount)>,
}

/// Round-half-up `total / months`, in cents.
fn per_month(total: Amount, months: i64) -> Amount {
    Amount::from_cents((total.cents() + months / 2) / months)
}

/// Derive the burn rate. The averaged window is the complete calendar
/// months that EVERY capture covers: from the latest window start through
/// the month before the OLDEST capture's `as_of` — so no provider's missing
/// month reads as zero spending.
pub fn analyze(captures: &[ProviderTxns], rules: &Rules) -> Spending {
    let (Some(start), Some(end)) = (
        captures.iter().map(|c| c.since).max(),
        captures.iter().map(|c| c.as_of).min(),
    ) else {
        return Spending {
            burn: None,
            totals: BTreeMap::new(),
            undated: 0,
            unclassified_top: Vec::new(),
        };
    };
    // First complete month: the window start's month when it starts on the
    // 1st, else the next one. Last: the month before the oldest as_of.
    let first = if start.day == 1 {
        start
    } else {
        Ymd {
            day: 1,
            ..start.add_months(1)
        }
    };
    let last = Ymd {
        day: 1,
        ..end.add_months(-1)
    };
    let months = i64::from(first.months_until(last)) + 1;
    let from = first.iso();
    let to = Ymd {
        day: days_in_month(last.year, last.month),
        ..last
    }
    .iso();

    let rows = captures.iter().flat_map(|c| c.rows.iter());
    let mut totals: BTreeMap<Category, Amount> = BTreeMap::new();
    let mut unclassified: BTreeMap<String, Amount> = BTreeMap::new();
    let mut undated = 0usize;
    for tx in rows {
        let Some(date) = tx.date.as_deref() else {
            undated += 1;
            continue;
        };
        if months < 1 || date < from.as_str() || date > to.as_str() {
            continue;
        }
        let category = classify(tx, rules);
        *totals.entry(category).or_default() += tx.amount.abs();
        if category == Category::Unclassified {
            *unclassified.entry(tx.description.clone()).or_default() += tx.amount.abs();
        }
    }
    let mut unclassified_top: Vec<(String, Amount)> = unclassified.into_iter().collect();
    unclassified_top.sort_by(|a, b| b.1.cmp(&a.1).then(a.0.cmp(&b.0)));
    unclassified_top.truncate(TOP_UNCLASSIFIED);

    let total = |c: Category| totals.get(&c).copied().unwrap_or_default();
    let burn = (months >= 1).then(|| {
        let mut providers: Vec<String> = captures.iter().map(|c| c.provider.clone()).collect();
        providers.sort();
        providers.dedup();
        DerivedBurn {
            monthly_essential: per_month(
                total(Category::Essential) + total(Category::Unclassified),
                months,
            ),
            monthly_discretionary: per_month(total(Category::Discretionary), months),
            monthly_unclassified: per_month(total(Category::Unclassified), months),
            monthly_card_payoffs: per_month(total(Category::CardPayoff), months),
            months: months as u32,
            from,
            to,
            providers,
            as_of: end.iso(),
        }
    });
    Spending {
        burn,
        totals,
        undated,
        unclassified_top,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rules(json: &str) -> Rules {
        Rules::parse(json).unwrap()
    }

    fn tx(desc: &str, amount: &str) -> Txn {
        dated(desc, amount, Some("2026-08-01"))
    }

    fn dated(desc: &str, amount: &str, date: Option<&str>) -> Txn {
        Txn {
            id: None,
            date: date.map(str::to_string),
            amount: Amount::parse(amount).unwrap(),
            description: desc.into(),
            merchant: None,
        }
    }

    fn ymd(s: &str) -> Ymd {
        Ymd::parse(s).unwrap()
    }

    #[test]
    fn transfers_payoffs_and_tax_payments_are_not_spending() {
        let none = Rules::default();
        assert_eq!(
            classify(&tx("IRS USATAXPYMT", "-10"), &none),
            Category::TaxPayment
        );
        assert_eq!(
            classify(&tx("Sample Card CREDIT CARD PAYMENT", "-10"), &none),
            Category::CardPayoff
        );
        assert_eq!(
            classify(&tx("Transfer to Sample Vault", "-10"), &none),
            Category::OwnTransfer
        );
        assert_eq!(
            classify(&tx("Sample Payroll", "10"), &none),
            Category::Inflow
        );
        assert_eq!(
            classify(&tx("Sample Mortgage Servicer", "-10"), &none),
            Category::Essential
        );
        assert_eq!(
            classify(&tx("Sample Hardware Store", "-10"), &none),
            Category::Unclassified
        );
    }

    #[test]
    fn a_built_in_word_needs_a_word_start() {
        let none = Rules::default();
        // "rent" inside "current" is not rent.
        assert_eq!(
            classify(&tx("Sample Current Events", "-10"), &none),
            Category::Unclassified
        );
        assert_eq!(
            classify(&tx("Sample Rent Co", "-10"), &none),
            Category::Essential
        );
        // "irs" inside "first" is not the IRS.
        assert_eq!(
            classify(&tx("Sample First Aid", "-10"), &none),
            Category::Unclassified
        );
    }

    #[test]
    fn the_owners_rules_win_over_the_built_ins() {
        let r = rules(
            r#"{ "schema": "tax-spending-rules/v1", "rules": [
                { "match": "sample mortgage", "category": "discretionary" },
                { "match": "sample bistro", "category": "discretionary" } ] }"#,
        );
        assert_eq!(
            classify(&tx("Sample Mortgage Servicer", "-10"), &r),
            Category::Discretionary
        );
        // Money in stays money in, whatever a rule says.
        assert_eq!(
            classify(&tx("Sample Mortgage Refund", "10"), &r),
            Category::Inflow
        );
        // The merchant field is matched too.
        let mut t = tx("POS 0001", "-10");
        t.merchant = Some("Sample Bistro".into());
        assert_eq!(classify(&t, &r), Category::Discretionary);
    }

    #[test]
    fn a_rules_file_is_checked_on_read() {
        assert!(Rules::parse(r#"{ "schema": "other/v1" }"#).is_err());
        assert!(Rules::parse(
            r#"{ "schema": "tax-spending-rules/v1", "rules": [ { "match": " ", "category": "essential" } ] }"#
        )
        .is_err());
        // Inflow is not a rule target.
        assert!(Rules::parse(
            r#"{ "schema": "tax-spending-rules/v1", "rules": [ { "match": "x", "category": "inflow" } ] }"#
        )
        .is_err());
    }

    fn capture(since: &str, as_of: &str, rows: Vec<Txn>) -> ProviderTxns {
        ProviderTxns {
            provider: "sfi".into(),
            since: ymd(since),
            as_of: ymd(as_of),
            rows,
        }
    }

    #[test]
    fn the_rate_averages_complete_months_and_rounds_half_up() {
        // Jun–Aug (September partial): $100 + $100 + $0.02 essential over 3
        // months = $66.67 (half up); the Sep row and the undated row are not
        // placed.
        let rows = vec![
            dated("Sample Rent Co", "-100", Some("2026-06-10")),
            dated("Sample Rent Co", "-100", Some("2026-07-10")),
            dated("Sample Water", "-0.02", Some("2026-08-31")),
            dated("Sample Rent Co", "-100", Some("2026-09-02")),
            dated("Sample Rent Co", "-100", None),
        ];
        let s = analyze(
            &[capture("2026-06-01", "2026-09-15", rows)],
            &Rules::default(),
        );
        let b = s.burn.unwrap();
        assert_eq!(
            (b.months, b.from.as_str(), b.to.as_str()),
            (3, "2026-06-01", "2026-08-31")
        );
        assert_eq!(b.monthly_essential, Amount::parse("66.67").unwrap());
        assert_eq!(s.undated, 1);
    }

    #[test]
    fn the_window_is_what_every_capture_covers() {
        // One provider from Mar, one from Jun (mid-month → Jul): Jul–Aug.
        let a = capture("2026-03-01", "2026-09-15", vec![]);
        let mut b = capture("2026-06-15", "2026-10-02", vec![]);
        b.provider = "other".into();
        let burn = analyze(&[a, b], &Rules::default()).burn.unwrap();
        assert_eq!(
            (burn.months, burn.from.as_str(), burn.to.as_str()),
            (2, "2026-07-01", "2026-08-31")
        );
        assert_eq!(burn.as_of, "2026-09-15");
        assert_eq!(burn.providers, vec!["other".to_string(), "sfi".to_string()]);
    }

    #[test]
    fn no_complete_month_means_no_rate() {
        let s = analyze(
            &[capture("2026-09-01", "2026-09-15", vec![])],
            &Rules::default(),
        );
        assert!(s.burn.is_none());
        assert!(analyze(&[], &Rules::default()).burn.is_none());
    }
}
