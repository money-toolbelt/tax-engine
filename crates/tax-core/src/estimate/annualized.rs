//! The annualized income installment method — Form 2210 Schedule AI,
//! § 6654(d)(2) — and the § 6654(a) penalty under both methods.
//!
//! The regular method (`engine::safe_harbor`) asks for 25% of the required
//! annual payment by each due date. Schedule AI asks instead for a share of
//! the tax on the income actually received so far, annualized: a year whose
//! income lands late owes less early, and the penalty for those early
//! quarters shrinks or disappears.
//!
//! ## Each column, in Schedule AI order (Part I)
//!
//! 1. The period's income, January 1 through 3/31, 5/31, 8/31 and 12/31
//!    (§ 6654(d)(2)(B)(i): the months ending before each due date).
//! 2. Annualized by 4, 2.4, 1.5 and 1 (lines 2–3; itemized deductions too,
//!    lines 4–6). The whole engine then runs on the annualized figures:
//!    the full standard deduction (line 7), the tax and the AMT (line 12),
//!    the surtaxes (line 14), and the credits on the annualized AGI
//!    (line 16). Line 17 is that run's net tax, never below zero.
//! 3. Line 19 = line 17 × 22.5%, 45%, 67.5%, 90% (§ 6654(d)(2)(C)(ii));
//!    line 21 = line 19 less the required installments of the earlier
//!    columns (line 20), never below zero.
//! 4. Line 22 is the regular installment; line 23 carries the part of an
//!    earlier column's regular installment the annualized one replaced, and
//!    line 24 adds the two — the § 6654(d)(2)(A)(ii) recapture of a
//!    reduction into the next installment.
//! 5. Line 25, the required installment, is the smaller of lines 21 and 24
//!    (§ 6654(d)(2)(A)(i)).
//!
//! ## Which income is dated
//!
//! A figure with a [`PeriodSeries`] in the scenario's `period_income` is
//! annualized from its own columns. The part of the figure the series does
//! not cover — and every figure without a series — is spread evenly across
//! the year. Evenly spread income annualizes back to exactly the annual
//! figure in every column (3/12 × 4 = 5/12 × 2.4 = 8/12 × 1.5 = 1), so the
//! engine passes it through untouched. With no dated income at all,
//! Schedule AI therefore reproduces the regular method exactly. The
//! analysis names every figure it spread evenly (`annualized_prorated`).
//!
//! ## The penalty
//!
//! Both methods are priced by one event walk (Form 2210 Part III and its
//! penalty worksheet): withholding is paid in four equal parts on the due
//! dates (§ 6654(g)(1)), estimated payments count when paid, a payment goes
//! to the oldest open underpayment first, and an underpayment accrues
//! simple interest at the § 6621(a)(2) rate of each day it is open, divided
//! by the days in that year, until it is paid or until April 15 of the
//! following year. The payments are what the scenario projects: the year's
//! withholding and the estimated payments it records — not the 1040-ES
//! amounts the schedule recommends.

use std::collections::VecDeque;

use crate::dates;

use super::amount::{Amount, Rate};
use super::engine::{compute_as, Estimate, SafeHarbor, Warnings};
use super::params::{Params, RateFrom, UnderpaymentPenalty};
use super::scenario::{DatedField, EstimatedPayment, HouseholdFigures};
use crate::core::time::{days_from_civil, days_in_year, iso_days};

/// One Schedule AI column.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Column {
    /// The last day of the period (`2026-03-31`).
    pub period_end: String,
    pub months: u8,
    /// Line 2: 12 ÷ `months`.
    pub factor: Rate,
    /// Line 18.
    pub applicable_pct: Rate,
    /// Line 3: the period's AGI, annualized.
    pub annualized_agi: Amount,
    /// Line 11: annualized taxable income.
    pub annualized_taxable_income: Amount,
    /// Line 17: the tax on the annualized figures, less credits, at least zero.
    pub annualized_tax: Amount,
    /// Line 19: line 17 × the applicable percentage.
    pub cumulative_target: Amount,
    /// Line 20: the required installments of the earlier columns.
    pub prior_required: Amount,
    /// Line 21: the annualized income installment.
    pub annualized_installment: Amount,
    /// Line 22: the regular installment.
    pub regular_installment: Amount,
    /// Line 23: the earlier columns' unrecaptured reduction.
    pub carried_reduction: Amount,
    /// Line 24: lines 22 + 23.
    pub regular_with_recapture: Amount,
    /// Line 25: the required installment, the smaller of lines 21 and 24.
    pub required: Amount,
    /// The period ends after the estimate's `as_of`: its income is projected.
    pub projected: bool,
}

/// How a figure entered the columns.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Basis {
    /// Every dollar of the figure is in a dated series.
    Dated,
    /// A series dates part of the figure; `undated` is spread evenly.
    PartlyDated,
    /// No dates: spread evenly across the year.
    Prorated,
}

impl Basis {
    pub fn as_str(self) -> &'static str {
        match self {
            Basis::Dated => "dated",
            Basis::PartlyDated => "partly_dated",
            Basis::Prorated => "prorated",
        }
    }
}

/// One income figure and how Schedule AI dated it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FigureBasis {
    pub field: &'static str,
    pub basis: Basis,
    /// The series' `source` (`paystub`, `trades`, `hand`), when dated.
    pub source: Option<String>,
    /// The series' `through` date, when dated.
    pub through: Option<String>,
    /// The part of the figure spread evenly (all of it when prorated).
    pub undated: Amount,
}

/// One installment under one method: Form 2210 Part III.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PenaltyRow {
    pub due: String,
    /// Line 18: the required installment.
    pub required: Amount,
    /// Payments applied to this installment by its due date.
    pub credited: Amount,
    /// Line 25: what was still owed on the due date.
    pub underpayment: Amount,
    /// The penalty that underpayment accrues until paid or `penalty_through`.
    pub penalty: Amount,
}

/// The § 6654(a) penalty under one method.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Penalty {
    pub rows: Vec<PenaltyRow>,
    pub total: Amount,
}

/// Schedule AI beside the regular method.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Annualized {
    pub columns: Vec<Column>,
    /// Every nonzero income figure and how it was dated.
    pub figures: Vec<FigureBasis>,
    pub regular: Penalty,
    pub annualized: Penalty,
    /// `regular.total − annualized.total`, at least zero.
    pub savings: Amount,
    /// Schedule AI produces a smaller penalty than the regular method.
    pub lowers_penalty: bool,
    /// The last day the penalty accrues (April 15 of the following year).
    pub penalty_through: String,
    /// § 6654(e)(1) waives the penalty under both methods.
    pub waived: bool,
    /// The verdict in one sentence, figures included.
    pub explain: String,
}

/// The four columns' required installments under the regular method — the
/// differences of the safe-harbor schedule's cumulative targets, so the two
/// analyses split the required annual payment identically (the last column
/// absorbs the rounding).
fn regular_installments(sh: &SafeHarbor) -> Vec<Amount> {
    let mut prev = Amount::ZERO;
    sh.schedule
        .iter()
        .map(|i| {
            let r = i.cumulative_required - prev;
            prev = i.cumulative_required;
            r
        })
        .collect()
}

/// The figure set Schedule AI column `i` computes tax on: every dated
/// figure replaced by its period income × `factor` plus its undated
/// remainder (which, spread evenly, annualizes back to itself). Everything
/// else passes through: evenly spread, it annualizes to the annual figure.
pub fn column_figures(figures: &HouseholdFigures, i: usize, factor: Rate) -> HouseholdFigures {
    let mut out = figures.clone();
    out.period_income = None;
    let Some(periods) = &figures.period_income else {
        return out;
    };
    for field in DatedField::ALL {
        let Some(series) = field.series(periods) else {
            continue;
        };
        let slot = field.slot_mut(&mut out);
        let undated = *slot - series.cumulative[3];
        let annualized = factor.apply(series.cumulative[i]) + undated;
        *slot = if field.floors_at_zero() {
            annualized.clamp_low()
        } else {
            annualized
        };
    }
    out
}

/// How each nonzero income figure entered the columns. The destructure is
/// exhaustive on purpose: a field added to [`HouseholdFigures`] fails to
/// compile here until someone decides whether it is income Schedule AI
/// must name.
fn figure_bases(f: &HouseholdFigures) -> Vec<FigureBasis> {
    let HouseholdFigures {
        wages,
        short_term_gains,
        long_term_gains,
        ordinary_dividends,
        interest,
        capital_gain_distributions,
        unlinked_wages,
        unlinked_short_term_gains,
        unlinked_long_term_gains,
        unlinked_ordinary_dividends,
        unlinked_interest,
        section_1231_other,
        rental_sale,
        // The Schedule E figures, read through `schedule_e_net_effective`.
        schedule_e_net: _,
        schedule_e: _,
        // Each business's profit is computed inside the engine from its
        // ledger; it is named below, spread evenly.
        businesses,
        // Schedule SE's wage-base offsets: wages already named above, not
        // income of their own.
        social_security_wages: _,
        spouse_social_security_wages: _,
        // The qualified subsets of the ordinary dividends above.
        qualified_dividends: _,
        unlinked_qualified_dividends: _,
        // Reported on 1040 line 2a, never taxed; the AMT preference inside
        // it is spread evenly, as Schedule AI Part II's adjustments are.
        tax_exempt_interest: _,
        private_activity_bond_interest: _,
        // Payments, balances, elections, deductions, credits and the
        // series themselves — not income.
        foreign_tax_paid: _,
        backup_withholding: _,
        retirement_withholding: _,
        federal_withholding_ytd: _,
        planned_additional_withholding: _,
        withholding_plan: _,
        additional_medicare_withheld: _,
        unlinked_federal_withholding_ytd: _,
        unlinked_additional_medicare_withheld: _,
        short_term_loss_carryforward: _,
        long_term_loss_carryforward: _,
        passive_loss_carryforward: _,
        real_estate_professional: _,
        rental_disposed: _,
        section_1231_losses: _,
        student_loan_interest_paid: _,
        has_401k: _,
        retirement_401k_contributed: _,
        hsa_coverage: _,
        hsa_contributed: _,
        hsa_contributed_direct: _,
        hsa_catch_up_holders: _,
        // Its conversions and distributions are income; named below.
        ira,
        itemized: _,
        credits: _,
        dependents_ctc: _,
        prior_year: _,
        estimated_payments: _,
        period_income,
    } = f;
    let periods = period_income.clone().unwrap_or_default();
    let series_of = |field: &str| {
        DatedField::ALL
            .into_iter()
            .find(|d| d.key() == field)
            .and_then(|d| d.series(&periods))
    };
    let candidates: [(&'static str, Amount); 13] = [
        ("wages", *wages),
        ("short_term_gains", *short_term_gains),
        ("long_term_gains", *long_term_gains),
        ("interest", *interest),
        ("ordinary_dividends", *ordinary_dividends),
        ("capital_gain_distributions", *capital_gain_distributions),
        ("schedule_e", f.schedule_e_net_effective()),
        ("section_1231_other", *section_1231_other),
        ("unlinked_wages", *unlinked_wages),
        ("unlinked_short_term_gains", *unlinked_short_term_gains),
        ("unlinked_long_term_gains", *unlinked_long_term_gains),
        ("unlinked_ordinary_dividends", *unlinked_ordinary_dividends),
        ("unlinked_interest", *unlinked_interest),
    ];
    let mut out = Vec::new();
    for (field, amount) in candidates {
        match series_of(field) {
            Some(s) => {
                let undated = amount - s.cumulative[3];
                out.push(FigureBasis {
                    field,
                    basis: if undated.is_zero() {
                        Basis::Dated
                    } else {
                        Basis::PartlyDated
                    },
                    source: Some(s.source.clone()),
                    through: Some(s.through.clone()),
                    undated,
                });
            }
            None if !amount.is_zero() => out.push(FigureBasis {
                field,
                basis: Basis::Prorated,
                source: None,
                through: None,
                undated: amount,
            }),
            None => {}
        }
    }
    // The sale's gain is computed inside the engine, so its size is not
    // known here — it is named, spread evenly.
    if rental_sale.is_some() {
        out.push(FigureBasis {
            field: "rental_sale",
            basis: Basis::Prorated,
            source: None,
            through: None,
            undated: Amount::ZERO,
        });
    }
    // A business's profit or loss is computed from its ledger inside the
    // engine too, and spread evenly like the sale's gain.
    if !businesses.is_empty() {
        out.push(FigureBasis {
            field: "businesses",
            basis: Basis::Prorated,
            source: None,
            through: None,
            undated: Amount::ZERO,
        });
    }
    // Likewise the taxable part of the IRA conversions and distributions
    // (Form 8606, computed inside the engine): dated in the scenario, but
    // spread evenly here.
    let ira_out = ira.as_ref().is_some_and(|i| {
        std::iter::once(&i.taxpayer)
            .chain(i.spouse.as_ref())
            .any(|h| !h.conversions.is_empty() || !h.distributions.is_empty())
    });
    if ira_out {
        out.push(FigureBasis {
            field: "ira",
            basis: Basis::Prorated,
            source: None,
            through: None,
            undated: Amount::ZERO,
        });
    }
    out
}

/// Add Schedule AI and the penalty comparison to the year's estimate:
/// `estimate.annualized` and its warnings. Each column is the plain engine
/// ([`compute_as`]) over the annualized figures, under the estimate's own
/// status and clock. `figures` are the ones the estimate was computed from.
pub fn attach(params: &Params, figures: &HouseholdFigures, as_of: &str, estimate: &mut Estimate) {
    let status = estimate.filing_status;
    let run = |f: &HouseholdFigures| compute_as(params, f, status, as_of);
    let mut warn = Warnings::default();
    let analysis = analyze(params, figures, estimate, &run, &mut warn);
    estimate.annualized = Some(analysis);
    for w in warn.into_vec() {
        if !estimate.warnings.iter().any(|e| e.code == w.code) {
            estimate.warnings.push(w);
        }
    }
}

/// Schedule AI and the penalty comparison. `run` prices one column;
/// `full` is the year's estimate.
fn analyze(
    params: &Params,
    figures: &HouseholdFigures,
    full: &Estimate,
    run: &dyn Fn(&HouseholdFigures) -> Estimate,
    warn: &mut Warnings,
) -> Annualized {
    let ai = &params.annualized_installment.value;
    warn.note_pending("annualized_installment", &params.annualized_installment);
    let sh = &full.safe_harbor;
    let regular = regular_installments(sh);
    let n = regular.len().min(4);

    let ends = ai.period_ends(params.tax_year);
    let mut columns: Vec<Column> = Vec::with_capacity(n);
    for (i, &regular_i) in regular.iter().enumerate().take(n) {
        let factor = ai.factors[i];
        let col = run(&column_figures(figures, i, factor));
        let annualized_tax = col.total_liability.clamp_low();
        let cumulative_target = ai.applicable_pct[i].apply(annualized_tax);
        let prior_required: Amount = columns.iter().map(|c| c.required).sum();
        let annualized_installment = (cumulative_target - prior_required).clamp_low();
        let carried_reduction = columns
            .last()
            .map_or(Amount::ZERO, |c| c.regular_with_recapture - c.required);
        let regular_with_recapture = regular_i + carried_reduction;
        let end = dates::fmt_iso(ends[i]);
        columns.push(Column {
            projected: end.as_str() > full.as_of.as_str(),
            period_end: end,
            months: ai.period_months[i],
            factor,
            applicable_pct: ai.applicable_pct[i],
            annualized_agi: col.agi,
            annualized_taxable_income: col.tax.taxable_income,
            annualized_tax,
            cumulative_target,
            prior_required,
            annualized_installment,
            regular_installment: regular_i,
            carried_reduction,
            regular_with_recapture,
            required: annualized_installment.min(regular_with_recapture),
        });
    }

    let figures_basis = figure_bases(figures);
    let spread: Vec<String> = figures_basis
        .iter()
        .filter(|b| b.basis != Basis::Dated)
        .map(|b| match b.basis {
            Basis::PartlyDated => {
                format!("{} (the {} its series does not date)", b.field, b.undated)
            }
            _ => b.field.to_string(),
        })
        .collect();
    if !spread.is_empty() {
        warn.push(
            "annualized_prorated",
            format!(
                "Schedule AI spread these income figures evenly across the year because no \
                 dated data covers them: {} — income actually received late in the year would \
                 lower the annualized installments further (Form 2210 Schedule AI line 1; \
                 § 6654(d)(2)). Deductions, adjustments and credits are spread evenly too",
                spread.join(", ")
            ),
        );
    }

    let pen = &params.underpayment_penalty;
    let due = &params.estimated_tax_due_dates.value;
    let withholding = full.payments.withholding_credit;
    let payments = &figures.estimated_payments;
    let waived = sh.de_minimis_applies;
    let mut used_projected = false;
    let mut price = |required: &[Amount]| {
        if waived {
            waived_rows(required, due)
        } else {
            penalty(
                required,
                due,
                withholding,
                payments,
                &pen.value,
                &mut used_projected,
            )
        }
    };
    let regular_penalty = price(&regular);
    let required: Vec<Amount> = columns.iter().map(|c| c.required).collect();
    let annualized_penalty = price(&required);
    if regular_penalty.total.is_positive() || annualized_penalty.total.is_positive() {
        warn.note_pending("underpayment_penalty", pen);
        if used_projected {
            warn.note_pending(
                "underpayment_penalty.projected_rates",
                &pen.value.projected_rates,
            );
        }
    }

    let savings = (regular_penalty.total - annualized_penalty.total).clamp_low();
    let lowers_penalty = savings.is_positive();
    let through = &pen.value.penalty_through;
    let explain = if waived {
        "the § 6654(e)(1) de-minimis exception waives the penalty under both methods".to_string()
    } else if lowers_penalty {
        format!(
            "Schedule AI lowers the projected § 6654 penalty from {} (regular installments) to \
             {} — income arrived late enough that the annualized installments \
             (§ 6654(d)(2)) ask for less in the early quarters. To use it, file Form 2210 with \
             Schedule AI and check box C in Part II",
            regular_penalty.total.money(),
            annualized_penalty.total.money()
        )
    } else if regular_penalty.total.is_zero() {
        format!(
            "no § 6654 penalty is projected under the regular installments, so Schedule AI \
             has nothing to lower (penalty priced through {through})"
        )
    } else {
        format!(
            "Schedule AI does not lower the projected § 6654 penalty ({} either way): the \
             annualized installments are no smaller than the regular ones in the quarters \
             that fall short",
            regular_penalty.total.money()
        )
    };

    Annualized {
        columns,
        figures: figures_basis,
        regular: regular_penalty,
        annualized: annualized_penalty,
        savings,
        lowers_penalty,
        penalty_through: through.clone(),
        waived,
        explain,
    }
}

fn waived_rows(required: &[Amount], due: &[String]) -> Penalty {
    Penalty {
        rows: required
            .iter()
            .zip(due)
            .map(|(r, d)| PenaltyRow {
                due: d.clone(),
                required: *r,
                credited: *r,
                underpayment: Amount::ZERO,
                penalty: Amount::ZERO,
            })
            .collect(),
        total: Amount::ZERO,
    }
}

/// Form 2210 Part III and the penalty worksheet as one event walk. See the
/// module doc for the rules; `used_projected` is set when a day priced at a
/// projected (unannounced) rate carried a penalty.
pub(super) fn penalty(
    required: &[Amount],
    due: &[String],
    withholding: Amount,
    payments: &[EstimatedPayment],
    pen: &UnderpaymentPenalty,
    used_projected: &mut bool,
) -> Penalty {
    let n = required.len().min(due.len());
    let rates = RateTable::new(pen);
    let end = pen.penalty_through.as_str();
    let slices = withholding.split(n);
    let mut paid: Vec<&EstimatedPayment> =
        payments.iter().filter(|p| p.amount.is_positive()).collect();
    paid.sort_by(|a, b| a.date.cmp(&b.date));

    let mut rows: Vec<PenaltyRow> = Vec::with_capacity(n);
    let mut open: VecDeque<(Amount, String, usize)> = VecDeque::new();
    let mut pool = Amount::ZERO;
    let mut apply = |amount: Amount,
                     date: &str,
                     rows: &mut Vec<PenaltyRow>,
                     open: &mut VecDeque<(Amount, String, usize)>,
                     pool: &mut Amount| {
        let mut left = amount;
        while left.is_positive() {
            let Some(front) = open.front_mut() else { break };
            let part = left.min(front.0);
            rows[front.2].penalty += rates.accrue(part, &front.1, date, used_projected);
            front.0 = front.0 - part;
            left = left - part;
            if front.0.is_zero() {
                open.pop_front();
            }
        }
        *pool += left;
    };
    let mut next = 0;
    for i in 0..n {
        while next < paid.len() && paid[next].date.as_str() <= due[i].as_str() {
            apply(
                paid[next].amount,
                &paid[next].date,
                &mut rows,
                &mut open,
                &mut pool,
            );
            next += 1;
        }
        // § 6654(g)(1): withholding is deemed paid in equal parts on the due
        // dates — it settles earlier shortfalls first, like any payment.
        rows.push(PenaltyRow {
            due: due[i].clone(),
            required: required[i],
            credited: Amount::ZERO,
            underpayment: Amount::ZERO,
            penalty: Amount::ZERO,
        });
        apply(slices[i], &due[i], &mut rows, &mut open, &mut pool);
        let credited = pool.min(required[i]);
        pool = pool - credited;
        let short = required[i] - credited;
        rows[i].credited = credited;
        rows[i].underpayment = short;
        if short.is_positive() {
            open.push_back((short, due[i].clone(), i));
        }
    }
    while next < paid.len() && paid[next].date.as_str() <= end {
        apply(
            paid[next].amount,
            &paid[next].date,
            &mut rows,
            &mut open,
            &mut pool,
        );
        next += 1;
    }
    for (amount, since, row) in open {
        rows[row].penalty += rates.accrue(amount, &since, end, used_projected);
    }
    let total = rows.iter().map(|r| r.penalty).sum();
    Penalty { rows, total }
}

/// The § 6621(a)(2) rates as day numbers, announced and projected together.
struct RateTable {
    /// (first day, rate, projected), ascending.
    steps: Vec<(i64, Rate, bool)>,
}

impl RateTable {
    fn new(pen: &UnderpaymentPenalty) -> RateTable {
        let tag = |list: &[RateFrom], projected: bool| -> Vec<(i64, Rate, bool)> {
            list.iter()
                .filter_map(|r| iso_days(&r.from).map(|d| (d, r.rate, projected)))
                .collect()
        };
        let mut steps = tag(&pen.rates, false);
        steps.extend(tag(&pen.projected_rates.value, true));
        steps.sort_by_key(|s| s.0);
        RateTable { steps }
    }

    /// The step in force on `day` (the first step before any is announced).
    fn at(&self, day: i64) -> Option<(Rate, bool)> {
        self.steps
            .iter()
            .rev()
            .find(|s| s.0 <= day)
            .or(self.steps.first())
            .map(|s| (s.1, s.2))
    }

    /// Simple interest on `amount` for the days after `from` through `to`:
    /// each day at its quarter's rate ÷ the days in its year — the Form 2210
    /// penalty worksheet's `days ÷ 365 (366) × rate`. Exact to the end,
    /// rounded half up to the cent once.
    fn accrue(&self, amount: Amount, from: &str, to: &str, used_projected: &mut bool) -> Amount {
        let (Some(start), Some(end)) = (iso_days(from), iso_days(to)) else {
            return Amount::ZERO;
        };
        if end <= start || !amount.is_positive() {
            return Amount::ZERO;
        }
        // Σ cents × rate_millionths × (365·366 ÷ days_in_year), over the days.
        const COMMON: i128 = 365 * 366;
        let mut numer: i128 = 0;
        let first_year: u16 = from[..4].parse().unwrap_or(1970);
        for day in (start + 1)..=end {
            let Some((rate, projected)) = self.at(day) else {
                continue;
            };
            let mut year = first_year;
            while days_from_civil(i64::from(year) + 1, 1, 1) <= day {
                year += 1;
            }
            let per_year = COMMON / i128::from(days_in_year(year));
            numer += i128::from(amount.cents()) * i128::from(rate.millionths()) * per_year;
            if projected && rate.millionths() > 0 {
                *used_projected = true;
            }
        }
        let denom = 1_000_000 * COMMON;
        Amount::from_cents(((numer + denom / 2) / denom) as i64)
    }
}

#[cfg(test)]
mod tests;
