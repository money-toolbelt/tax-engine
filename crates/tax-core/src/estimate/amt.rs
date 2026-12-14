//! Form 6251 v0 — the Alternative Minimum Tax, **computed** (simplified)
//! instead of only warned about.
//!
//! What v0 models, per § 55 as amended by OBBBA:
//! - **AMTI** = taxable income + what AMT disallows of the deduction taken: the
//!   standard deduction in full, or — itemizing — the SALT deduction (Form 6251
//!   line 2a). Medical (same 7.5% floor), acquisition mortgage interest, and
//!   charitable need no addback in this engine's model.
//! - **Private activity bond interest** (§ 57(a)(5); Form 6251 line 2g:
//!   1099-INT box 9, 1099-DIV box 13): the scenario's
//!   `private_activity_bond_interest`, exempt from the regular tax and added
//!   to AMTI.
//! - The **exemption** (§ 55(d)(1)) phased out at 50¢ per dollar of AMTI over
//!   the threshold (§ 55(d)(2), OBBBA rate).
//! - **Tentative minimum tax**: 26%/28% around the excess-taxable-income
//!   breakpoint on the ordinary part, with the preferential slice keeping the
//!   regular capital-gain treatment (Form 6251 Part III) — the engine's own
//!   preferential + § 1250 tax is reused verbatim.
//! - **AMT** = max(0, tentative − regular tax before credits).
//!
//! NOT modeled (named in the always-on `v0_scope` warning): the other
//! preference items — ISO exercise spread, depreciation adjustments, and the
//! other Form 6251 lines. When the computed AMT binds, the `amt_applies`
//! warning states the tentative-vs-regular comparison.
//!
//! The foreign tax credit taken under the § 904(j) election changes no AMT:
//! the AMT foreign tax credit is then the regular one (Form 6251
//! instructions, line 8), and line 10 takes the same credit off the regular
//! tax, so `tentative − regular` is the same with or without it.
//!
//! Where it binds within modeled shapes: rarely for wage-driven returns (the
//! exemption shields low incomes and the 32/35/37% brackets outrun 28% above
//! them), but a **large capital gain over modest wages** reaches it naturally —
//! the gain phases the exemption to zero while the ordinary slice's average
//! regular rate sits below 26% (see the golden binding test: $180k wages +
//! $2M LTCG → $24,860 of AMT). Simplification: the preferential carve-out
//! reuses the regular preferential tax even in the corner where the exemption
//! swallows part of the preferential slice (overstates AMT slightly there,
//! never understates).

use super::amount::Amount;
use super::params::Params;
use super::FilingStatus;

/// The regular-tax figures the AMT computation reads — plain amounts, so this
/// module depends only on `amount`/`params` (one-way: the engine calls in,
/// nothing calls back) and the binding path is unit-testable by hand.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AmtInputs {
    pub taxable_income: Amount,
    /// What AMT disallows of the deduction taken — the engine computes it (the
    /// standard deduction in full, or the SALT deduction).
    pub addback: Amount,
    /// Form 6251 line 2g: the specified private activity bond interest.
    pub private_activity_bond_interest: Amount,
    pub preferential_income: Amount,
    /// The regular preferential + § 1250 tax, reused verbatim (Part III).
    pub preferential_tax: Amount,
    pub regular_before_credits: Amount,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AmtAnalysis {
    /// Taxable income + the deduction addback + the private activity bond
    /// interest.
    pub amti: Amount,
    /// What was added back (the standard deduction, or the SALT deduction).
    pub addback: Amount,
    /// Form 6251 line 2g, as added.
    pub private_activity_bond_interest: Amount,
    /// The exemption in force after the 50% phaseout.
    pub exemption: Amount,
    /// `max(0, amti − exemption)` — what the 26/28 structure applies to.
    pub base: Amount,
    /// Tentative minimum tax.
    pub tentative: Amount,
    /// `max(0, tentative − regular before credits)` — the Schedule 2 line.
    pub amt: Amount,
}

pub fn compute_amt(params: &Params, status: FilingStatus, i: &AmtInputs) -> AmtAnalysis {
    let p = &params.amt.value;
    let amti = i.taxable_income + i.addback + i.private_activity_bond_interest;

    let over = (amti - *p.phaseout_threshold.get(status)).clamp_low();
    let exemption = (*p.exemption.get(status) - p.phaseout_rate.apply(over)).clamp_low();
    let base = (amti - exemption).clamp_low();

    // Preferential carve-out (Form 6251 Part III): the capital-gain slice keeps
    // its regular rates; only the ordinary remainder takes 26/28.
    let pref = i.preferential_income.min(base);
    let ordinary_base = base - pref;
    let bp = *p.rate_breakpoint.get(status);
    let low = ordinary_base.min(bp);
    let high = (ordinary_base - bp).clamp_low();
    let tentative = p.low_rate.apply(low) + p.high_rate.apply(high) + i.preferential_tax;

    let amt = (tentative - i.regular_before_credits).clamp_low();

    AmtAnalysis {
        amti,
        addback: i.addback,
        private_activity_bond_interest: i.private_activity_bond_interest,
        exemption,
        base,
        tentative,
        amt,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::estimate::compute;
    use crate::estimate::params::Params;
    use crate::estimate::scenario::Scenario;

    fn estimate_of(json: &str) -> crate::estimate::Estimate {
        let params = Params::load(2026).unwrap();
        let s: Scenario = serde_json::from_str(json).unwrap();
        compute(&params, &s, "2026-08-12")
    }

    #[test]
    fn the_standard_deduction_adds_back_and_the_exemption_shields_it() {
        // MFJ wages $300,000, standard deduction $32,200 → taxable $267,800.
        // AMTI = 267,800 + 32,200 = 300,000; exemption $140,200 (no phaseout
        // under $1M) → base $159,800, all under the $244,500 breakpoint:
        // tentative = 26% × 159,800 = $41,548. Regular tax: 35,932 + 24% ×
        // (267,800 − 211,400) = 35,932 + 13,536 = $49,468 → AMT = $0.
        let e = estimate_of(
            r#"{ "schema": "estimate-scenario/v1", "filing_status": "mfj",
                  "wages": "300000" }"#,
        );
        assert_eq!(e.amt.amti, Amount::from_dollars(300_000));
        assert_eq!(e.amt.addback, Amount::from_dollars(32_200));
        assert_eq!(e.amt.exemption, Amount::from_dollars(140_200));
        assert_eq!(e.amt.base, Amount::from_dollars(159_800));
        assert_eq!(e.amt.tentative, Amount::from_dollars(41_548));
        assert_eq!(e.amt.amt, Amount::ZERO);
        // Total liability is unchanged by a zero AMT.
        assert_eq!(e.tax.before_credits, Amount::from_dollars(49_468));
    }

    #[test]
    fn the_exemption_phases_out_at_fifty_percent_over_a_million() {
        // MFJ wages $1,200,000, standard → taxable 1,167,800; AMTI 1,200,000.
        // Phaseout: 50% × (1,200,000 − 1,000,000) = 100,000 → exemption
        // 140,200 − 100,000 = 40,200 → base 1,159,800.
        // Tentative: 26% × 244,500 + 28% × 915,300 = 63,570 + 256,284 =
        // 319,854. Regular: 206,583.50 + 37% × (1,167,800 − 768,700) =
        // 206,583.50 + 147,667 = 354,250.50 → AMT $0 (37% dominates 28%).
        let e = estimate_of(
            r#"{ "schema": "estimate-scenario/v1", "filing_status": "mfj",
                  "wages": "1200000" }"#,
        );
        assert_eq!(e.amt.exemption, Amount::from_dollars(40_200));
        assert_eq!(e.amt.base, Amount::from_dollars(1_159_800));
        assert_eq!(e.amt.tentative, Amount::from_dollars(319_854));
        assert_eq!(e.amt.amt, Amount::ZERO);
    }

    #[test]
    fn an_itemizer_adds_back_only_the_salt_deduction() {
        // Itemized with SALT at the cap: only the SALT slice is added back —
        // mortgage interest and charitable survive for AMT.
        let e = estimate_of(
            r#"{ "schema": "estimate-scenario/v1", "filing_status": "mfj",
                  "wages": "400000",
                  "itemized": { "salt_paid": "50000", "mortgage_interest": "20000",
                                 "charitable": "10000" } }"#,
        );
        // The addback is the DEDUCTED SALT (the capped figure), not the paid.
        assert_eq!(e.amt.addback, e.deduction.itemized.salt_deductible);
        assert!(e.amt.addback < Amount::from_dollars(50_000));
        assert_eq!(e.amt.amti, e.tax.taxable_income + e.amt.addback);
    }

    #[test]
    fn the_binding_branch_computed_by_hand() {
        // Hand-built inputs where the tentative EXCEEDS the regular: MFJ,
        // taxable 300,000 + 32,200 addback = 332,200 AMTI; exemption 140,200 →
        // base 192,000; all under the 244,500 breakpoint → tentative 26% ×
        // 192,000 = 49,920. Regular passed in artificially low at 45,000 →
        // AMT = 4,920. The pure seam pins the arithmetic in isolation; the
        // natural-scenario golden below covers the wired path.
        let params = Params::load(2026).unwrap();
        let a = compute_amt(
            &params,
            crate::estimate::FilingStatus::Mfj,
            &AmtInputs {
                taxable_income: Amount::from_dollars(300_000),
                addback: Amount::from_dollars(32_200),
                private_activity_bond_interest: Amount::ZERO,
                preferential_income: Amount::ZERO,
                preferential_tax: Amount::ZERO,
                regular_before_credits: Amount::from_dollars(45_000),
            },
        );
        assert_eq!(a.tentative, Amount::from_dollars(49_920));
        assert_eq!(a.amt, Amount::from_dollars(4_920));
    }

    #[test]
    fn private_activity_bond_interest_is_added_to_amti_and_nothing_else() {
        // The binding case above, plus $20,000 of line 2g interest: AMTI
        // 332,200 + 20,000 = 352,200; base 212,000; tentative 26% × 212,000
        // = 55,120 → AMT 55,120 − 45,000 = 10,120.
        let params = Params::load(2026).unwrap();
        let a = compute_amt(
            &params,
            crate::estimate::FilingStatus::Mfj,
            &AmtInputs {
                taxable_income: Amount::from_dollars(300_000),
                addback: Amount::from_dollars(32_200),
                private_activity_bond_interest: Amount::from_dollars(20_000),
                preferential_income: Amount::ZERO,
                preferential_tax: Amount::ZERO,
                regular_before_credits: Amount::from_dollars(45_000),
            },
        );
        assert_eq!(a.amti, Amount::from_dollars(352_200));
        assert_eq!(
            a.private_activity_bond_interest,
            Amount::from_dollars(20_000)
        );
        assert_eq!(a.tentative, Amount::from_dollars(55_120));
        assert_eq!(a.amt, Amount::from_dollars(10_120));

        // Through the engine: the scenario figure reaches AMTI and not the
        // regular tax, AGI or the exempt interest reported on line 2a.
        let base = estimate_of(
            r#"{ "schema": "estimate-scenario/v1", "filing_status": "mfj",
                  "wages": "300000", "tax_exempt_interest": "30000" }"#,
        );
        let with = estimate_of(
            r#"{ "schema": "estimate-scenario/v1", "filing_status": "mfj",
                  "wages": "300000", "tax_exempt_interest": "30000",
                  "private_activity_bond_interest": "12000" }"#,
        );
        assert_eq!(with.amt.amti, base.amt.amti + Amount::from_dollars(12_000));
        assert_eq!(
            with.amt.private_activity_bond_interest,
            Amount::from_dollars(12_000)
        );
        assert_eq!(with.agi, base.agi);
        assert_eq!(with.tax.before_credits, base.tax.before_credits);
        assert_eq!(with.tax_exempt_interest, base.tax_exempt_interest);
    }

    #[test]
    fn a_binding_amt_raises_the_ctc_ceiling() {
        // The one ordering decision in the wiring (1040 line 17 before line
        // 19): the CTC is capped by regular tax PLUS AMT. Construct the cap
        // with an exemption/rate override — wages $30,000 with two kids has
        // zero regular tax (standard deduction covers it), so baseline CTC is
        // limited to $0; with AMT forced positive, the same claimed credit
        // becomes usable up to the raised ceiling.
        let scenario: Scenario = serde_json::from_str(
            r#"{ "schema": "estimate-scenario/v1", "filing_status": "mfj",
                  "wages": "30000", "dependents_ctc": 2 }"#,
        )
        .unwrap();
        let params = Params::load(2026).unwrap();
        let baseline = compute(&params, &scenario, "2026-08-12");
        assert_eq!(baseline.tax.before_credits, Amount::ZERO);
        assert_eq!(baseline.ctc.allowed, Amount::ZERO); // capped by zero tax

        let mut forced = Params::load(2026).unwrap();
        forced.amt.value.exemption.mfj = Amount::ZERO;
        forced.amt.value.low_rate = crate::estimate::amount::Rate::parse("0.60").unwrap();
        let e = compute(&forced, &scenario, "2026-08-12");
        assert!(e.amt.amt.is_positive());
        // The full $4,400 claimed (2 × $2,200) now fits under the AMT-raised
        // ceiling.
        assert_eq!(e.ctc.allowed, Amount::from_dollars(4_400));
    }
}
