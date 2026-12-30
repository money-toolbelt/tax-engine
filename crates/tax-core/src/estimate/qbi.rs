//! **§ 199A** — the qualified business income deduction for each Schedule C
//! business (Form 8995 / 8995-A), after Schedule SE and before taxable
//! income.
//!
//! Per business:
//!
//! - Qualified business income: line 31 less the business's share of the
//!   § 164(f) deduction (Treas. Reg. § 1.199A-3(b)(1)(vi)). The
//!   self-employed health insurance and retirement deductions reduce it
//!   too; neither is modeled.
//! - A specified service trade or business (`sstb`, § 199A(d)(2)) counts
//!   in full below the threshold, phases out over the phase-in range, and
//!   counts not at all above it (§ 199A(d)(3)).
//! - A business at a loss offsets the others' income in proportion to it
//!   (Treas. Reg. § 1.199A-1(d)(2)(iii)), and its W-2 wages and property do
//!   not count. A net loss for the return carries forward
//!   (§ 199A(c)(2)); the engine names it, and does not read one in.
//! - Above the threshold, 20% of the income is limited to the greater of
//!   50% of the W-2 wages or 25% of them plus 2.5% of the unadjusted basis
//!   of the business's property (§ 199A(b)(2)(B)), phased in over the range
//!   (§ 199A(b)(3)(B)). W-2 wages are line 26; the property is the equipment
//!   in service at year end within its depreciable period (ten years for
//!   five- and seven-year property, § 199A(b)(6)(B)), at its cost before
//!   § 179 and bonus.
//!
//! The deduction is the sum, capped at 20% of taxable income less net
//! capital gain (§ 199A(a)(1)(B)). From 2026 it is at least the minimum
//! deduction when the active businesses' income is at least the minimum
//! income (§ 199A(i), as added by P.L. 119-21 § 70105), which assumes
//! material participation, as the Schedule C loss does. Rental income, REIT
//! dividends and publicly traded partnership income are not modeled.
//!
//! Pure: no clock, no I/O.

use super::amount::{Amount, Rate};
use super::equipment::Method;
use super::params::Qbi as Params;
use super::schedule_c::ScheduleC;
use super::schedule_se::ScheduleSe;
use super::FilingStatus;

/// Years property stays in the § 199A(b)(6)(B) depreciable period, for
/// five- and seven-year property: the later of ten years and the recovery
/// period's end.
const DEPRECIABLE_PERIOD_YEARS: i64 = 10;

/// One business's § 199A figures.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct QbiBusiness {
    /// Its index in the scenario's `businesses`.
    pub index: usize,
    pub sstb: bool,
    /// The share of a specified service business counted (all of any
    /// other): 1 − the phase-in fraction.
    pub applicable_share: Rate,
    /// Line 31 less its share of the § 164(f) deduction, times
    /// `applicable_share`.
    pub qbi: Amount,
    /// Line 26, times `applicable_share`.
    pub w2_wages: Amount,
    /// The unadjusted basis of its qualified property, times
    /// `applicable_share`.
    pub ubia: Amount,
    /// `qbi` after the other businesses' losses are netted against it.
    pub netted_qbi: Amount,
    /// The greater of 50% of `w2_wages` and 25% of them plus 2.5% of
    /// `ubia`; `None` at or below the threshold.
    pub wage_limit: Option<Amount>,
    /// 20% of `netted_qbi`, after the wage limit as phased in.
    pub component: Amount,
    /// Its share of the return's deduction.
    pub deduction: Amount,
}

/// The return's § 199A deduction.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct QbiDeduction {
    /// Taxable income before the deduction (§ 199A(e)(1)).
    pub taxable_income: Amount,
    pub threshold: Amount,
    pub phase_in_range: Amount,
    /// Taxable income over the threshold.
    pub over_threshold: Amount,
    /// Qualified dividends and net capital gain (§ 199A(a)(1)(B)).
    pub net_capital_gain: Amount,
    pub businesses: Vec<QbiBusiness>,
    /// Every business's `component`.
    pub combined: Amount,
    /// 20% of `taxable_income − net_capital_gain`.
    pub income_cap: Amount,
    /// `true` when the § 199A(i) minimum set the deduction.
    pub minimum_applied: bool,
    /// Form 1040 line 13.
    pub deduction: Amount,
    /// A net loss for the return, carried to next year (§ 199A(c)(2)).
    pub loss_carryforward: Amount,
}

/// What the deduction reads beyond the Schedule C and SE figures.
pub struct Inputs<'a> {
    pub params: &'a Params,
    pub status: FilingStatus,
    pub year: i64,
    /// AGI less the standard or itemized deduction.
    pub taxable_income: Amount,
    pub net_capital_gain: Amount,
}

/// The return's § 199A deduction (zero without a business).
pub fn compute(c: &ScheduleC, se: &ScheduleSe, sstb: &[bool], i: &Inputs) -> QbiDeduction {
    let p = i.params;
    let threshold = *p.threshold.get(i.status);
    let range = *p.phase_in_range.get(i.status);
    let taxable_income = i.taxable_income.clamp_low();
    let over_threshold = (taxable_income - threshold).clamp_low();
    // The phase-in fraction, `over / range`, at most one.
    let over = over_threshold.min(range);
    let applicable = |is_sstb: bool| -> Rate {
        if is_sstb && over_threshold.is_positive() {
            Rate::from_millionths(1_000_000 - over.scaled(1_000_000, range.cents()).cents())
        } else {
            Rate::from_millionths(1_000_000)
        }
    };

    let mut rows: Vec<QbiBusiness> = Vec::with_capacity(c.businesses.len());
    for b in &c.businesses {
        let owner_profits: Amount = c
            .businesses
            .iter()
            .filter(|x| x.owner == b.owner && x.net_profit.is_positive())
            .map(|x| x.net_profit)
            .sum();
        let se_deduction = se
            .business_share(b.owner, b.net_profit, owner_profits)
            .map_or(Amount::ZERO, |(_, d)| d);
        let is_sstb = sstb.get(b.index).copied().unwrap_or(false);
        let share = applicable(is_sstb);
        let wages = b
            .lines
            .iter()
            .find(|(line, _)| *line == "26")
            .map_or(Amount::ZERO, |(_, a)| *a);
        let ubia: Amount = c
            .equipment
            .assets
            .iter()
            .filter(|a| a.asset.business == b.index)
            .filter(|a| matches!(a.method, Method::Gds | Method::AdsStraightLine))
            .filter(|a| (1..=DEPRECIABLE_PERIOD_YEARS).contains(&a.recovery_year))
            .map(|a| a.asset.business_cost)
            .sum();
        rows.push(QbiBusiness {
            index: b.index,
            sstb: is_sstb,
            applicable_share: share,
            qbi: share.apply(b.net_profit - se_deduction),
            w2_wages: share.apply(wages),
            ubia: share.apply(ubia),
            netted_qbi: Amount::ZERO,
            wage_limit: None,
            component: Amount::ZERO,
            deduction: Amount::ZERO,
        });
    }

    let total: Amount = rows.iter().map(|r| r.qbi).sum();
    let positive: Amount = rows.iter().map(|r| r.qbi.clamp_low()).sum();
    let losses = positive - total;
    if total.is_positive() {
        let rate = p.rate;
        for r in rows.iter_mut().filter(|r| r.qbi.is_positive()) {
            // Treas. Reg. § 1.199A-1(d)(2)(iii)(A): the losses, apportioned
            // by each profitable business's share of the profits.
            r.netted_qbi = r.qbi - losses.scaled(r.qbi.cents(), positive.cents());
            let tentative = rate.apply(r.netted_qbi);
            if !over_threshold.is_positive() {
                r.component = tentative;
                continue;
            }
            let half = r.w2_wages.scaled(1, 2);
            let quarter_plus =
                r.w2_wages.scaled(1, 4) + Rate::from_millionths(25_000).apply(r.ubia);
            let limit = half.max(quarter_plus);
            r.wage_limit = Some(limit);
            r.component = if limit >= tentative {
                tentative
            } else {
                // § 199A(b)(3)(B): the excess over the limit, phased in.
                tentative - (tentative - limit).scaled(over.cents(), range.cents())
            };
        }
    }

    let combined: Amount = rows.iter().map(|r| r.component).sum();
    let income_cap = p
        .rate
        .apply((taxable_income - i.net_capital_gain.clamp_low()).clamp_low());
    let mut deduction = combined.min(income_cap);
    // § 199A(i): from 2026, $400 for $1,000 of income from active
    // businesses (every Schedule C is assumed active).
    let minimum_applied =
        i.year >= 2026 && total >= p.minimum_qbi && deduction < p.minimum_deduction;
    if minimum_applied {
        deduction = p.minimum_deduction;
    }
    // Each business's share of the deduction, by its component (by its
    // netted income when only the minimum gave one).
    let weights: Vec<Amount> = if combined.is_positive() {
        rows.iter().map(|r| r.component).collect()
    } else {
        rows.iter().map(|r| r.netted_qbi).collect()
    };
    let weight: Amount = weights.iter().copied().sum();
    if weight.is_positive() {
        let mut left = deduction;
        let last = weights.iter().rposition(|w| w.is_positive());
        for (k, (r, w)) in rows.iter_mut().zip(&weights).enumerate() {
            if !w.is_positive() {
                continue;
            }
            // The last share takes the rounding, so the shares sum exactly.
            r.deduction = if Some(k) == last {
                left
            } else {
                deduction.scaled(w.cents(), weight.cents())
            };
            left = left - r.deduction;
        }
    }
    QbiDeduction {
        taxable_income,
        threshold,
        phase_in_range: range,
        over_threshold,
        net_capital_gain: i.net_capital_gain.clamp_low(),
        businesses: rows,
        combined,
        income_cap,
        minimum_applied,
        deduction,
        loss_carryforward: (-total).clamp_low(),
    }
}

#[cfg(test)]
mod tests;
