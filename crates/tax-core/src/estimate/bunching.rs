//! Itemize-vs-standard **bunching** analysis — the pure side (no I/O; the engine
//! house rule). When a household takes the standard deduction because its itemized
//! total falls just short, concentrating two years of *discretionary* charitable
//! giving into one year (itemize that year, take the standard the next) can beat
//! taking the standard both years. This module quantifies that; the estimate
//! command surfaces it. It **informs, it does not advise**.

use super::amount::{Amount, Rate};
use super::engine::{Deduction, DeductionKind};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Bunching {
    pub standard: Amount,
    pub itemized: Amount,
    /// How far the itemized total is below the standard deduction (0 when itemizing
    /// already wins) — the gap a bunch would need to clear.
    pub headroom: Amount,
    /// This year's deductible charitable giving — the discretionary category a donor
    /// can front-load (e.g. through a donor-advised fund).
    pub bunchable_charitable: Amount,
    /// Itemized total with one MORE year's charitable bunched into this year.
    pub bunched_itemized: Amount,
    /// True when bunching next year's charitable into this year would flip this year
    /// from the standard deduction to itemizing (and is worth suggesting).
    pub suggested: bool,
    /// Approximate multi-year tax saved by the bunch-then-standard pattern: the
    /// itemized deduction otherwise lost under the standard floor, recovered — the
    /// bunched itemized excess over the standard deduction, times the marginal rate.
    pub two_year_saving: Amount,
}

/// Analyze whether **bunching** two years of discretionary charitable giving into
/// one (itemize that year, take the standard the next) beats taking the standard
/// both years. v0 treats **charitable** as the bunchable category (the classic
/// donor-advised-fund play) and approximates the doubled year as this year's
/// itemized plus one more year's deductible charitable; SALT and mortgage interest
/// are recurring, not bunchable, and elective medical timing is not modeled.
pub fn analyze(deduction: &Deduction, marginal: Rate) -> Bunching {
    let standard = deduction.standard;
    let itemized = deduction.itemized.total;
    let charitable = deduction.itemized.charitable_deductible;
    let headroom = (standard - itemized).clamp_low();
    let bunched_itemized = itemized + charitable;
    // Only worth suggesting when the household is actually taking the standard, has
    // charitable giving to move, and doubling it would clear the standard.
    let suggested = deduction.chosen == DeductionKind::Standard
        && charitable.is_positive()
        && bunched_itemized > standard;
    let two_year_saving = if suggested {
        marginal.apply((bunched_itemized - standard).clamp_low())
    } else {
        Amount::ZERO
    };
    Bunching {
        standard,
        itemized,
        headroom,
        bunchable_charitable: charitable,
        bunched_itemized,
        suggested,
        two_year_saving,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::estimate::engine::compute;
    use crate::estimate::params::Params;
    use crate::estimate::scenario::Scenario;

    fn deduction(json: &str) -> Deduction {
        let params = Params::load(2026).unwrap();
        let scenario: Scenario = serde_json::from_str(json).unwrap();
        compute(&params, &scenario, "2026-01-01").deduction
    }

    #[test]
    fn bunching_is_suggested_when_doubling_charitable_clears_the_standard() {
        // Recurring SALT + mortgage put itemized just under the ~$30k MFJ standard;
        // one year's charitable alone doesn't itemize, but two years does.
        let d = deduction(
            r#"{ "schema":"estimate-scenario/v1","filing_status":"mfj","wages":"260000",
                 "itemized":{"salt_paid":"10000","mortgage_interest":"9000","charitable":"9000"} }"#,
        );
        assert_eq!(d.chosen, DeductionKind::Standard); // one year falls short
        let marginal = Rate::parse("0.24").unwrap();
        let b = analyze(&d, marginal);
        assert!(b.suggested);
        assert!(b.bunched_itemized > b.standard);
        assert!(b.two_year_saving.is_positive());
        // Saving = (bunched itemized − standard) × marginal.
        assert_eq!(
            b.two_year_saving,
            marginal.apply(b.bunched_itemized - b.standard)
        );
    }

    #[test]
    fn no_suggestion_when_already_itemizing() {
        let d = deduction(
            r#"{ "schema":"estimate-scenario/v1","filing_status":"mfj","wages":"260000",
                 "itemized":{"salt_paid":"10000","mortgage_interest":"20000","charitable":"20000"} }"#,
        );
        assert_eq!(d.chosen, DeductionKind::Itemized);
        let b = analyze(&d, Rate::parse("0.24").unwrap());
        assert!(!b.suggested);
        assert_eq!(b.two_year_saving, Amount::ZERO);
        assert_eq!(b.headroom, Amount::ZERO); // itemizing already clears the standard
    }

    #[test]
    fn no_suggestion_when_even_two_years_falls_short() {
        // Tiny charitable can't bridge the gap; honest silence, not a bad tip.
        let d = deduction(
            r#"{ "schema":"estimate-scenario/v1","filing_status":"mfj","wages":"260000",
                 "itemized":{"charitable":"1000"} }"#,
        );
        assert_eq!(d.chosen, DeductionKind::Standard);
        let b = analyze(&d, Rate::parse("0.24").unwrap());
        assert!(!b.suggested);
        assert!(b.headroom.is_positive()); // still reports how far short it is
    }
}
