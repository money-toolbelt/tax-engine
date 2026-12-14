//! The withholding solver — the inverse of the estimate's safe-harbor output.
//!
//! The estimate says "you're short by X"; this says "add Y per remaining
//! paycheck to cover it." It serves a filer who meets the safe harbor through
//! payroll WITHHOLDING alone: § 6654(g) deems withholding paid evenly across
//! the year, so a late-year increase still covers the earlier quarters, and
//! no quarterly 1040-ES vouchers are needed.
//!
//! Pure arithmetic over [`Amount`]; the command layer supplies the target and
//! the projected withholding from a computed [`Estimate`](super::Estimate).

use super::amount::Amount;

/// What the withholding is aiming to cover.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Target {
    /// The binding safe-harbor amount — the penalty floor. Covering this with
    /// withholding means no underpayment penalty regardless of the true bill.
    SafeHarbor,
    /// The full projected liability — covering this with withholding means no
    /// balance due in April at all (the whole bill is prepaid via payroll).
    Liability,
}

impl Target {
    pub fn as_str(self) -> &'static str {
        match self {
            Target::SafeHarbor => "safe-harbor",
            Target::Liability => "liability",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Target::SafeHarbor => "safe-harbor floor",
            Target::Liability => "full projected liability",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WithholdingPlan {
    /// How much more WITHHOLDING is needed to reach the target on withholding
    /// alone. Never negative — zero when already covered.
    pub gap: Amount,
    pub on_track: bool,
    /// Remaining pay periods, if the caller supplied a count.
    pub periods_left: Option<u32>,
    /// Extra withholding per remaining paycheck to close the gap, in whole
    /// dollars rounded UP so the rounded plan never lands a few cents under
    /// the target. `None` when on track, when no period count was given, or
    /// when zero periods remain (a lump payment is the only option then).
    pub per_period_additional: Option<Amount>,
}

/// Solve for the extra withholding needed to cover `target_amount` given the
/// full-year `projected_withholding` (which already includes any planned
/// additional withholding and employer-withheld Additional Medicare Tax, all
/// deemed paid evenly).
pub fn solve(
    target_amount: Amount,
    projected_withholding: Amount,
    periods_left: Option<u32>,
) -> WithholdingPlan {
    let gap = (target_amount - projected_withholding).clamp_low();
    let on_track = gap.is_zero();
    let per_period_additional = match periods_left {
        Some(n) if !on_track && n > 0 => Some(per_period(gap, n)),
        _ => None,
    };
    WithholdingPlan {
        gap,
        on_track,
        periods_left,
        per_period_additional,
    }
}

/// Split a positive gap across `n` pay periods: ceiling-divide the cents, then
/// round each period UP to a whole dollar. Both roundings go up, so `n` times
/// the per-period figure always meets or slightly exceeds the gap — the plan
/// can overshoot the safe harbor by a few dollars but never fall under it.
fn per_period(gap: Amount, n: u32) -> Amount {
    let cents = gap.cents();
    let n = n as i64;
    let ceil = (cents + n - 1) / n;
    Amount::from_cents(ceil).round_up_dollar()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn amt(s: &str) -> Amount {
        Amount::parse(s).unwrap()
    }

    #[test]
    fn on_track_when_withholding_meets_the_target() {
        let plan = solve(amt("47448.50"), amt("48000"), Some(6));
        assert!(plan.on_track);
        assert_eq!(plan.gap, Amount::ZERO);
        assert_eq!(plan.per_period_additional, None);
    }

    #[test]
    fn exactly_meeting_the_target_is_on_track() {
        let plan = solve(amt("47448.50"), amt("47448.50"), Some(6));
        assert!(plan.on_track);
        assert_eq!(plan.gap, Amount::ZERO);
    }

    #[test]
    fn short_spreads_the_gap_over_remaining_paychecks() {
        // Short by $6,000 over 6 paychecks → $1,000 each.
        let plan = solve(amt("47448.50"), amt("41448.50"), Some(6));
        assert!(!plan.on_track);
        assert_eq!(plan.gap, amt("6000"));
        assert_eq!(plan.per_period_additional, Some(amt("1000")));
    }

    #[test]
    fn per_period_rounds_up_so_the_plan_never_lands_under() {
        // Short by $1,000 over 7 paychecks: 1000/7 = 142.857..., ceil to the
        // cent is 142.86, rounded up to a whole dollar is 143. 7 × 143 = 1001,
        // which covers the gap rather than leaving a few cents short.
        let plan = solve(amt("1000"), amt("0"), Some(7));
        let per = plan.per_period_additional.unwrap();
        assert_eq!(per, amt("143"));
        let covered = Amount::from_cents(per.cents() * 7);
        assert!(covered >= plan.gap, "{covered} must cover {}", plan.gap);
    }

    #[test]
    fn short_without_a_period_count_reports_the_gap_but_no_per_period() {
        let plan = solve(amt("47448.50"), amt("40000"), None);
        assert!(!plan.on_track);
        assert_eq!(plan.gap, amt("7448.50"));
        assert_eq!(plan.per_period_additional, None);
    }

    #[test]
    fn zero_periods_left_yields_no_per_period_only_a_lump_gap() {
        let plan = solve(amt("47448.50"), amt("40000"), Some(0));
        assert!(!plan.on_track);
        assert_eq!(plan.gap, amt("7448.50"));
        assert_eq!(plan.per_period_additional, None);
    }
}
