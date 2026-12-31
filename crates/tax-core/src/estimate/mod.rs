//! `tax estimate` — the projection engine.
//!
//! Three pieces, deliberately separated so the arithmetic can be tested
//! without a filesystem, a clock, or a config file:
//!
//! - [`params`] — public IRS numbers for a tax year, committed under
//!   `params/`, every value carrying a citation and a confidence flag.
//! - [`scenario`] — the personal numbers, schema `estimate-scenario/v1`, read
//!   from the data root through the store backend. Never in this repo.
//! - [`engine`] — pure functions from (params, scenario) to an [`Estimate`].

pub mod account_tax;
pub mod after_tax;
pub mod amortization;
pub mod amount;
pub mod amt;
pub mod annualized;
pub mod bunching;
pub mod business;
pub mod closing;
pub mod credits;
pub mod depreciation;
pub mod engine;
pub mod equipment;
pub mod foreign_tax;
pub mod form_4797;
pub mod form_8606;
pub mod fund_catalog;
pub mod holdings;
pub mod investment_income;
pub mod next_dollar;
pub mod optimize;
pub mod ownership;
pub mod params;
pub mod private_activity;
pub mod pub15t;
pub mod qbi;
pub mod realized;
pub mod rental_projection;
#[cfg(test)]
mod reprice_tests;
pub mod retirement;
pub mod return_of_capital;
pub mod rules;
pub mod savings;
pub mod scenario;
pub mod schedule_c;
pub mod schedule_e;
pub mod schedule_se;
pub mod spending;
pub mod split;
pub mod state_character;
pub mod state_ma;
pub mod withholding;

pub use engine::{compute, compute_as, Cheaper, Estimate};
pub use split::SplitAnalysis;

use serde::{Deserialize, Serialize};

/// The year's standard analysis bundle: the estimate plus every side analysis
/// computed from it. This is the ONE place that says what "the year's
/// analyses" are — `tax estimate`, `tax next`, and the tests all derive the
/// same object graph from [`analyses`] instead of re-wiring it by hand.
pub struct Analyses {
    pub estimate: Estimate,
    /// Marginal ordinary rate — the bracket the top ordinary dollar falls in.
    pub marginal: amount::Rate,
    /// What another dollar of each investment-income character costs — the
    /// asset-location rates (finite-differenced through the whole engine).
    pub next_dollar: next_dollar::NextDollarAnalysis,
    pub bunching: bunching::Bunching,
    pub retirement: retirement::RetirementHeadroom,
    /// The Massachusetts part-year layer, when the scenario carries `ma`.
    pub ma: Option<state_ma::MaEstimate>,
    /// The cash-reserves analysis, when the scenario carries `savings`.
    pub savings: Option<savings::SavingsAnalysis>,
    /// The tax reserve: the projected April claim (federal + MA balances due,
    /// each clamped at zero) net of the owner's `savings.tax_earmarked`
    /// designation. `None` when nothing is projected due. Computed HERE — a
    /// cross-cutting join of the estimate, the MA layer, and the savings
    /// block — so every consumer (the `tax next` digest, a future DTO/GUI
    /// surface) reads the same figures instead of re-deriving the netting.
    pub tax_reserve: Option<savings::TaxReserve>,
    /// Realized capital gains computed from captured brokerage trades, when a
    /// trades capture exists for the year (`tax pull` → `crate::trades`).
    pub realized: Option<realized::RealizedYtd>,
    /// The federal tax the realized trade gains add: the engine run with the
    /// trades' figures in the gains lines, differenced against the same
    /// figures with them taken out ([`realized_tax_added`]). `None` without
    /// a trades capture.
    pub realized_tax: Option<amount::Amount>,
    /// A December 31 pre-tax traditional IRA balance taxing a conversion
    /// pro rata, with the federal tax it adds and the tax converting it too
    /// would add ([`ira_pro_rata_options`]). `None` when no conversion pays
    /// for a year-end balance.
    pub ira_pro_rata: Option<form_8606::ProRataOptions>,
    /// The scenario's effective figures the estimate was computed from — the
    /// base the loss-harvest pricer probes ([`Analyses::harvest_pricer`]).
    pub figures: scenario::HouseholdFigures,
    /// The tax year of the `Params` the bundle was computed with — so a
    /// consumer handed params separately can check they are the same law.
    pub params_year: u16,
}

/// Compute the standard bundle. `tax_year` scopes the MA day count. `trades`
/// is the year's captured brokerage trades (empty = no capture, so no
/// realized analysis) — read by the command layer, computed here. Likewise
/// `derived_burn`: the burn rate derived from the captured bank transactions
/// (`crate::spending::derive`), `None` without a capture; whether it or the
/// scenario's hand figure sizes the emergency fund is `savings::choose_burn`'s.
pub fn analyses(
    params: &params::Params,
    scenario: &scenario::Scenario,
    as_of: &str,
    tax_year: u16,
    trades: &[realized::ProviderTrades],
    derived_burn: Option<&savings::DerivedBurn>,
) -> Analyses {
    // One figures value feeds the estimate, every analysis and the harvest
    // pricer's base, so they pair by construction.
    let figures = scenario.effective_figures().into_owned();
    let mut estimate = compute_as(params, &figures, scenario.filing_status, as_of);
    // Form 2210 Schedule AI and the penalty under both methods — the bundle
    // is the one place the year's estimate is reported, so the four column
    // runs are paid for here and nowhere else.
    annualized::attach(params, &figures, as_of, &mut estimate);
    let marginal = params.marginal_rate(estimate.filing_status, estimate.tax.ordinary_income);
    // The bundle already computed the estimate — hand its filing status to
    // the shared pairing rather than paying a second `compute` for it.
    let next_dollar = next_dollar_for(params, &figures, estimate.filing_status, as_of);
    let bunching = bunching::analyze(&estimate.deduction, marginal);
    let retirement = retirement::analyze(
        &figures,
        &estimate.adjustments.hsa,
        estimate.adjustments.ira.as_ref(),
        params.elective_deferral_401k.value,
        marginal,
    );
    let ma = scenario.ma.as_ref().map(|m| {
        let mut ma = state_ma::analyze(estimate.filing_status, m, &params.ma.value, tax_year);
        // The year's IRA conversions and distributions against the
        // residency window — a figure the layer names but cannot derive.
        let window = state_ma::days_window(tax_year, m.resident_days);
        if let Some(note) =
            state_ma::ira_distribution_note(&window, &estimate.ira_8606, m.ira_distributions)
        {
            ma.warnings.push(note);
        }
        ma
    });
    // The engine's `state` caveat is written for the figures-only view, which
    // cannot see the scenario's `ma` block; this bundle can. Reword it HERE —
    // engine-side, offline-testable, one home — so no consumer renders a
    // warning that denies the MA section computed beside it.
    if ma.is_some() {
        for w in &mut estimate.warnings {
            if w.code == "state" {
                w.message = "the Massachusetts part-year layer IS computed (the MASSACHUSETTS \
                             section — separate from the federal figures); other states are \
                             not modeled"
                    .into();
            }
        }
    }
    // The April claim, net of the owner's earmark — joined here because this
    // is the one place that holds the estimate, the MA layer, and the savings
    // block together. It comes first: a reserve designated
    // `overflow_to_emergency` lends what it holds beyond the claim to the
    // emergency reserve (`savings::emergency_overflow`).
    let earmarked = scenario
        .savings
        .as_ref()
        .map_or(amount::Amount::ZERO, |s| s.tax_earmarked);
    let tax_reserve =
        savings::tax_reserve(estimate.balance, ma.as_ref().map(|m| m.balance), earmarked);
    let savings = scenario.savings.as_ref().map(|s| {
        let overflow =
            savings::emergency_overflow(tax_reserve.as_ref(), earmarked, s.earmark_overflows());
        savings::analyze_with(s, burn_trailed(scenario), derived_burn, overflow)
    });
    // Realized gains from the year's captured trades, when a capture exists.
    // The divergence rail runs HERE — the one place that holds both the
    // scenario's gains figures and the trades-computed ones — so a stale
    // or hand-entered scenario figure is named beside the analysis it shadows.
    let realized = if trades.is_empty() {
        None
    } else {
        let mut r = realized::compute(trades, as_of);
        r.note_scenario_figure(figures.short_term_gains, figures.long_term_gains);
        Some(r)
    };
    let realized_tax = realized
        .as_ref()
        .map(|r| realized_tax_added(params, &figures, &estimate, r));
    let ira_pro_rata = ira_pro_rata_options(params, &figures, &estimate);
    Analyses {
        estimate,
        marginal,
        next_dollar,
        bunching,
        retirement,
        ma,
        savings,
        tax_reserve,
        realized,
        realized_tax,
        ira_pro_rata,
        figures,
        params_year: params.tax_year,
    }
}

/// Does the scenario's `sources` ledger hold the LIVE burn-rate figure — a
/// hand `monthly_essential_spend` recorded with `tax note figure` and not
/// edited since (`provenance::describes_live`, the predicate `trail` uses)?
/// Such a figure wins over a derived burn rate.
fn burn_trailed(scenario: &scenario::Scenario) -> bool {
    let Some(live) = scenario.savings.as_ref().map(|s| s.monthly_essential_spend) else {
        return false;
    };
    scenario
        .sources
        .as_ref()
        .and_then(|m| m.get(savings::BURN_PATH))
        .is_some_and(|e| crate::provenance::describes_live(e, Some(live)))
}

/// Saved gains repriced from the stored trades, checked: the one entry
/// point for a caller. `Ok(None)` when no gain is trade-stamped (nothing to
/// reprice, and nothing to warn of) or the trades give the figures the
/// scenario holds; `Err` with the reason when [`crate::trades::check_replay`]
/// (before the replay) or [`crate::trades::check_replayed`] (after it)
/// refuses. `books` must be read with their lot history attached
/// (`trades::read_with_history`), or a short history year is not seen, and
/// `realized` must be the replay of those same books (absent with no
/// capture).
pub fn reprice_from_trades(
    params: &params::Params,
    scenario: &scenario::Scenario,
    base: &Estimate,
    books: &[realized::ProviderTrades],
    realized: Option<&realized::RealizedYtd>,
) -> Result<Option<Estimate>, crate::error::CliError> {
    let stamped = scenario.pulled.as_ref().is_some_and(|m| {
        m.values()
            .any(|s| s.provider == scenario::TRADES_FILL_SOURCE)
    });
    if !stamped {
        return Ok(None);
    }
    crate::trades::check_replay(books, scenario)?;
    let Some(r) = realized else {
        return Ok(None);
    };
    crate::trades::check_replayed(r, scenario)?;
    Ok(reprice_stamped_gains(params, scenario, base, r))
}

/// Price just the machine-owned figures that changed. Keep manually reconciled
/// and unlinked amounts. A split-only return needs per-owner routing first.
/// Unchecked: [`reprice_from_trades`] runs the checks first.
pub(crate) fn reprice_stamped_gains(
    params: &params::Params,
    scenario: &scenario::Scenario,
    base: &Estimate,
    realized: &realized::RealizedYtd,
) -> Option<Estimate> {
    let stamps = scenario.pulled.as_ref()?;
    let mut figures = scenario.figures.clone();
    if figures.is_empty() && scenario.filing_split.is_some() {
        return None;
    }
    // Machine-owned: stamped by the trades fill, and not reconciled since.
    // A `sources` entry that still describes the live figure wins over the
    // stamp, as in `provenance::trail`.
    let owned = |field: &str, live: amount::Amount| {
        stamps
            .get(field)
            .is_some_and(|s| s.provider == scenario::TRADES_FILL_SOURCE)
            && !scenario
                .sources
                .as_ref()
                .and_then(|m| m.get(field))
                .is_some_and(|e| crate::provenance::describes_live(e, Some(live)))
    };
    if owned("short_term_gains", scenario.figures.short_term_gains) {
        figures.short_term_gains = realized.short_term;
    }
    if owned("long_term_gains", scenario.figures.long_term_gains) {
        figures.long_term_gains = realized.long_term;
    }
    (figures != scenario.figures)
        .then(|| compute_as(params, &figures, base.filing_status, &base.as_of))
}

/// The scenario figures with the trades' realized gains in the gains lines,
/// read the way [`realized::RealizedYtd::note_scenario_figure`] compares
/// them: short-term always, long-term only when the trades hold one
/// (`long_term_gains` also carries gains no capture sees). Equal to `figures`
/// exactly when the divergence rail stays quiet — a test pins the pairing.
fn with_realized_gains(
    figures: &scenario::HouseholdFigures,
    r: &realized::RealizedYtd,
) -> scenario::HouseholdFigures {
    let mut with = figures.clone();
    with.short_term_gains = r.short_term;
    if !r.long_term.is_zero() {
        with.long_term_gains = r.long_term;
    }
    with
}

/// What the realized trade gains add to the federal liability: the engine
/// run with them in the gains lines ([`with_realized_gains`]), differenced
/// against the same figures with them taken back out. When the scenario
/// already carries the pull's fill, the first run IS `base`. A scenario the
/// divergence rail names is priced on the trades' figures, so the figure
/// stays "what the trades add" whatever the scenario says. Negative when the
/// trades realize a net loss.
fn realized_tax_added(
    params: &params::Params,
    figures: &scenario::HouseholdFigures,
    base: &Estimate,
    r: &realized::RealizedYtd,
) -> amount::Amount {
    let run = |f: &scenario::HouseholdFigures| {
        compute_as(params, f, base.filing_status, &base.as_of).total_liability
    };
    let with = with_realized_gains(figures, r);
    let with_liability = if &with == figures {
        base.total_liability
    } else {
        run(&with)
    };
    let mut without = with;
    without.short_term_gains = without.short_term_gains - r.short_term;
    without.long_term_gains = without.long_term_gains - r.long_term;
    with_liability - run(&without)
}

/// The pro-rata cost of each December 31 traditional IRA balance that a
/// conversion pays for, priced by running the engine twice more: once with
/// those balances at zero (the pre-tax money moved into an employer plan by
/// December 31) and once with each balance converted on December 31 too.
/// `None` when no IRA has a conversion, a balance and a pro-rata share.
fn ira_pro_rata_options(
    params: &params::Params,
    figures: &scenario::HouseholdFigures,
    base: &Estimate,
) -> Option<form_8606::ProRataOptions> {
    let holders: Vec<form_8606::Form8606> = base
        .ira_8606
        .iter()
        .filter(|f| {
            f.converted.is_positive()
                && f.year_end_value.is_positive()
                && f.pro_rata_taxable.is_positive()
        })
        .cloned()
        .collect();
    if holders.is_empty() {
        return None;
    }
    fn holder(
        f: &mut scenario::HouseholdFigures,
        owner: retirement::IraOwner,
    ) -> Option<&mut scenario::IraHolder> {
        let ira = f.ira.as_mut()?;
        match owner {
            retirement::IraOwner::Taxpayer => Some(&mut ira.taxpayer),
            retirement::IraOwner::Spouse => ira.spouse.as_mut(),
        }
    }
    let mut rolled_in = figures.clone();
    let mut converted = figures.clone();
    for f in &holders {
        if let Some(h) = holder(&mut rolled_in, f.owner) {
            h.state_year_end(amount::Amount::ZERO);
        }
        if let Some(h) = holder(&mut converted, f.owner) {
            h.conversions.push(scenario::IraDistribution {
                date: format!("{}-12-31", params.tax_year),
                amount: f.year_end_value,
            });
            h.state_year_end(amount::Amount::ZERO);
        }
    }
    let run = |f: &scenario::HouseholdFigures| {
        compute_as(params, f, base.filing_status, &base.as_of).total_liability
    };
    Some(form_8606::ProRataOptions {
        taxable_caused: holders.iter().map(|f| f.pro_rata_taxable).sum(),
        tax_caused: base.total_liability - run(&rolled_in),
        convert_rest_tax: run(&converted) - base.total_liability,
        holders,
    })
}

/// The ONE seam onto `next_dollar::analyze` — [`analyses`] delegates here
/// (`tax holdings` reads the rates from that bundle too), and `analyze`
/// itself is `pub(in crate::estimate)`, so no production caller reaches it
/// directly (the engine goldens, inside the estimate stack, still can) and
/// the figures/status sourcing cannot drift between surfaces.
fn next_dollar_for(
    params: &params::Params,
    figures: &scenario::HouseholdFigures,
    status: FilingStatus,
    as_of: &str,
) -> next_dollar::NextDollarAnalysis {
    next_dollar::analyze(params, figures, status, as_of)
}

/// Federal filing status. The four the engine has parameters for; QSS
/// (qualifying surviving spouse) uses the MFJ tables and can be added when a
/// scenario needs it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum FilingStatus {
    /// Married filing jointly (and qualifying surviving spouse).
    Mfj,
    /// Married filing separately.
    Mfs,
    Single,
    /// Head of household.
    Hoh,
}

impl FilingStatus {
    pub fn as_str(self) -> &'static str {
        match self {
            FilingStatus::Mfj => "mfj",
            FilingStatus::Mfs => "mfs",
            FilingStatus::Single => "single",
            FilingStatus::Hoh => "hoh",
        }
    }

    /// The status as the scenario spells it (`mfj`), by the same serde
    /// mapping the scenario parser uses — there is no second table.
    pub fn parse(raw: &str) -> Result<FilingStatus, String> {
        serde_json::from_value(serde_json::Value::String(raw.to_string()))
            .map_err(|_| format!("`{raw}` is not a filing status (mfj, mfs, single, hoh)"))
    }

    pub fn label(self) -> &'static str {
        match self {
            FilingStatus::Mfj => "married filing jointly",
            FilingStatus::Mfs => "married filing separately",
            FilingStatus::Single => "single",
            FilingStatus::Hoh => "head of household",
        }
    }
}

/// The Form W-4 Step 1(c) box. Married filing separately checks `Single`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum W4Status {
    Single,
    Mfj,
    Hoh,
}

impl W4Status {
    /// Parse a W-4 status from a payroll provider's label or the CLI's own
    /// vocabulary. Loose on case and separators; the pre-2020 "Married, but
    /// withhold at higher Single rate" is single. Unrecognized text is
    /// `None`: the caller asks for `--w4` rather than guessing.
    pub fn parse(raw: &str) -> Option<W4Status> {
        let n: String = raw
            .chars()
            .filter(char::is_ascii_alphanumeric)
            .collect::<String>()
            .to_ascii_lowercase();
        if n.is_empty() {
            return None;
        }
        if n == "hoh" || n.contains("head") {
            return Some(W4Status::Hoh);
        }
        if n == "mfs" || n.contains("single") || n.contains("separate") {
            return Some(W4Status::Single);
        }
        if n == "mfj"
            || n.contains("joint")
            || n.contains("married")
            || n.contains("survivingspouse")
            || n.contains("widow")
        {
            return Some(W4Status::Mfj);
        }
        None
    }

    /// The W-4 box that matches a return's filing status.
    pub fn for_return(status: FilingStatus) -> W4Status {
        match status {
            FilingStatus::Mfj => W4Status::Mfj,
            FilingStatus::Mfs | FilingStatus::Single => W4Status::Single,
            FilingStatus::Hoh => W4Status::Hoh,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            W4Status::Single => "single",
            W4Status::Mfj => "mfj",
            W4Status::Hoh => "hoh",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            W4Status::Single => "Single or Married filing separately",
            W4Status::Mfj => "Married filing jointly",
            W4Status::Hoh => "Head of household",
        }
    }
}

#[cfg(test)]
mod status_tests {
    use super::*;

    #[test]
    fn deserializes_from_the_scenario_vocabulary() {
        let s: FilingStatus = serde_json::from_str("\"mfj\"").unwrap();
        assert_eq!(s, FilingStatus::Mfj);
        assert_eq!(s.as_str(), "mfj");
        // An unknown status must fail loudly and list the alternatives.
        let err = serde_json::from_str::<FilingStatus>("\"married\"").unwrap_err();
        assert!(err.to_string().contains("mfj"), "{err}");
    }
}

#[cfg(test)]
mod analyses_tests {
    use super::*;

    fn scenario(json: &str) -> scenario::Scenario {
        serde_json::from_str(json).expect("test scenario parses")
    }

    /// The `state` caveat has ONE home (this bundle): with an `ma` block it
    /// acknowledges the computed layer; without one it keeps the pointer at
    /// the block a part-year resident can add.
    #[test]
    fn the_state_warning_matches_whether_the_ma_layer_ran() {
        let params = params::Params::load(2026).unwrap();
        let state_msg = |s: &scenario::Scenario| {
            analyses(&params, s, "2026-08-12", 2026, &[], None)
                .estimate
                .warnings
                .iter()
                .find(|w| w.code == "state")
                .unwrap()
                .message
                .clone()
        };
        let with_ma = scenario(
            r#"{ "schema": "estimate-scenario/v1", "filing_status": "mfj",
                  "wages": "200000",
                  "ma": { "resident_days": 82, "wages": "50000",
                          "withholding": "2000" } }"#,
        );
        assert!(state_msg(&with_ma).contains("IS computed"));
        let without = scenario(
            r#"{ "schema": "estimate-scenario/v1", "filing_status": "mfj",
                  "wages": "200000" }"#,
        );
        assert!(state_msg(&without).contains("can add the scenario's `ma` block"));
    }

    /// The realized analysis rides the ONE bundle: absent without a trades
    /// capture, computed with one — and the divergence rail names a scenario
    /// `short_term_gains` that disagrees with the trades-computed figure.
    #[test]
    fn the_realized_analysis_rides_the_bundle_with_its_divergence_rail() {
        use amount::Amount;
        use realized::{Effect, ProviderTrades, Trade};
        let params = params::Params::load(2026).unwrap();
        let s = scenario(
            r#"{ "schema": "estimate-scenario/v1", "filing_status": "mfj",
                  "wages": "200000", "short_term_gains": "9999" }"#,
        );
        // No capture → no realized analysis in the bundle.
        assert!(analyses(&params, &s, "2026-08-24", 2026, &[], None)
            .realized
            .is_none());

        // One captured round trip realizing $250 against the scenario's 9999.
        let trades = vec![ProviderTrades {
            provider: "schw".into(),
            trades: vec![
                Trade {
                    date: "2026-03-02".into(),
                    time: None,
                    symbol: "XYZ".into(),
                    quantity: realized::parse_qty("10").unwrap(),
                    net_amount: Amount::parse("-1000.00").unwrap(),
                    effect: Effect::Opening,
                    valid: true,
                    expires: None,
                    signing: realized::CashSigning::Raw,
                    delivery: None,
                    account: None,
                    transfer: None,
                    split: None,
                    restated: None,
                    lot: None,
                },
                Trade {
                    date: "2026-03-09".into(),
                    time: None,
                    symbol: "XYZ".into(),
                    quantity: realized::parse_qty("-10").unwrap(),
                    net_amount: Amount::parse("1250.00").unwrap(),
                    effect: Effect::Closing,
                    valid: true,
                    expires: None,
                    signing: realized::CashSigning::Raw,
                    delivery: None,
                    account: None,
                    transfer: None,
                    split: None,
                    restated: None,
                    lot: None,
                },
            ],
            ..ProviderTrades::default()
        }];
        let a = analyses(&params, &s, "2026-08-24", 2026, &trades, None);
        let r = a.realized.expect("a capture yields the analysis");
        assert_eq!(r.short_term, Amount::parse("250.00").unwrap());
        assert!(
            r.warnings
                .iter()
                .any(|w| w.code == "realized_scenario_divergence"),
            "9999 != 250 must be named"
        );
    }

    /// The realized-gains tax rides the bundle beside the analysis, and its
    /// overlay pairs with the divergence rail: the overlay equals the
    /// scenario's figures exactly when the rail is quiet.
    #[test]
    fn the_realized_tax_pairs_with_the_divergence_rail() {
        use amount::Amount;
        use realized::{Effect, ProviderTrades, Trade};
        let params = params::Params::load(2026).unwrap();
        let leg = |date: &str, qty: &str, net: i64, effect| Trade {
            date: date.into(),
            time: None,
            symbol: "XYZ".into(),
            quantity: realized::parse_qty(qty).unwrap(),
            net_amount: Amount::from_dollars(net),
            effect,
            valid: true,
            expires: None,
            signing: realized::CashSigning::Raw,
            delivery: None,
            account: None,
            transfer: None,
            split: None,
            restated: None,
            lot: None,
        };
        // A $20,000 short-term round trip.
        let trades = vec![ProviderTrades {
            provider: "schw".into(),
            trades: vec![
                leg("2026-03-02", "100", -10_000, Effect::Opening),
                leg("2026-06-01", "-100", 30_000, Effect::Closing),
            ],
            ..ProviderTrades::default()
        }];
        let with_st = |st: &str| {
            scenario(&format!(
                r#"{{ "schema": "estimate-scenario/v1", "filing_status": "mfj",
                      "wages": "200000", "short_term_gains": "{st}" }}"#
            ))
        };
        let liability = |st: &str| {
            analyses(&params, &with_st(st), "2026-08-24", 2026, &[], None)
                .estimate
                .total_liability
        };
        let gap = liability("20000") - liability("0");
        assert!(gap.is_positive());

        assert!(
            analyses(&params, &with_st("20000"), "2026-08-24", 2026, &[], None)
                .realized_tax
                .is_none()
        );
        for (st, diverged) in [("20000", false), ("0", true)] {
            let a = analyses(&params, &with_st(st), "2026-08-24", 2026, &trades, None);
            let r = a.realized.as_ref().unwrap();
            let rail = r
                .warnings
                .iter()
                .any(|w| w.code == "realized_scenario_divergence");
            assert_eq!(rail, diverged, "{st}");
            assert_eq!(with_realized_gains(&a.figures, r) != a.figures, diverged);
            // Either way the figure is what the trades add.
            assert_eq!(a.realized_tax, Some(gap), "{st}");
        }
    }
}
