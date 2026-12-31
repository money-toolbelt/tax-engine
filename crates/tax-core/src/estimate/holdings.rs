//! The **holdings analysis** — per-symbol positions joined with per-symbol
//! realized income: what each holding is worth and what it has actually paid
//! this year. The raw material of the after-tax-yield view (the fund
//! tax-character catalog and the next-dollar rates multiply on top of this).
//!
//! Pure join, no I/O and no provider payload shapes (the STORE layer —
//! `positions::per_symbol_rows` — types `position-list/v1` rows into
//! [`SymbolPosition`]s, and the income captures' readers produce the
//! `IncomeRow`s; this module decides what they mean).
//! The warnings contract applies: every hole is computed or NAMED —
//! a provider whose feed carries no per-symbol values, a dividend the feeds
//! couldn't attribute to a symbol, a symbol paying income with no open
//! position — none of them silently vanish into a clean-looking table.

use std::collections::{BTreeMap, BTreeSet};

use super::account_tax::{AccountTax, Treatment};
use super::amount::{Amount, Rate};
use super::investment_income::{set_aside_refused, sum, IncomeRow, InvestmentIncome};

/// The account-tax policy applied to a set of positions — the ONE partition
/// both the holdings join and the loss-harvest screen consume, so which
/// positions count as the household's taxable holdings cannot drift between
/// them. Each consumer words its own consequence for the set-aside kinds.
pub(in crate::estimate) struct AccountScreen<'a> {
    /// The household's taxable positions (stamped or assumed).
    pub taxable: Vec<&'a SymbolPosition>,
    /// Providers whose positions are taxable only by assumption (no stamp).
    pub assumed_taxable: BTreeSet<&'a str>,
    /// Retirement-account positions, counted per provider.
    pub sheltered: BTreeMap<&'a str, usize>,
    /// 529 education-account positions, counted per provider.
    pub education: BTreeMap<&'a str, usize>,
    /// Refused positions (not this household's, or unstamped), counted per
    /// (provider, reason).
    pub refused: BTreeMap<(&'a str, String), usize>,
}

/// Partition `positions` by [`AccountTax::treatment`].
pub(in crate::estimate) fn screen_accounts(positions: &[SymbolPosition]) -> AccountScreen<'_> {
    let mut screen = AccountScreen {
        taxable: Vec::new(),
        assumed_taxable: BTreeSet::new(),
        sheltered: BTreeMap::new(),
        education: BTreeMap::new(),
        refused: BTreeMap::new(),
    };
    for p in positions {
        match p.account.treatment() {
            Treatment::Taxable => screen.taxable.push(p),
            Treatment::AssumedTaxable => {
                screen.assumed_taxable.insert(p.provider.as_str());
                screen.taxable.push(p);
            }
            Treatment::Sheltered => *screen.sheltered.entry(p.provider.as_str()).or_default() += 1,
            Treatment::Education => *screen.education.entry(p.provider.as_str()).or_default() += 1,
            Treatment::Refuse(reason) => {
                *screen
                    .refused
                    .entry((p.provider.as_str(), reason.to_string()))
                    .or_default() += 1
            }
        }
    }
    screen
}

/// A slice of a provider's holdings the per-symbol feeds do not show, and
/// why — so every screen names the real cause and its remedy.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Uncovered {
    /// The provider publishes account totals only (no per-symbol feed).
    NoPerSymbolFeed(String),
    /// The capture skipped one of the provider's supplementary feeds
    /// because the installed CLI lacks the command (`feed` names the slice,
    /// e.g. `options`).
    FeedNotCaptured { provider: String, feed: String },
    /// The provider's newest capture was left out of the read (it does not
    /// parse, is under another snapshot version, or is another login's),
    /// why, and what to do about it.
    CaptureLeftOut {
        provider: String,
        why: String,
        remedy: String,
    },
}

impl Uncovered {
    pub fn provider(&self) -> &str {
        match self {
            Uncovered::NoPerSymbolFeed(p)
            | Uncovered::FeedNotCaptured { provider: p, .. }
            | Uncovered::CaptureLeftOut { provider: p, .. } => p,
        }
    }
}

/// The one sentence for feeds a capture skipped — the holdings join and the
/// harvest screen both voice it.
pub(in crate::estimate) fn not_captured_note(
    uncovered: &[Uncovered],
    consequence: &str,
) -> Option<String> {
    let named: Vec<String> = uncovered
        .iter()
        .filter_map(|u| match u {
            Uncovered::FeedNotCaptured { provider, feed } => Some(format!("{provider} {feed}")),
            Uncovered::NoPerSymbolFeed(_) | Uncovered::CaptureLeftOut { .. } => None,
        })
        .collect();
    (!named.is_empty()).then(|| {
        format!(
            "{} not captured — the installed CLI lacks the command; update it and re-run \
             `tax pull` ({consequence})",
            named.join(", ")
        )
    })
}

/// The one sentence for positions whose provider holds no cost basis — the
/// holdings join and the harvest screen both voice it.
pub(in crate::estimate) fn basis_unknown_note(provider: &str, count: usize) -> String {
    format!(
        "{count} position(s) from {provider} have no cost basis at the provider (shares \
         transferred in without one): their gain or loss is unknown, not zero, so they \
         carry no unrealized figure"
    )
}

/// The one sentence for providers whose feed is a stored snapshot dated
/// before the pull ([`SymbolPosition::as_of`]), each with its date.
pub(in crate::estimate) fn dated_feeds_note(
    dated: &BTreeMap<&str, String>,
    consequence: &str,
) -> Option<String> {
    (!dated.is_empty()).then(|| {
        let named: Vec<String> = dated
            .iter()
            .map(|(provider, day)| format!("{provider} as of {day}"))
            .collect();
        format!(
            "positions from {} are the snapshot that CLI serves, not a live read at the pull \
             — {consequence}",
            named.join(", ")
        )
    })
}

/// One provider's position in one symbol, already typed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SymbolPosition {
    pub provider: String,
    pub symbol: String,
    /// The provider's quantity string, signed by position: a short reads
    /// negative, including one the feed states by a separate side field
    /// (`positions::per_symbol_rows`). No math here; the store layer already
    /// folded it into `cost_basis`, so a short's derived basis is negative.
    pub quantity: Option<String>,
    /// Market value when the feed carries one (alp does; rhd's equity rows
    /// don't, its option lots do — valued at the mark).
    pub market_value: Option<Amount>,
    /// The provider's total cost basis, else quantity × its average price
    /// (an option's only from the total — see `positions::per_symbol_rows`).
    pub cost_basis: Option<Amount>,
    /// Unrealized gain (positive) or loss (negative): the provider's own
    /// figure, else market value − cost basis. `None` when neither exists.
    pub unrealized: Option<Amount>,
    /// `false` when the provider states it holds no cost basis for the
    /// position (etrd's `basis_known: false`: shares transferred in without
    /// one, which E*TRADE reports at zero cost). Such a position carries no
    /// basis and no unrealized figure, and the screens name it as of unknown
    /// basis — never a zero-cost gain.
    pub basis_known: bool,
    /// The position's tax lots, oldest first, when the feed publishes them
    /// (etrd's `lots`); empty otherwise.
    pub lots: Vec<TaxLot>,
    /// The day the provider's own feed is as of, when it dates itself: fid
    /// serves the Positions export `fid import` last read, which can be days
    /// older than the pull. `None` for a feed read live at the pull.
    pub as_of: Option<String>,
    /// The holding account's tax status: a stamping provider's rows are
    /// classified by [`super::account_tax::classify`]; a provider that
    /// publishes no account stamp is `Unreported`. [`analyze`] applies
    /// [`AccountTax::treatment`]: `Household` positions join; `Unreported`
    /// positions join as assumed-taxable and their provider is named in a
    /// note; retirement positions earn no taxable income and are counted in
    /// a note; `NotHousehold` and `Unstamped` positions are set aside, named
    /// with the policy's reason.
    pub account: AccountTax,
}

/// One tax lot of a position, as the provider publishes it: what selling
/// that lot alone (specific identification) would realize.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TaxLot {
    /// The acquisition date (ISO), which decides the holding period.
    pub acquired: Option<String>,
    /// The lot's remaining quantity, signed like the position.
    pub quantity: Option<String>,
    pub cost_basis: Option<Amount>,
    pub market_value: Option<Amount>,
    /// The provider's gain on the lot, else market value − cost basis.
    pub unrealized: Option<Amount>,
}

/// One symbol across every provider holding it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HoldingRow {
    pub symbol: String,
    pub providers: Vec<String>,
    /// Sum of the KNOWN market values. `None` when no contributing provider
    /// valued the position.
    pub market_value: Option<Amount>,
    /// True only when EVERY contributing position carried a value — a partial
    /// sum must not silently understate a holding.
    pub value_complete: bool,
    /// This year's dividends attributed to the symbol (from the income
    /// captures): 1099-DIV box 1a.
    pub ytd_dividends: Amount,
    /// This year's distributions attributed to the symbol: every cash
    /// distribution it paid, box 1a, 2a, 12 and 3
    /// ([`InvestmentIncome::distributions_by_symbol`]). Equal to
    /// `ytd_dividends` for a feed that files every distribution as a
    /// dividend.
    pub ytd_distributions: Amount,
    /// `ytd_distributions ÷ market_value` — the YTD realized yield (NOT
    /// annualized; it is what the position has actually paid so far this
    /// year against what it is worth now). Every distribution counts, as
    /// the fund catalog's character mix is a share of the whole
    /// distribution dollar; `ytd_dividends` (box 1a alone) is no longer the
    /// numerator, so a typed feed's yield does not reproduce from it. The
    /// DTO's `realized_yield` and `realized_yield_decimal` are this figure.
    /// Only when the value is complete and positive.
    pub realized_yield: Option<Rate>,
    /// Sum of the positions' cost bases — `None` unless EVERY contributing
    /// position carried one (a partial sum would understate the basis).
    pub cost_basis: Option<Amount>,
    /// Sum of the positions' unrealized gain/loss — `None` unless every
    /// contributing position carried one.
    pub unrealized: Option<Amount>,
    /// The oldest date a contributing provider's own feed is as of
    /// ([`SymbolPosition::as_of`]); `None` when every one was read live.
    pub as_of: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HoldingsAnalysis {
    /// Largest known value first, then income, then symbol.
    pub rows: Vec<HoldingRow>,
    /// Symbols that PAID a distribution this year but hold no open position
    /// — a closed position's trail, kept visible (its income still counts).
    pub income_only: Vec<IncomeOnly>,
    /// Sum of the known market values.
    pub total_value: Amount,
    /// Every dividend attributed to a symbol (rows + income_only).
    pub attributed_dividends: Amount,
    /// Every distribution attributed to a symbol (rows + income_only).
    pub attributed_distributions: Amount,
    /// Dividends the income feeds could not attribute to any symbol (a
    /// combined feed naming only the fund's description) — counted in the
    /// return's figure, named here so the per-symbol table never claims
    /// completeness it doesn't have.
    pub unattributed_dividends: Amount,
    /// The engine-owned caveats (uncovered providers, valueless feeds…).
    pub notes: Vec<String>,
}

/// A symbol that paid this year with no open position.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IncomeOnly {
    pub symbol: String,
    /// Box 1a.
    pub dividends: Amount,
    /// Every distribution: box 1a, 2a, 12 and 3.
    pub distributions: Amount,
}

/// Join positions with income. `uncovered` names providers that hold assets
/// but publish no per-symbol feed (their value exists only as account
/// totals) — the join can't see them, so the analysis says so. `capped`
/// names providers whose per-symbol feed was page-capped (`truncated`), so
/// some of their positions may be missing from the table.
///
/// The account policy's refused rows (a `NotHousehold` or `Unstamped`
/// account) are set aside here, positions and income alike, and named in a
/// note per (provider, reason) — the holdings view's consequence, where the
/// income fill's is to refuse. `Err` propagates the summation's
/// complete-or-refuse for everything else: holdings must not present a
/// per-symbol income table around unclassifiable rows.
pub fn analyze(
    positions: &[SymbolPosition],
    income: &[IncomeRow],
    uncovered: &[Uncovered],
    capped: &[String],
) -> Result<HoldingsAnalysis, Vec<String>> {
    let (income, refused_income) = set_aside_refused(income);
    let summed: InvestmentIncome = sum(&income)?;
    let mut excluded_income: std::collections::BTreeMap<(String, String), usize> =
        std::collections::BTreeMap::new();
    for (row, reason) in refused_income {
        *excluded_income
            .entry((row.provider, reason.to_string()))
            .or_default() += 1;
    }

    // symbol → row, folding multi-provider positions. The value-less set
    // collects the providers whose POSITIONS actually lacked a value — a
    // valued provider sharing a row with an unvalued one must not be named.
    let mut valueless: std::collections::BTreeSet<String> = std::collections::BTreeSet::new();
    let mut rows: Vec<HoldingRow> = Vec::new();
    // Only the household's own taxable positions join. A retirement
    // position's dividends are not in the taxable income the join divides
    // by (its yield would read as zero, and the after-tax layer would tax a
    // position that is not taxed); a non-household or unstamped position is
    // not this return's. Each kind is counted, per provider, for a note. A
    // position from a provider that does not stamp account status joins as
    // taxable, and the provider is named.
    let AccountScreen {
        taxable,
        assumed_taxable: unreported,
        sheltered,
        education,
        refused: excluded,
    } = screen_accounts(positions);
    // Per provider: the day its self-dated feed is as of, and how many of
    // its positions carry no basis it knows.
    let mut dated: BTreeMap<&str, String> = BTreeMap::new();
    let mut basis_unknown: BTreeMap<&str, usize> = BTreeMap::new();
    for p in taxable {
        let row = match rows.iter_mut().find(|r| r.symbol == p.symbol) {
            Some(r) => r,
            None => {
                rows.push(HoldingRow {
                    symbol: p.symbol.clone(),
                    providers: Vec::new(),
                    market_value: None,
                    value_complete: true,
                    ytd_dividends: Amount::ZERO,
                    ytd_distributions: Amount::ZERO,
                    realized_yield: None,
                    // Seeded at zero; one position without a figure poisons
                    // the sum to None (complete-or-absent, never partial).
                    cost_basis: Some(Amount::ZERO),
                    unrealized: Some(Amount::ZERO),
                    as_of: None,
                });
                rows.last_mut().expect("just pushed")
            }
        };
        if !row.providers.iter().any(|x| x == &p.provider) {
            row.providers.push(p.provider.clone());
        }
        if let Some(day) = &p.as_of {
            let oldest = dated
                .entry(p.provider.as_str())
                .or_insert_with(|| day.clone());
            if day < oldest {
                *oldest = day.clone();
            }
            if row.as_of.as_ref().is_none_or(|seen| day < seen) {
                row.as_of = Some(day.clone());
            }
        }
        if !p.basis_known {
            *basis_unknown.entry(p.provider.as_str()).or_default() += 1;
        }
        row.cost_basis = row.cost_basis.zip(p.cost_basis).map(|(a, b)| a + b);
        row.unrealized = row.unrealized.zip(p.unrealized).map(|(a, b)| a + b);
        match p.market_value {
            Some(v) => {
                row.market_value = Some(row.market_value.unwrap_or(Amount::ZERO) + v);
            }
            None => {
                row.value_complete = false;
                valueless.insert(p.provider.clone());
            }
        }
    }

    // Attach each symbol's distributions and the box 1a dividends among
    // them; leftovers become income-only rows. Every symbol with a dividend
    // has a distribution entry (the summation rolls a dividend into both).
    let dividends_of = |symbol: &str| {
        summed
            .dividends_by_symbol
            .iter()
            .find(|(s, _)| s == symbol)
            .map_or(Amount::ZERO, |(_, amount)| *amount)
    };
    let mut income_only: Vec<IncomeOnly> = Vec::new();
    let attributed: Amount = summed.dividends_by_symbol.iter().map(|(_, a)| *a).sum();
    let mut attributed_distributions = Amount::ZERO;
    for (symbol, distributions) in &summed.distributions_by_symbol {
        attributed_distributions += *distributions;
        let dividends = dividends_of(symbol);
        match rows.iter_mut().find(|r| &r.symbol == symbol) {
            Some(row) => {
                row.ytd_dividends = dividends;
                row.ytd_distributions = *distributions;
            }
            None => income_only.push(IncomeOnly {
                symbol: symbol.clone(),
                dividends,
                distributions: *distributions,
            }),
        }
    }
    let unattributed = summed.ordinary_dividends - attributed;

    // Yields, only where honest: complete positive value.
    for row in &mut rows {
        if row.value_complete {
            if let Some(value) = row.market_value {
                if value.is_positive() && row.ytd_distributions.is_positive() {
                    row.realized_yield = Rate::ratio(row.ytd_distributions, value);
                }
            }
        }
    }

    rows.sort_by(|a, b| {
        b.market_value
            .unwrap_or(Amount::ZERO)
            .cmp(&a.market_value.unwrap_or(Amount::ZERO))
            .then_with(|| b.ytd_distributions.cmp(&a.ytd_distributions))
            .then_with(|| a.symbol.cmp(&b.symbol))
    });

    let total_value = rows
        .iter()
        .filter_map(|r| r.market_value)
        .fold(Amount::ZERO, |acc, v| acc + v);

    let mut notes: Vec<String> = Vec::new();
    let totals_only: Vec<&str> = uncovered
        .iter()
        .filter_map(|u| match u {
            Uncovered::NoPerSymbolFeed(p) => Some(p.as_str()),
            Uncovered::FeedNotCaptured { .. } | Uncovered::CaptureLeftOut { .. } => None,
        })
        .collect();
    if !totals_only.is_empty() {
        notes.push(format!(
            "{} hold value only as account totals (no per-symbol feed) — their positions \
             are not in this table",
            totals_only.join(", ")
        ));
    }
    notes.extend(not_captured_note(
        uncovered,
        "those positions are not in this table",
    ));
    for u in uncovered {
        if let Uncovered::CaptureLeftOut {
            provider,
            why,
            remedy,
        } = u
        {
            notes.push(format!(
                "{provider}'s newest capture is left out ({why}) — its positions are not in \
                 this table; {remedy}"
            ));
        }
    }
    if !sheltered.is_empty() {
        let count: usize = sheltered.values().sum();
        let named: Vec<&str> = sheltered.keys().copied().collect();
        notes.push(format!(
            "{count} position(s) held in retirement accounts ({}) are left out — their \
             income is not taxable this year, so a taxable yield does not apply",
            named.join(", ")
        ));
    }
    if !education.is_empty() {
        let count: usize = education.values().sum();
        let named: Vec<&str> = education.keys().copied().collect();
        notes.push(format!(
            "{count} position(s) held in 529 education accounts ({}) are left out — a \
             qualified tuition program's earnings are not income (§ 529(c)(1)), so a taxable \
             yield does not apply; they count as education savings in the positions view",
            named.join(", ")
        ));
    }
    if !unreported.is_empty() {
        notes.push(format!(
            "positions from {} join as taxable: those feeds do not report each account's tax \
             status, so a retirement-account position there would read as taxable",
            unreported.into_iter().collect::<Vec<_>>().join(", ")
        ));
    }
    for ((provider, reason), count) in &excluded {
        notes.push(format!(
            "{count} position(s) from {provider} are left out of this view of the return: {reason}"
        ));
    }
    for ((provider, reason), count) in &excluded_income {
        notes.push(format!(
            "{count} income row(s) from {provider} are left out of this view of the return: {reason}"
        ));
    }
    if !capped.is_empty() {
        notes.push(format!(
            "{} position feed was page-capped — some holdings may be missing from this table",
            capped.join(", ")
        ));
    }
    if !valueless.is_empty() {
        let named: Vec<&str> = valueless.iter().map(String::as_str).collect();
        notes.push(format!(
            "{} publish quantities without market values — affected holdings show no \
             value/yield rather than a partial figure",
            named.join(", ")
        ));
    }
    for (provider, count) in &basis_unknown {
        notes.push(basis_unknown_note(provider, *count));
    }
    notes.extend(dated_feeds_note(
        &dated,
        "a holding bought or sold since is not in this table",
    ));
    if unattributed.is_positive() {
        notes.push(format!(
            "{} of this year's dividends could not be attributed to a symbol (a combined \
             feed naming only the fund's description) — counted in the return's figure, \
             absent from the per-symbol rows",
            unattributed.money()
        ));
    }
    notes.extend(summed.notes);

    Ok(HoldingsAnalysis {
        rows,
        income_only,
        total_value,
        attributed_dividends: attributed,
        attributed_distributions,
        unattributed_dividends: unattributed,
        notes,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::estimate::account_tax;
    use crate::estimate::investment_income::IncomeKind;

    fn pos(provider: &str, symbol: &str, value: Option<i64>) -> SymbolPosition {
        SymbolPosition {
            provider: provider.into(),
            symbol: symbol.into(),
            quantity: Some("10".into()),
            market_value: value.map(Amount::from_cents),
            cost_basis: None,
            unrealized: None,
            basis_known: true,
            lots: Vec::new(),
            as_of: None,
            account: AccountTax::Household,
        }
    }

    /// A position with a cost basis and an unrealized figure (cents).
    fn costed(provider: &str, symbol: &str, basis: i64, unrealized: i64) -> SymbolPosition {
        SymbolPosition {
            cost_basis: Some(Amount::from_cents(basis)),
            unrealized: Some(Amount::from_cents(unrealized)),
            ..pos(provider, symbol, Some(basis + unrealized))
        }
    }

    #[test]
    fn retirement_positions_stay_out_of_the_taxable_join_and_are_noted() {
        let mut ira = pos("m1f", "VTI", Some(900_000));
        ira.account = AccountTax::Retirement;
        let mut custodial = pos("m1f", "VTI", Some(50_000));
        custodial.account = AccountTax::NotHousehold("CUSTODIAL".into());
        let mut unstamped = pos("m1f", "VTI", Some(70_000));
        unstamped.account = AccountTax::Unstamped;
        let taxable = pos("m1f", "VTI", Some(100_000));
        let a = analyze(
            &[ira, custodial, unstamped, taxable],
            &[div("VTI", 1_000)],
            &[],
            &["m1f".to_string()],
        )
        .expect("joins");
        assert_eq!(a.rows.len(), 1);
        // Only the taxable value is the denominator: 1,000 / 100,000 cents.
        assert_eq!(a.rows[0].market_value, Some(Amount::from_cents(100_000)));
        assert_eq!(a.total_value, Amount::from_cents(100_000));
        assert!(a.rows[0].realized_yield.is_some());
        assert!(a
            .notes
            .iter()
            .any(|n| n.contains("1 position(s) held in retirement") && n.contains("m1f")));
        for reason in [
            account_tax::RefuseReason::NotHousehold("CUSTODIAL".into()),
            account_tax::RefuseReason::Unstamped,
        ] {
            let expected =
                format!("1 position(s) from m1f are left out of this view of the return: {reason}");
            assert!(a.notes.contains(&expected), "{:?}", a.notes);
        }
        assert!(a.notes.iter().any(|n| n.contains("page-capped")));
        // Every position here was stamped: no assumption to name.
        assert!(!a.notes.iter().any(|n| n.contains("do not report")));
    }

    #[test]
    fn a_refused_account_with_income_is_set_aside_not_fatal() {
        let mut custodial = pos("m1f", "VTI", Some(50_000));
        custodial.account = AccountTax::NotHousehold("CUSTODIAL".into());
        let taxable = pos("m1f", "VTI", Some(100_000));
        let mut custodial_div = div("VTI", 900);
        custodial_div.provider = "m1f".into();
        custodial_div.account = AccountTax::NotHousehold("CUSTODIAL".into());
        let a = analyze(
            &[custodial, taxable],
            &[custodial_div, div("VTI", 1_000)],
            &[],
            &[],
        )
        .expect("a refused account is set aside, not fatal");
        // Only the household dividend and value join.
        assert_eq!(a.rows[0].ytd_dividends, Amount::from_cents(1_000));
        assert_eq!(a.total_value, Amount::from_cents(100_000));
        let reason = account_tax::RefuseReason::NotHousehold("CUSTODIAL".into());
        for expected in [
            format!("1 position(s) from m1f are left out of this view of the return: {reason}"),
            format!("1 income row(s) from m1f are left out of this view of the return: {reason}"),
        ] {
            assert!(a.notes.contains(&expected), "{:?}", a.notes);
        }
    }

    #[test]
    fn cost_and_unrealized_fold_complete_or_not_at_all() {
        let a = analyze(
            &[
                costed("alp", "AAA", 100_000, -20_000),
                costed("schw", "AAA", 50_000, 5_000),
                costed("alp", "BBB", 10_000, 1_000),
                pos("rhd", "BBB", None),
            ],
            &[],
            &[],
            &[],
        )
        .expect("joins");
        let row = |s: &str| a.rows.iter().find(|r| r.symbol == s).unwrap();
        assert_eq!(row("AAA").cost_basis, Some(Amount::from_cents(150_000)));
        assert_eq!(row("AAA").unrealized, Some(Amount::from_cents(-15_000)));
        // One position without figures: no partial sum.
        assert_eq!(row("BBB").cost_basis, None);
        assert_eq!(row("BBB").unrealized, None);
    }

    #[test]
    fn unreported_positions_join_as_taxable_and_name_their_provider() {
        let mut rhd = pos("rhd", "JEPQ", Some(100_000));
        rhd.account = AccountTax::Unreported;
        let a = analyze(&[rhd], &[], &[], &[]).expect("joins");
        assert_eq!(a.total_value, Amount::from_cents(100_000));
        assert!(
            a.notes
                .iter()
                .any(|n| n.contains("positions from rhd") && n.contains("do not report")),
            "{:?}",
            a.notes
        );
    }

    fn div(symbol: &str, cents: i64) -> IncomeRow {
        IncomeRow {
            provider: "rhd".into(),
            date: "2026-06-01".into(),
            symbol: Some(symbol.into()),
            kind: IncomeKind::Dividend,
            amount: Amount::from_cents(cents),
            withholding: Amount::ZERO,
            account: AccountTax::Household,
        }
    }

    #[test]
    fn joins_positions_and_income_with_honest_yields_and_holes_named() {
        let positions = vec![
            pos("alp", "JEPQ", Some(100_000)), // $1,000.00
            pos("rhd", "JEPQ", None),          // quantity only — no value
            pos("alp", "SGOV", Some(50_000)),  // $500.00, no income
        ];
        let income = vec![
            div("JEPQ", 2_500), // $25.00
            div("GONE", 1_000), // sold position, income only
            // An unattributed dividend (no symbol) stays household-only.
            IncomeRow {
                symbol: None,
                ..div("X", 700)
            },
        ];
        let a = analyze(
            &positions,
            &income,
            &[Uncovered::NoPerSymbolFeed("wfr".into())],
            &[],
        )
        .expect("joins");

        // JEPQ folded across two providers; rhd's missing value makes the
        // row's value incomplete → NO yield, and the hole is named.
        let jepq = a.rows.iter().find(|r| r.symbol == "JEPQ").unwrap();
        assert_eq!(jepq.providers, vec!["alp".to_string(), "rhd".to_string()]);
        assert!(!jepq.value_complete);
        assert_eq!(jepq.ytd_dividends, Amount::from_cents(2_500));
        assert!(jepq.realized_yield.is_none());
        let valueless_note = a
            .notes
            .iter()
            .find(|n| n.contains("without market values"))
            .expect("value-less note");
        assert!(valueless_note.contains("rhd"));
        assert!(
            !valueless_note.contains("alp"),
            "a valued provider sharing the row must not be named: {valueless_note}"
        );

        // SGOV: complete value, zero income → no yield row noise.
        let sgov = a.rows.iter().find(|r| r.symbol == "SGOV").unwrap();
        assert!(sgov.value_complete);
        assert!(sgov.realized_yield.is_none());

        // The sold symbol's income stays visible.
        assert_eq!(
            a.income_only,
            vec![IncomeOnly {
                symbol: "GONE".to_string(),
                dividends: Amount::from_cents(1_000),
                distributions: Amount::from_cents(1_000),
            }]
        );
        // Unattributed dividends are counted and named, never dropped.
        assert_eq!(a.unattributed_dividends, Amount::from_cents(700));
        assert!(a
            .notes
            .iter()
            .any(|n| n.contains("could not be attributed")));
        // The uncovered provider is named.
        assert!(a.notes.iter().any(|n| n.contains("wfr")));
        assert_eq!(a.total_value, Amount::from_cents(150_000));
    }

    #[test]
    fn a_complete_valued_holding_gets_its_ytd_yield() {
        let positions = vec![pos("alp", "DIVQ", Some(1_000_000))]; // $10,000.00
        let income = vec![div("DIVQ", 25_000)]; // $250.00
        let a = analyze(&positions, &income, &[], &[]).expect("joins");
        // 250 / 10,000 = 2.5% YTD.
        assert_eq!(
            a.rows[0].realized_yield,
            Some(Rate::from_millionths(25_000))
        );
    }

    /// A typed feed's distributions (fid's box 2a, 12 and 3 rows) count in
    /// the yield: the cash each position paid, as a feed that files every
    /// distribution as a dividend already shows it.
    #[test]
    fn the_yield_counts_every_distribution_a_typed_feed_splits_out() {
        let typed = |symbol: &str, kind: IncomeKind, cents: i64| IncomeRow {
            provider: "fid".into(),
            kind,
            ..div(symbol, cents)
        };
        let positions = vec![
            pos("fid", "MUNI", Some(1_000_000)), // $10,000.00
            pos("fid", "EQTY", Some(1_000_000)),
        ];
        let income = vec![
            // A muni fund: tax-exempt interest only.
            typed("MUNI", IncomeKind::TaxExemptInterest, 20_000),
            // An equity fund: a dividend, a long-term capital-gain
            // distribution and a return of capital.
            typed("EQTY", IncomeKind::Dividend, 10_000),
            typed("EQTY", IncomeKind::CapitalGainLong, 15_000),
            typed("EQTY", IncomeKind::ReturnOfCapital, 5_000),
            // A closed muni position.
            typed("GONE", IncomeKind::TaxExemptInterest, 3_000),
        ];
        let a = analyze(&positions, &income, &[], &[]).expect("joins");
        let row = |s: &str| a.rows.iter().find(|r| r.symbol == s).unwrap();
        // 200 / 10,000 = 2%: no box 1a, yet the position paid.
        assert_eq!(row("MUNI").ytd_dividends, Amount::ZERO);
        assert_eq!(row("MUNI").ytd_distributions, Amount::from_cents(20_000));
        assert_eq!(
            row("MUNI").realized_yield,
            Some(Rate::from_millionths(20_000))
        );
        // (100 + 150 + 50) / 10,000 = 3%, against 1% on box 1a alone.
        assert_eq!(row("EQTY").ytd_dividends, Amount::from_cents(10_000));
        assert_eq!(row("EQTY").ytd_distributions, Amount::from_cents(30_000));
        assert_eq!(
            row("EQTY").realized_yield,
            Some(Rate::from_millionths(30_000))
        );
        // Equal values: the larger payer sorts first.
        assert_eq!(a.rows[0].symbol, "EQTY");
        assert_eq!(
            a.income_only,
            vec![IncomeOnly {
                symbol: "GONE".into(),
                dividends: Amount::ZERO,
                distributions: Amount::from_cents(3_000),
            }]
        );
        assert_eq!(a.attributed_dividends, Amount::from_cents(10_000));
        assert_eq!(a.attributed_distributions, Amount::from_cents(53_000));
        assert_eq!(a.unattributed_dividends, Amount::ZERO);
    }
}
