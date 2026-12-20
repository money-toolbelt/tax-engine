//! Debt-paydown-vs-invest analysis — the **pure** side, offline-testable, no I/O
//! (the engine house rule: all arithmetic and all judgement live here, so a
//! surface only loads, calls and renders). `positions::debts` builds the
//! [`DebtPosition`] inputs; this module decides deductibility and ranks each
//! debt's after-tax paydown return against a benchmark.

use crate::error::CliError;

use super::amount::{Amount, Rate};
use super::engine::Estimate;

/// Default expected annual investment return the paydown comparison uses when
/// the caller names none: 7%, a deliberately plain long-run figure. One
/// constant, so every surface that compares debts agrees about the same debt.
pub const DEFAULT_INVEST_RETURN: Rate = Rate::from_millionths(70_000);

/// Bound a benchmark return: a decimal FRACTION in `[0, 1]` (`0.07` = 7%),
/// rejecting the `7`-means-700% shape the debt side (`from_percent_str`)
/// would read as 7%, and any negative. The ONE definition of what a
/// benchmark means; parsing it from text and naming the input it came from
/// are the caller's.
pub fn validate_benchmark(benchmark: Rate) -> Result<Rate, CliError> {
    if benchmark < Rate::from_millionths(0) || benchmark > Rate::from_millionths(1_000_000) {
        return Err(CliError::Usage(
            "an investment return is a decimal fraction in [0, 1] (0.07 = 7%)".into(),
        ));
    }
    Ok(benchmark)
}

/// How a debt's **interest** is treated for tax — which decides its *after-tax*
/// paydown return (what the optimizer ranks, not the raw APR). A fully-deductible
/// dollar of interest only costs `apr × (1 − marginal)`; a non-deductible one
/// costs the full `apr`. Whether the deduction is actually usable is a fact the
/// estimate supplies ([`deductible_fraction`]), so this names only the *category*.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InterestTreatment {
    /// Above-the-line § 221 (capped + MAGI-phased; barred for MFS).
    StudentLoan,
    /// Schedule E rental interest — deductible only while the rental result is not
    /// § 469 passive-loss-suspended.
    RentalMortgage,
    /// Not deductible (a personal loan, a card) — paydown return is the full APR.
    NonDeductible,
}

impl InterestTreatment {
    /// The treatment [`Self::as_str`] names.
    pub fn parse(s: &str) -> Option<Self> {
        [
            InterestTreatment::StudentLoan,
            InterestTreatment::RentalMortgage,
            InterestTreatment::NonDeductible,
        ]
        .into_iter()
        .find(|t| t.as_str() == s)
    }

    pub fn as_str(self) -> &'static str {
        match self {
            InterestTreatment::StudentLoan => "student_loan",
            InterestTreatment::RentalMortgage => "rental_mortgage",
            InterestTreatment::NonDeductible => "non_deductible",
        }
    }
}

/// One captured debt as the optimizer needs it — built by `positions::debts` from
/// the position snapshot, so the display-DTO shape stays private to positions.rs.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DebtPosition {
    pub provider: String,
    pub treatment: InterestTreatment,
    /// Why [`Self::treatment`] is the non-deductible default for a debt the
    /// household may hold as a rental's mortgage, and the entity key that
    /// changes it (`positions::debts`); `None` otherwise.
    pub treatment_note: Option<String>,
    /// APR parsed from the provider's percent string; `None` when it was absent or
    /// unparseable, or when the debt's newest capture was left out (`left_out`
    /// then says why and what to do) — such a debt cannot be ranked and is
    /// reported as skipped.
    pub apr: Option<Rate>,
    /// True when the APR is a PARTIAL blend (a multi-loan book where some
    /// positive-balance loans carried no rate) — the ranking still runs on
    /// it, but every consumer must say the figure covers the rated slice.
    pub apr_partial: bool,
    pub principal_balance: Option<Amount>,
    pub payoff_amount: Option<Amount>,
    /// Why the debt's newest capture was left out and what to do about it
    /// (`positions::LeftOut`): its rate and balances are then unknown, not
    /// absent from the provider. `None` for a debt whose capture reads.
    pub left_out: Option<String>,
}

/// A ranked debt: its after-tax paydown return and whether that beats the
/// benchmark investment return.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RankedDebt {
    pub debt: DebtPosition,
    pub apr: Rate,
    pub deductible_share: Rate,
    pub after_tax_rate: Rate,
    pub pay_down: bool,
}

/// The share of a debt's interest that actually reduces tax this year, given its
/// treatment and the live estimate. A fraction in [0, 1] as a [`Rate`]. v0
/// approximations are deliberate and named in the docs: student-loan uses the
/// average `deductible / paid` (not strictly the marginal dollar), and the rental
/// mortgage is all-or-nothing on § 469 suspension rather than pro-rated.
pub fn deductible_fraction(treatment: InterestTreatment, e: &Estimate) -> Rate {
    let full = Rate::from_millionths(1_000_000);
    let none = Rate::from_millionths(0);
    match treatment {
        InterestTreatment::NonDeductible => none,
        InterestTreatment::StudentLoan => {
            let sl = &e.adjustments.student_loan_interest;
            if sl.barred_mfs || sl.deductible.is_zero() || sl.paid.is_zero() {
                none
            } else {
                // deductible / paid, capped at 1 — 0 when fully MAGI-phased-out.
                let m = sl.deductible.cents() as i128 * 1_000_000 / sl.paid.cents() as i128;
                Rate::from_millionths((m as i64).min(1_000_000))
            }
        }
        // A Schedule E rental loss that is § 469-suspended is not reducing tax this
        // year, so its mortgage interest earns the full APR on paydown; once the
        // rental has income (or a usable loss), the interest deducts at the margin.
        InterestTreatment::RentalMortgage => {
            if e.passive.suspended_carryforward.is_zero() {
                full
            } else {
                none
            }
        }
    }
}

/// Rank the debts with a parseable APR by after-tax paydown return, highest first,
/// each verdict-ed against the `benchmark` investment return. `marginal` is the
/// household's marginal ordinary rate (the deduction's value). Debts without an
/// APR are dropped here — the caller lists them as skipped.
pub fn rank(
    debts: &[DebtPosition],
    e: &Estimate,
    marginal: Rate,
    benchmark: Rate,
) -> Vec<RankedDebt> {
    let mut ranked: Vec<RankedDebt> = debts
        .iter()
        .filter_map(|d| {
            let apr = d.apr?;
            let deductible_share = deductible_fraction(d.treatment, e);
            let after_tax_rate = apr.after_deduction(marginal, deductible_share);
            Some(RankedDebt {
                debt: d.clone(),
                apr,
                deductible_share,
                after_tax_rate,
                pay_down: after_tax_rate > benchmark,
            })
        })
        .collect();
    // Highest after-tax return first — the debt to attack before investing.
    ranked.sort_by_key(|r| std::cmp::Reverse(r.after_tax_rate));
    ranked
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::estimate::engine::{compute, DeductionKind};
    use crate::estimate::params::Params;
    use crate::estimate::scenario::Scenario;

    fn estimate(json: &str) -> Estimate {
        let params = Params::load(2026).unwrap();
        let scenario: Scenario = serde_json::from_str(json).unwrap();
        compute(&params, &scenario, "2026-01-01")
    }

    fn frac(t: InterestTreatment, e: &Estimate) -> i64 {
        deductible_fraction(t, e).millionths()
    }

    #[test]
    fn a_suspended_rental_mortgage_is_non_deductible_so_paydown_earns_the_full_apr() {
        // High MAGI → the rental loss suspends (§469) → the mortgage interest is not
        // reducing tax → 0 deductible → after-tax paydown return is the full APR.
        let e = estimate(
            r#"{ "schema":"estimate-scenario/v1","filing_status":"mfj",
                 "wages":"260000","schedule_e_net":"-20000" }"#,
        );
        assert!(!e.passive.suspended_carryforward.is_zero());
        assert_eq!(frac(InterestTreatment::RentalMortgage, &e), 0);
        let apr = Rate::from_percent_str("6.5%").unwrap();
        assert_eq!(
            apr.after_deduction(
                Rate::parse("0.24").unwrap(),
                deductible_fraction(InterestTreatment::RentalMortgage, &e)
            ),
            apr
        );
    }

    #[test]
    fn a_rental_with_income_deducts_its_mortgage_interest_at_the_margin() {
        let e = estimate(
            r#"{ "schema":"estimate-scenario/v1","filing_status":"mfj",
                 "wages":"260000","schedule_e_net":"5000" }"#,
        );
        assert!(e.passive.suspended_carryforward.is_zero());
        assert_eq!(frac(InterestTreatment::RentalMortgage, &e), 1_000_000);
    }

    #[test]
    fn a_phased_out_student_loan_is_non_deductible() {
        let e = estimate(
            r#"{ "schema":"estimate-scenario/v1","filing_status":"mfj",
                 "wages":"260000","student_loan_interest_paid":"3000" }"#,
        );
        assert!(e.adjustments.student_loan_interest.deductible.is_zero());
        assert_eq!(frac(InterestTreatment::StudentLoan, &e), 0);
    }

    #[test]
    fn a_deductible_student_loan_reduces_the_after_tax_rate() {
        // Low MAGI, paid under the $2,500 cap → fully deductible → fraction 1.
        let e = estimate(
            r#"{ "schema":"estimate-scenario/v1","filing_status":"mfj",
                 "wages":"90000","student_loan_interest_paid":"2000" }"#,
        );
        let sl = &e.adjustments.student_loan_interest;
        assert_eq!(sl.deductible, sl.paid);
        assert_eq!(frac(InterestTreatment::StudentLoan, &e), 1_000_000);
    }

    #[test]
    fn non_deductible_is_always_zero_and_the_deduction_kind_is_available() {
        let e = estimate(
            r#"{ "schema":"estimate-scenario/v1","filing_status":"mfj","wages":"90000" }"#,
        );
        assert_eq!(frac(InterestTreatment::NonDeductible, &e), 0);
        assert_eq!(e.deduction.chosen, DeductionKind::Standard); // pins the standard path
    }

    #[test]
    fn rank_orders_by_after_tax_return_and_skips_apr_less_debts() {
        let e = estimate(
            r#"{ "schema":"estimate-scenario/v1","filing_status":"mfj",
                 "wages":"260000","schedule_e_net":"-20000","student_loan_interest_paid":"3000" }"#,
        );
        let marginal = Rate::parse("0.24").unwrap();
        let benchmark = Rate::parse("0.05").unwrap();
        let debts = vec![
            DebtPosition {
                treatment_note: None,
                provider: "lender_b".into(),
                treatment: InterestTreatment::StudentLoan,
                apr: Some(Rate::from_percent_str("5.5%").unwrap()),
                apr_partial: false,
                principal_balance: None,
                payoff_amount: None,
                left_out: None,
            },
            DebtPosition {
                treatment_note: None,
                provider: "lender_a".into(),
                treatment: InterestTreatment::RentalMortgage,
                apr: Some(Rate::from_percent_str("6.5%").unwrap()),
                apr_partial: false,
                principal_balance: None,
                payoff_amount: None,
                left_out: None,
            },
            DebtPosition {
                treatment_note: None,
                provider: "mystery".into(),
                treatment: InterestTreatment::NonDeductible,
                apr: None, // unparseable rate → dropped from the ranking
                apr_partial: false,
                principal_balance: None,
                payoff_amount: None,
                left_out: None,
            },
        ];
        let ranked = rank(&debts, &e, marginal, benchmark);
        assert_eq!(ranked.len(), 2); // the apr-less debt is skipped
                                     // Both non-deductible here (suspended rental, phased student loan) → full
                                     // APR, so lender_a (6.5%) ranks above lender_b (5.5%), both beating 5%.
        assert_eq!(ranked[0].debt.provider, "lender_a");
        assert_eq!(
            ranked[0].after_tax_rate,
            Rate::from_percent_str("6.5%").unwrap()
        );
        assert!(ranked[0].pay_down);
        assert_eq!(ranked[1].debt.provider, "lender_b");
        assert!(ranked[1].pay_down);
    }

    #[test]
    fn a_benchmark_is_a_fraction_in_zero_to_one() {
        let rate = |s: &str| Rate::parse(s).unwrap();
        assert_eq!(DEFAULT_INVEST_RETURN, rate("0.07"));
        assert_eq!(validate_benchmark(rate("0.07")).unwrap(), rate("0.07"));
        assert!(validate_benchmark(rate("0")).is_ok());
        assert!(validate_benchmark(rate("1")).is_ok());
        assert!(validate_benchmark(rate("7")).is_err());
        assert!(validate_benchmark(rate("-0.01")).is_err());
    }
}
