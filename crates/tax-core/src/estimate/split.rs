//! The `tax estimate --split` mode: one married-filing-jointly return over the
//! combined figures vs two married-filing-separately returns, one per spouse.
//!
//! This module **owns the whole comparison** — which three returns to run, the
//! cheaper verdict, the top-level-vs-split divergence, and the mode's advisory
//! caveats — so the command shell only projects an [`SplitAnalysis`] to JSON and
//! the caveat catalog lives beside the engine's warning catalog, unit-tested
//! here rather than only through a CLI binary test.

use crate::error::CliError;

use super::amount::{Amount, Rate};
use super::engine::{compute_as, divergences, DivergentFigure, Estimate, SplitComparison};
use super::params::Params;
use super::scenario::Scenario;
use super::FilingStatus;

/// One advisory attached to the filing-status comparison **as a whole** — as
/// opposed to a per-return engine `warning`. `code` is stable for machine
/// consumers; `figures` is non-empty only for the divergence caveat, carrying
/// the machine-readable list of disagreeing joint figures.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SplitCaveat {
    pub code: &'static str,
    pub message: String,
    pub figures: Vec<DivergentFigure>,
}

impl SplitCaveat {
    fn new(code: &'static str, message: impl Into<String>) -> SplitCaveat {
        SplitCaveat {
            code,
            message: message.into(),
            figures: Vec::new(),
        }
    }
}

/// Where one return's ordinary bracket ladder stops: the bracket its last
/// ordinary dollar lands in, and the room left before the next one. Ordinary
/// taxable income only — preferential income (qualified dividends, long-term
/// gains) stacks on top through its own 0/15/20 bands and does not move it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LadderTop {
    /// The top bracket's rate — the return's marginal ordinary rate.
    pub rate: Rate,
    /// Ordinary taxable income: where the ladder stops.
    pub ordinary_income: Amount,
    /// The top bracket's floor.
    pub bracket_from: Amount,
    /// The top bracket's ceiling; `None` in the unbounded top bracket.
    pub bracket_up_to: Option<Amount>,
    /// Ordinary income that still fits in the top bracket before the next
    /// one starts; `None` in the unbounded top bracket.
    pub room_in_bracket: Option<Amount>,
    /// The next bracket's rate; `None` in the unbounded top bracket.
    pub next_rate: Option<Rate>,
}

impl LadderTop {
    /// The top of `e`'s ordinary ladder under its own filing status: the last
    /// slice of the ladder the engine computed, plus the next rate from
    /// [`Params::next_ordinary_rate`]. `None` when the return has no ordinary
    /// taxable income, so there is no ladder.
    pub fn of(params: &Params, e: &Estimate) -> Option<LadderTop> {
        let last = e.tax.ordinary_bands.last()?;
        let next_rate = params.next_ordinary_rate(e.filing_status, e.tax.ordinary_income);
        Some(LadderTop {
            rate: last.rate,
            ordinary_income: e.tax.ordinary_income,
            bracket_from: last.from,
            bracket_up_to: last.up_to,
            room_in_bracket: last
                .up_to
                .map(|top| (top - e.tax.ordinary_income).clamp_low()),
            next_rate: last.up_to.and(next_rate),
        })
    }
}

/// The complete `--split` analysis: the three computed returns, the verdict, the
/// (possibly empty) top-level-vs-split divergence, and the comparison-level
/// caveats. The command shell renders this; it makes no tax judgements itself.
#[derive(Debug, Clone)]
pub struct SplitAnalysis {
    pub mfj: Estimate,
    pub mfs_a: Estimate,
    pub mfs_b: Estimate,
    pub comparison: SplitComparison,
    /// Where each return's ordinary ladder tops out, in `[mfj, mfs_a, mfs_b]`
    /// order; `None` for a return with no ordinary taxable income.
    pub tops: [Option<LadderTop>; 3],
    /// Joint figures on which the scenario's optional top-level figures disagree
    /// with the split (empty when they agree or were never supplied).
    pub divergences: Vec<DivergentFigure>,
    pub caveats: Vec<SplitCaveat>,
}

impl SplitAnalysis {
    /// Run the comparison for a scenario. A usage error when the scenario has no
    /// `filing_split` (the mode has nothing to compare) or a spouse figure is
    /// invalid.
    pub fn of(
        params: &Params,
        scenario: &Scenario,
        as_of: &str,
    ) -> Result<SplitAnalysis, CliError> {
        let split = scenario.filing_split.as_ref().ok_or_else(|| {
            CliError::Usage(
                "`--split` needs a `filing_split` (spouse_a / spouse_b) in the scenario — \
                 see the split example in docs/estimation.md"
                    .to_string(),
            )
        })?;

        // Each side is validated + date-canonicalized, then computed under its
        // own status. The split is the single owner of each side's status.
        let [(mfj_f, mfj_st), (a_f, a_st), (b_f, b_st)] = split.returns()?;
        let mfj = compute_as(params, &mfj_f, mfj_st, as_of);
        let mfs_a = compute_as(params, &a_f, a_st, as_of);
        let mfs_b = compute_as(params, &b_f, b_st, as_of);
        let comparison = SplitComparison::of(&mfj, &mfs_a, &mfs_b);
        let tops = [&mfj, &mfs_a, &mfs_b].map(|e| LadderTop::of(params, e));

        // The `filing_split` is the household's single source of truth; the
        // top-level figures are optional. Only when they were actually supplied
        // do we compute them as their own joint return and flag any figure on
        // which they disagree — so a split-only scenario raises nothing.
        let divergences = if scenario.figures.is_empty() {
            Vec::new()
        } else {
            let top_level_mfj = compute_as(params, &scenario.figures, FilingStatus::Mfj, as_of);
            divergences(&top_level_mfj, &mfj)
        };

        let caveats = caveats(&divergences);
        Ok(SplitAnalysis {
            mfj,
            mfs_a,
            mfs_b,
            comparison,
            tops,
            divergences,
            caveats,
        })
    }
}

/// The comparison-level caveat catalog — the tax-domain knowledge that belongs
/// beside the engine's warning catalog, not hand-built in the command shell.
fn caveats(divergences: &[DivergentFigure]) -> Vec<SplitCaveat> {
    let mut caveats = vec![
        SplitCaveat::new(
            "idr_payment",
            "Filing MFJ recertifies any income-driven student-loan repayment (IDR/IBR) plan on \
             your JOINT income, which can raise the monthly payment — a real cost this tax \
             comparison does not include. If a spouse's loans are on IDR, weigh that payment \
             increase against the tax difference above.",
        ),
        SplitCaveat::new(
            "split_is_your_allocation",
            "The separate returns use the per-spouse figures you entered in `filing_split`; \
             income and deductions are assigned as written, not auto-split. Community-property \
             states reallocate income between spouses — this does not.",
        ),
        SplitCaveat::new(
            "mfs_lost_benefits",
            "MFS bars or shrinks items beyond the ones computed here — the student-loan interest \
             deduction is barred, and some credits and the § 469 rental-loss allowance are reduced \
             or lost — so a small MFS tax win can be outweighed by them.",
        ),
    ];

    if !divergences.is_empty() {
        let labels: Vec<&str> = divergences.iter().map(|d| d.label()).collect();
        caveats.push(SplitCaveat {
            code: "top_level_figures_diverge",
            message: format!(
                "The top-level scenario figures and the `filing_split` sum produce different joint \
                 returns — they differ in {}. `tax estimate --split` answers from the \
                 `filing_split`, which is the source of truth; the top-level figures are only used \
                 by `tax estimate` (without --split). Reconcile the two so both commands agree, or \
                 drop the top-level figures.",
                labels.join(", ")
            ),
            figures: divergences.to_vec(),
        });
    }
    caveats
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::estimate::engine::Cheaper;
    use crate::estimate::params::Params;

    fn params() -> Params {
        Params::load(2026).unwrap()
    }

    fn scenario(json: &str) -> Scenario {
        serde_json::from_str(json).unwrap()
    }

    #[test]
    fn missing_filing_split_is_a_usage_error() {
        let s = scenario(r#"{ "schema": "estimate-scenario/v1", "filing_status": "mfj" }"#);
        let err = SplitAnalysis::of(&params(), &s, "2026-01-01").unwrap_err();
        assert_eq!(err.exit_code(), 2);
        assert!(err.to_string().contains("filing_split"), "{err}");
    }

    #[test]
    fn a_split_only_scenario_carries_the_static_caveats_and_no_divergence() {
        let s = scenario(
            r#"{
              "schema": "estimate-scenario/v1",
              "filing_status": "mfj",
              "filing_split": {
                "spouse_a": { "wages": "40000" },
                "spouse_b": { "wages": "200000" }
              }
            }"#,
        );
        let a = SplitAnalysis::of(&params(), &s, "2026-01-01").unwrap();
        let codes: Vec<&str> = a.caveats.iter().map(|c| c.code).collect();
        assert_eq!(
            codes,
            vec![
                "idr_payment",
                "split_is_your_allocation",
                "mfs_lost_benefits"
            ]
        );
        assert!(a.divergences.is_empty());
        // A real three-return comparison with a verdict.
        assert_eq!(
            a.comparison.mfs_combined,
            a.mfs_a.total_liability + a.mfs_b.total_liability
        );
    }

    #[test]
    fn supplied_top_level_figures_that_disagree_add_a_typed_divergence_caveat() {
        // Top-level wages (300k) disagree with the split sum (240k).
        let s = scenario(
            r#"{
              "schema": "estimate-scenario/v1",
              "filing_status": "mfj",
              "wages": "300000",
              "filing_split": {
                "spouse_a": { "wages": "40000" },
                "spouse_b": { "wages": "200000" }
              }
            }"#,
        );
        let a = SplitAnalysis::of(&params(), &s, "2026-01-01").unwrap();
        assert!(a.divergences.contains(&DivergentFigure::Agi));
        let diverge = a
            .caveats
            .iter()
            .find(|c| c.code == "top_level_figures_diverge")
            .expect("divergence caveat");
        assert_eq!(diverge.figures, a.divergences);
    }

    #[test]
    fn each_return_tops_out_in_its_own_ladder() {
        // Synthetic: one high earner, one low earner. The separate returns
        // use the MFS table, so the high earner tops out higher alone than the
        // household does jointly.
        let s = scenario(
            r#"{
              "schema": "estimate-scenario/v1",
              "filing_status": "mfj",
              "filing_split": {
                "spouse_a": { "wages": "40000" },
                "spouse_b": { "wages": "200000" }
              }
            }"#,
        );
        let a = SplitAnalysis::of(&params(), &s, "2026-01-01").unwrap();
        for (top, e) in a.tops.iter().zip([&a.mfj, &a.mfs_a, &a.mfs_b]) {
            let top = top.as_ref().expect("every return has ordinary income");
            // The top bracket's rate is the engine's marginal ordinary rate.
            assert_eq!(Some(top.rate), e.tax.marginal_ordinary_rate);
            assert_eq!(top.ordinary_income, e.tax.ordinary_income);
            let up_to = top.bracket_up_to.expect("none reach the top bracket");
            assert_eq!(top.room_in_bracket, Some(up_to - top.ordinary_income));
            assert!(top.next_rate.expect("a next bracket") > top.rate);
            assert!(top.bracket_from <= top.ordinary_income);
        }
        let [mfj, low, high] = &a.tops;
        let rate = |t: &Option<LadderTop>| t.as_ref().unwrap().rate;
        assert!(rate(low) < rate(high));
        // Exact rungs: the low earner stops in 12% with 22% next.
        let low = low.as_ref().unwrap();
        assert_eq!(low.rate.to_string(), "0.12");
        assert_eq!(
            low.next_rate.map(|r| r.to_string()).as_deref(),
            Some("0.22")
        );
        assert!(rate(mfj) < rate(high));
    }

    #[test]
    fn the_unbounded_top_bracket_has_no_room_or_next_rate() {
        let s = scenario(
            r#"{
              "schema": "estimate-scenario/v1",
              "filing_status": "mfj",
              "filing_split": {
                "spouse_a": { "wages": "5000000" },
                "spouse_b": { "wages": "0" }
              }
            }"#,
        );
        let a = SplitAnalysis::of(&params(), &s, "2026-01-01").unwrap();
        let top = a.tops[1].as_ref().unwrap();
        assert_eq!(top.bracket_up_to, None);
        assert_eq!(top.room_in_bracket, None);
        assert_eq!(top.next_rate, None);
        // A spouse with no ordinary taxable income has no ladder.
        assert_eq!(a.tops[2], None);
    }

    #[test]
    fn medical_bunching_makes_the_verdict_mfs() {
        let s = scenario(
            r#"{
              "schema": "estimate-scenario/v1",
              "filing_status": "mfj",
              "filing_split": {
                "spouse_a": { "wages": "40000", "itemized": { "medical_paid": "30000" } },
                "spouse_b": { "wages": "40000" }
              }
            }"#,
        );
        let a = SplitAnalysis::of(&params(), &s, "2026-01-01").unwrap();
        assert_eq!(a.comparison.cheaper, Cheaper::Mfs);
    }
}
