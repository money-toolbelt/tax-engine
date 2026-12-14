//! The child and dependent care credit (Form 2441, § 21), the dependent care
//! benefits exclusion (Form 2441 Part III, § 129), and the education credits
//! (Form 8863, § 25A).
//!
//! Pure functions over the scenario's `credits` block and the engine's own
//! figures; the engine owns the ordering:
//!
//! 1. **Part III first, before AGI.** Benefits received (W-2 box 10, a
//!    dependent care FSA included) are excluded up to the smallest of the
//!    qualified expenses, each spouse's earned income and the § 129 limit;
//!    the rest is taxable wages on 1040 line 1e, so it reaches gross income.
//! 2. **The credits after tax and AMT, before the Child Tax Credit.** Form
//!    2441 line 10 limits the care credit by 1040 line 18 (tax plus AMT);
//!    Form 8863 line 19 limits the nonrefundable education credits by line
//!    18 less the care credit; Schedule 8812's Credit Limit Worksheet A
//!    subtracts both (Schedule 3 lines 2 and 3) before the CTC is used, so
//!    the CTC the tax can no longer absorb flows to the refundable ACTC.
//! 3. **The refundable American Opportunity credit** (40%, 1040 line 29) is
//!    a payment beside the ACTC, never limited by tax.

use super::amount::{Amount, Rate};
use super::engine::Warnings;
use super::params::{DependentCareCredit, EducationCredits, Params};
use super::scenario::{EducationCredit, HouseholdFigures};
use super::FilingStatus;

/// Form 2441 Part III — the dependent care benefits the employer provided,
/// how much is excluded, and how much is taxable wages.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CareBenefits {
    /// Line 12: benefits received this year (`credits.dependent_care_fsa`).
    pub received: Amount,
    /// Line 13: prior-year benefits used in this year's grace period.
    pub grace_used: Amount,
    /// Line 14: benefits forfeited or carried to next year's grace period.
    pub forfeited: Amount,
    /// Line 15: 12 + 13 − 14.
    pub net: Amount,
    /// Line 16: qualified expenses incurred for the qualifying persons.
    pub expenses: Amount,
    /// Line 17: the smaller of 15 and 16.
    pub limited_to_expenses: Amount,
    /// Line 18: the taxpayer's earned income, benefits excluded.
    pub earned_income: Amount,
    /// Line 19: the spouse's earned income (MFJ, MFS), else line 18.
    pub spouse_earned_income: Amount,
    /// Line 20: the smallest of 17, 18 and 19.
    pub limited_to_earned_income: Amount,
    /// Line 21: the § 129(a)(2)(A) limit for the filing status.
    pub exclusion_limit: Amount,
    /// Line 25: the excluded benefits — the smaller of 20 and 21.
    pub excluded: Amount,
    /// Line 26: the taxable benefits (15 − 25, at least zero) → 1040 line 1e.
    pub taxable: Amount,
}

/// Form 2441 — the child and dependent care credit (§ 21).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DependentCare {
    /// Qualifying persons used: the scenario's count, or one when the
    /// scenario left it at zero (`qualifying_persons_assumed`).
    pub qualifying_persons: u32,
    pub qualifying_persons_assumed: bool,
    /// Line 2: qualified expenses paid.
    pub expenses_paid: Amount,
    /// § 21(c): $3,000 for one qualifying person, $6,000 for two or more
    /// (Part III line 27).
    pub dollar_limit: Amount,
    /// Part III, when benefits were received.
    pub benefits: Option<CareBenefits>,
    /// Part III line 29: the dollar limit less the excluded benefits, at
    /// least zero; `None` without benefits.
    pub limit_after_benefits: Option<Amount>,
    /// Part III line 30: the paid expenses less the excluded benefits, at
    /// least zero; `None` without benefits.
    pub expenses_after_benefits: Option<Amount>,
    /// Line 3 (Part III line 31 with benefits): the expenses the credit can
    /// use — the smaller of the paid expenses and the dollar limit, each
    /// less the excluded benefits.
    pub expense_limit: Amount,
    /// Line 4: the taxpayer's earned income (1040 line 1z share, taxable
    /// benefits included).
    pub earned_income: Amount,
    /// Line 5: the spouse's earned income on a joint return, else line 4.
    pub spouse_earned_income: Amount,
    /// False when a joint return carried no `spouse_earned_income`: lines 4
    /// and 5 are then both the household's, and the lower-earner limit is
    /// not applied.
    pub spouse_earned_income_given: bool,
    /// Line 6: the smallest of 3, 4 and 5.
    pub eligible_expenses: Amount,
    /// Line 7: AGI.
    pub agi: Amount,
    /// Line 8: the § 21(a)(2) applicable percentage.
    pub rate: Rate,
    /// Line 9a: line 6 × line 8.
    pub tentative: Amount,
    /// Line 10: the Credit Limit Worksheet — 1040 line 18 (tax plus AMT)
    /// less the foreign tax credit (Schedule 3 line 1), at least zero.
    pub tax_limit: Amount,
    /// Line 11 → Schedule 3 line 2: the smaller of 9a and 10; zero when
    /// barred.
    pub credit: Amount,
    /// Married filing separately: no credit (§ 21(e)(2)).
    pub barred_mfs: bool,
}

/// One student on Form 8863 Part III.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StudentCredit {
    pub label: String,
    pub credit: EducationCredit,
    pub qualified_expenses: Amount,
    pub tax_free_assistance: Amount,
    /// Line 27 (AOTC, at most $4,000) or line 31 (LLC): the expenses less
    /// the tax-free assistance.
    pub adjusted_expenses: Amount,
    /// Line 30: the student's tentative American Opportunity credit; zero
    /// for a Lifetime Learning student.
    pub aotc: Amount,
}

/// Form 8863 — the American Opportunity and Lifetime Learning credits.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Education {
    pub students: Vec<StudentCredit>,
    /// True when the scenario carried no `students` and the return's
    /// `education_expenses_paid` was read as one Lifetime Learning student.
    pub implied_student: bool,
    /// Lines 3 / 13: modified AGI (AGI here — no foreign income exclusion
    /// is modeled).
    pub magi: Amount,
    pub phaseout_start: Amount,
    pub phaseout_end: Amount,
    /// Lines 6 / 16: the share of each credit left after the phaseout.
    pub phaseout_fraction: Rate,
    /// Line 1: the students' line 30s summed.
    pub aotc_tentative: Amount,
    /// Line 7: line 1 × the phaseout fraction.
    pub aotc_after_phaseout: Amount,
    /// Line 8 → 1040 line 29: the refundable 40%.
    pub aotc_refundable: Amount,
    /// Line 9: the nonrefundable rest.
    pub aotc_nonrefundable: Amount,
    /// Line 10: the Lifetime Learning students' adjusted expenses summed.
    pub llc_expenses: Amount,
    /// Line 11: at most $10,000.
    pub llc_capped: Amount,
    /// Line 12: 20% of line 11.
    pub llc_tentative: Amount,
    /// Line 18: line 12 × the phaseout fraction.
    pub llc_after_phaseout: Amount,
    /// Credit Limit Worksheet line 4: 1040 line 18 less the foreign tax and
    /// care credits (Schedule 3 lines 1 and 2), at least zero.
    pub tax_limit: Amount,
    /// Line 19 → Schedule 3 line 3: the smaller of (9 + 18) and the limit.
    pub nonrefundable: Amount,
    /// Married filing separately: no credit (§ 25A(g)(6)).
    pub barred_mfs: bool,
}

/// Lines 18/19 and 4/5: the taxpayer's and the spouse's share of the
/// household's earned income. On a joint return the spouse's figure comes
/// from the scenario and the taxpayer's is the rest; absent, both are the
/// household's (the lower-earner limit not applied). A separate return
/// enters the spouse's own figure on line 19 when known, else its own.
fn earners(status: FilingStatus, household: Amount, spouse: Option<Amount>) -> (Amount, Amount) {
    match (status, spouse) {
        (FilingStatus::Mfj, Some(s)) => ((household - s).clamp_low(), s),
        (FilingStatus::Mfs, Some(s)) => (household, s),
        _ => (household, household),
    }
}

/// Ceiling division of a positive excess into steps: a fraction of a step
/// costs a full step (§ 21(a)(2) "or fraction thereof").
pub(super) fn steps(over: Amount, step: Amount) -> i64 {
    if over.is_positive() && step.is_positive() {
        (over.cents() + step.cents() - 1) / step.cents()
    } else {
        0
    }
}

/// The § 21(a)(2) applicable percentage for an AGI (Form 2441 line 8).
pub fn applicable_rate(p: &DependentCareCredit, status: FilingStatus, agi: Amount) -> Rate {
    let point = p.rate_step.millionths();
    let first = steps(agi - p.first_phasedown_start, p.first_phasedown_step);
    let after_first =
        (p.top_rate.millionths() - point.saturating_mul(first)).max(p.middle_rate.millionths());
    let second = steps(
        agi - *p.second_phasedown_start.get(status),
        *p.second_phasedown_step.get(status),
    );
    Rate::from_millionths(
        (after_first - point.saturating_mul(second)).max(p.floor_rate.millionths()),
    )
}

fn care_in_play(figures: &HouseholdFigures) -> bool {
    let c = &figures.credits;
    c.dependent_care_paid.is_positive()
        || c.dependent_care_fsa.is_positive()
        || c.dependent_care_fsa_grace_used.is_positive()
}

/// Form 2441 Part III, computed before AGI: `None` when no benefits were
/// received. `figures.wages` is box-1 wages (benefits excluded), the earned
/// income Part III uses.
pub fn care_benefits(
    params: &Params,
    figures: &HouseholdFigures,
    status: FilingStatus,
) -> Option<CareBenefits> {
    let c = &figures.credits;
    if !(c.dependent_care_fsa.is_positive() || c.dependent_care_fsa_grace_used.is_positive()) {
        return None;
    }
    let net = (c.dependent_care_fsa + c.dependent_care_fsa_grace_used
        - c.dependent_care_fsa_forfeited)
        .clamp_low();
    let expenses = c.dependent_care_paid;
    let limited_to_expenses = net.min(expenses);
    let (earned_income, spouse_earned_income) =
        earners(status, figures.wages.clamp_low(), c.spouse_earned_income);
    let limited_to_earned_income = limited_to_expenses
        .min(earned_income)
        .min(spouse_earned_income);
    let exclusion_limit = *params.dependent_care_exclusion.value.get(status);
    let excluded = limited_to_earned_income.min(exclusion_limit);
    Some(CareBenefits {
        received: c.dependent_care_fsa,
        grace_used: c.dependent_care_fsa_grace_used,
        forfeited: c.dependent_care_fsa_forfeited,
        net,
        expenses,
        limited_to_expenses,
        earned_income,
        spouse_earned_income,
        limited_to_earned_income,
        exclusion_limit,
        excluded,
        taxable: (net - excluded).clamp_low(),
    })
}

/// Form 2441 Parts II and III: `None` when the scenario records no care
/// expenses and no benefits. `total_wages` is 1040 line 1z (box-1 wages
/// plus the taxable benefits); `tax_limit` is 1040 line 18 (tax plus AMT)
/// less the foreign tax credit.
#[allow(clippy::too_many_arguments)]
pub(super) fn dependent_care(
    params: &Params,
    figures: &HouseholdFigures,
    status: FilingStatus,
    agi: Amount,
    benefits: Option<&CareBenefits>,
    total_wages: Amount,
    tax_limit: Amount,
    warn: &mut Warnings,
) -> Option<DependentCare> {
    if !care_in_play(figures) {
        return None;
    }
    let c = &figures.credits;
    let p = &params.dependent_care_credit.value;
    let qualifying_persons_assumed = c.dependent_care_qualifying_persons == 0;
    let qualifying_persons = c.dependent_care_qualifying_persons.max(1);
    let dollar_limit = if qualifying_persons >= 2 {
        p.expense_limit_two_or_more
    } else {
        p.expense_limit_one
    };
    let expenses_paid = c.dependent_care_paid;
    // Part III lines 27-31: the excluded benefits come off both the dollar
    // limit and the expenses the credit may count.
    let limit_after_benefits = benefits.map(|b| (dollar_limit - b.excluded).clamp_low());
    let expenses_after_benefits = benefits.map(|b| (expenses_paid - b.excluded).clamp_low());
    let expense_limit = match (limit_after_benefits, expenses_after_benefits) {
        (Some(limit), Some(expenses)) => limit.min(expenses),
        _ => expenses_paid.min(dollar_limit),
    };
    // Lines 4/5 are 1040 line 1z: wages plus the taxable benefits, which
    // are the taxpayer's (the employee's) side.
    // Line 5 is the spouse's on a joint return only; every other status
    // repeats line 4.
    let taxable_benefits = benefits.map_or(Amount::ZERO, |b| b.taxable);
    let joint_spouse = match status {
        FilingStatus::Mfj => c.spouse_earned_income,
        _ => None,
    };
    // The taxpayer's line 4 is line 1z less the spouse's share.
    let (earned_income, spouse) = earners(FilingStatus::Mfj, total_wages.clamp_low(), joint_spouse);
    let spouse_earned_income = match joint_spouse {
        Some(_) => spouse,
        None => earned_income,
    };
    let spouse_earned_income_given =
        !matches!(status, FilingStatus::Mfj) || c.spouse_earned_income.is_some();
    let eligible_expenses = expense_limit.min(earned_income).min(spouse_earned_income);
    let rate = applicable_rate(p, status, agi);
    let tentative = rate.apply(eligible_expenses);
    let tax_limit = tax_limit.clamp_low();
    let barred_mfs = matches!(status, FilingStatus::Mfs);
    let credit = if barred_mfs {
        Amount::ZERO
    } else {
        tentative.min(tax_limit)
    };

    warn.note_pending("dependent_care_credit", &params.dependent_care_credit);
    if benefits.is_some() {
        warn.note_pending("dependent_care_exclusion", &params.dependent_care_exclusion);
    }
    if qualifying_persons_assumed {
        warn.push(
            "dependent_care_qualifying_persons_assumed",
            format!(
                "dependent care is recorded but credits.dependent_care_qualifying_persons is \
                 zero — read as one qualifying person (the {} limit); two or more raise it to \
                 {}. `tax facts` derives the count from the recorded births",
                p.expense_limit_one.money(),
                p.expense_limit_two_or_more.money()
            ),
        );
    }
    if matches!(status, FilingStatus::Mfj) && c.spouse_earned_income.is_none() {
        warn.push(
            "dependent_care_spouse_earned_income",
            "a joint return limits the care credit and the benefits exclusion by the LOWER \
             earner's earned income (Form 2441 lines 5 and 19), and \
             credits.spouse_earned_income is not set — the limit is not applied, so the \
             credit and the exclusion are overstated if one spouse earned less than the \
             expenses",
        );
    }
    if barred_mfs {
        warn.push(
            "dependent_care_mfs",
            "married filing separately: no child and dependent care credit (§ 21(e)(2)) — \
             the exception for a spouse who lived apart for the last six months of the year \
             (§ 21(e)(4)) is not modeled",
        );
    }
    if taxable_benefits.is_positive() {
        warn.push(
            "dependent_care_benefits_taxable",
            format!(
                "{} of the dependent care benefits is taxable (Form 2441 line 26 → 1040 line \
                 1e): benefits of {} exceed what is excludable — {} — the smallest of the \
                 qualified expenses, each spouse's earned income and the {} § 129 limit",
                taxable_benefits.money(),
                benefits.map_or(Amount::ZERO, |b| b.net).money(),
                benefits.map_or(Amount::ZERO, |b| b.excluded).money(),
                benefits.map_or(Amount::ZERO, |b| b.exclusion_limit).money(),
            ),
        );
    }
    warn.push(
        "dependent_care_scope",
        "Form 2441 is computed from box-1 wages as earned income: the deemed income of a \
         spouse who was a full-time student or unable to care for themselves (§ 21(d)(2)), \
         self-employment earnings, the prior-year expenses paid this year (line 9b), and \
         the care provider's identification (line 1, required to claim) are not modeled",
    );

    Some(DependentCare {
        qualifying_persons,
        qualifying_persons_assumed,
        expenses_paid,
        dollar_limit,
        benefits: benefits.cloned(),
        limit_after_benefits,
        expenses_after_benefits,
        expense_limit,
        earned_income,
        spouse_earned_income,
        spouse_earned_income_given,
        eligible_expenses,
        agi,
        rate,
        tentative,
        tax_limit,
        credit,
        barred_mfs,
    })
}

/// The share of a phased-out credit left at `magi` (Form 8863 lines 2-6):
/// all of it at or below the band's start, none at or above its end, the
/// ratio in between (to the millionth — the form asks for at least three
/// places).
fn phaseout_fraction(magi: Amount, start: Amount, end: Amount) -> Rate {
    let whole = Rate::from_millionths(1_000_000);
    if magi <= start {
        return whole;
    }
    if magi >= end {
        return Rate::from_millionths(0);
    }
    Rate::ratio(end - magi, end - start).unwrap_or(whole)
}

/// One American Opportunity student's line 27-30: 100% of the first
/// $2,000 plus 25% of the next $2,000.
fn aotc_of(p: &EducationCredits, adjusted: Amount) -> (Amount, Amount) {
    let line27 = adjusted.min(p.aotc_full_rate_expenses + p.aotc_partial_rate_expenses);
    let line28 = (line27 - p.aotc_full_rate_expenses).clamp_low();
    let line30 = if line28.is_zero() {
        line27
    } else {
        p.aotc_full_rate_expenses + p.aotc_partial_rate.apply(line28)
    };
    (line27, line30)
}

/// Form 8863: `None` when the scenario records no education expenses.
/// `tax_limit` is 1040 line 18 less the foreign tax and care credits (the
/// Credit Limit Worksheet's line 4).
pub(super) fn education(
    params: &Params,
    figures: &HouseholdFigures,
    status: FilingStatus,
    magi: Amount,
    tax_limit: Amount,
    warn: &mut Warnings,
) -> Option<Education> {
    let c = &figures.credits;
    let p = &params.education_credits.value;
    let implied_student = c.students.is_empty();
    let inputs: Vec<(String, EducationCredit, Amount, Amount)> = if implied_student {
        if !c.education_expenses_paid.is_positive() {
            return None;
        }
        vec![(
            "education_expenses_paid".to_string(),
            EducationCredit::Llc,
            c.education_expenses_paid,
            Amount::ZERO,
        )]
    } else {
        c.students
            .iter()
            .enumerate()
            .map(|(i, s)| {
                (
                    s.label
                        .clone()
                        .unwrap_or_else(|| format!("student {}", i + 1)),
                    s.credit,
                    s.qualified_expenses,
                    s.tax_free_assistance,
                )
            })
            .collect()
    };
    let students: Vec<StudentCredit> = inputs
        .into_iter()
        .map(|(label, credit, qualified_expenses, tax_free_assistance)| {
            let net = (qualified_expenses - tax_free_assistance).clamp_low();
            let (adjusted_expenses, aotc) = match credit {
                EducationCredit::Aotc => aotc_of(p, net),
                EducationCredit::Llc => (net, Amount::ZERO),
            };
            StudentCredit {
                label,
                credit,
                qualified_expenses,
                tax_free_assistance,
                adjusted_expenses,
                aotc,
            }
        })
        .collect();

    let barred_mfs = matches!(status, FilingStatus::Mfs);
    let band = p.phaseout.get(status);
    let phaseout_fraction = if barred_mfs {
        Rate::from_millionths(0)
    } else {
        phaseout_fraction(magi, band.start, band.end)
    };
    let aotc_tentative: Amount = students.iter().map(|s| s.aotc).sum();
    let aotc_after_phaseout = phaseout_fraction.apply(aotc_tentative);
    let aotc_refundable = p.aotc_refundable_rate.apply(aotc_after_phaseout);
    let aotc_nonrefundable = aotc_after_phaseout - aotc_refundable;
    let llc_expenses: Amount = students
        .iter()
        .filter(|s| s.credit == EducationCredit::Llc)
        .map(|s| s.adjusted_expenses)
        .sum();
    let llc_capped = llc_expenses.min(p.llc_expense_limit);
    let llc_tentative = p.llc_rate.apply(llc_capped);
    let llc_after_phaseout = phaseout_fraction.apply(llc_tentative);
    let tax_limit = tax_limit.clamp_low();
    let nonrefundable = (aotc_nonrefundable + llc_after_phaseout).min(tax_limit);

    warn.note_pending("education_credits", &params.education_credits);
    if implied_student {
        warn.push(
            "education_credit_assumed_llc",
            format!(
                "education_expenses_paid ({}) is read as one Lifetime Learning student — the \
                 credit with no per-student test. A student in the first four years of a \
                 degree program, at least half-time, may take the larger American Opportunity \
                 credit (up to {} per student, 40% refundable): record each student under \
                 credits.students",
                c.education_expenses_paid.money(),
                (p.aotc_full_rate_expenses
                    + p.aotc_partial_rate.apply(p.aotc_partial_rate_expenses))
                .money()
            ),
        );
    } else {
        let listed: Amount = c.students.iter().map(|s| s.qualified_expenses).sum();
        if c.education_expenses_paid.is_positive() && c.education_expenses_paid != listed {
            warn.push(
                "education_expenses_unreconciled",
                format!(
                    "credits.education_expenses_paid ({}) differs from the students' \
                     qualified_expenses ({}): the credits use the students' figures — \
                     reconcile the two",
                    c.education_expenses_paid.money(),
                    listed.money()
                ),
            );
        }
    }
    if barred_mfs {
        warn.push(
            "education_credits_mfs",
            "married filing separately: no education credit (§ 25A(g)(6))",
        );
    }
    if aotc_tentative.is_positive() {
        warn.push(
            "education_aotc_eligibility",
            "each American Opportunity student is taken as eligible — in the first four \
             years of postsecondary education, at least half-time in a degree program, \
             within the four-year limit, with no felony drug conviction, and with a 1098-T \
             (or the school's EIN) on file — and the refundable 40% assumes the filer is not \
             a child subject to the kiddie tax (§ 25A(i); Form 8863 line 7)",
        );
    }

    Some(Education {
        students,
        implied_student,
        magi,
        phaseout_start: band.start,
        phaseout_end: band.end,
        phaseout_fraction,
        aotc_tentative,
        aotc_after_phaseout,
        aotc_refundable,
        aotc_nonrefundable,
        llc_expenses,
        llc_capped,
        llc_tentative,
        llc_after_phaseout,
        tax_limit,
        nonrefundable,
        barred_mfs,
    })
}

#[cfg(test)]
mod tests {
    //! Every expected value is hand-computed in the comments; every figure is
    //! synthetic. TY2026 tables: standard deduction 32,200 MFJ / 16,100
    //! single; the 10% bracket tops at 24,800 MFJ / 12,400 single.

    use super::*;
    use crate::estimate::engine::{compute_as, Estimate};
    use crate::estimate::scenario::Scenario;

    fn params() -> Params {
        Params::load(2026).unwrap()
    }

    fn dollars(d: i64) -> Amount {
        Amount::from_dollars(d)
    }

    fn money(s: &str) -> Amount {
        Amount::parse(s).unwrap()
    }

    fn estimate(json: &str) -> Estimate {
        let s: Scenario = serde_json::from_str(json).unwrap();
        crate::estimate::compute(&params(), &s, "2026-10-02")
    }

    fn codes(e: &Estimate) -> Vec<&str> {
        e.warnings.iter().map(|w| w.code.as_str()).collect()
    }

    fn care(e: &Estimate) -> &DependentCare {
        e.dependent_care.as_ref().expect("Form 2441 computed")
    }

    fn edu(e: &Estimate) -> &Education {
        e.education.as_ref().expect("Form 8863 computed")
    }

    fn pct(r: Rate) -> i64 {
        r.millionths() / 10_000
    }

    #[test]
    fn the_applicable_percentage_steps_at_every_threshold() {
        let p = params();
        let p = &p.dependent_care_credit.value;
        let at = |status, agi: &str| pct(applicable_rate(p, status, money(agi)));
        use FilingStatus::{Mfj, Single};
        // Tier A: 50% at or below 15,000; one point per 2,000 or fraction.
        assert_eq!(at(Single, "-5000"), 50);
        assert_eq!(at(Single, "15000"), 50);
        assert_eq!(at(Single, "15000.01"), 49);
        assert_eq!(at(Single, "17000"), 49);
        assert_eq!(at(Single, "17000.01"), 48);
        // 35% once 15 steps are taken: over 15,000 + 14 × 2,000 = 43,000.
        assert_eq!(at(Single, "43000"), 36);
        assert_eq!(at(Single, "43000.01"), 35);
        // Tier B: flat 35% to 75,000 (150,000 joint), then down to 20%.
        assert_eq!(at(Single, "75000"), 35);
        assert_eq!(at(Single, "75000.01"), 34);
        assert_eq!(at(Mfj, "75000.01"), 35);
        assert_eq!(at(Single, "103000"), 21);
        assert_eq!(at(Single, "103000.01"), 20);
        assert_eq!(at(Mfj, "150000"), 35);
        assert_eq!(at(Mfj, "150000.01"), 34);
        // A joint step is 4,000.
        assert_eq!(at(Mfj, "154000"), 34);
        assert_eq!(at(Mfj, "154000.01"), 33);
        assert_eq!(at(Mfj, "206000"), 21);
        assert_eq!(at(Mfj, "206000.01"), 20);
        assert_eq!(at(Mfj, "5000000"), 20);
    }

    #[test]
    fn the_dollar_limit_is_3000_for_one_person_and_6000_for_two() {
        // Single, wages 50,000: AGI 50,000 → 35%. Tax: 50,000 − 16,100 =
        // 33,900 → 1,240 + 12% × 21,500 = 3,820.
        let two = estimate(
            r#"{ "schema": "estimate-scenario/v1", "filing_status": "single",
                  "wages": "50000",
                  "credits": { "dependent_care_paid": "7000",
                               "dependent_care_qualifying_persons": 2 } }"#,
        );
        let d = care(&two);
        assert_eq!(
            (d.dollar_limit, d.expense_limit),
            (dollars(6_000), dollars(6_000))
        );
        assert_eq!(pct(d.rate), 35);
        // 35% × 6,000 = 2,100, under the 3,820 tax.
        assert_eq!(d.credit, dollars(2_100));
        assert_eq!(two.total_tax, dollars(3_820 - 2_100));
        assert!(!codes(&two).contains(&"dependent_care_qualifying_persons_assumed"));

        let one = estimate(
            r#"{ "schema": "estimate-scenario/v1", "filing_status": "single",
                  "wages": "50000",
                  "credits": { "dependent_care_paid": "7000",
                               "dependent_care_qualifying_persons": 1 } }"#,
        );
        assert_eq!(care(&one).credit, dollars(1_050));

        // Expenses under the limit are the limit.
        let under = estimate(
            r#"{ "schema": "estimate-scenario/v1", "filing_status": "single",
                  "wages": "50000",
                  "credits": { "dependent_care_paid": "2500",
                               "dependent_care_qualifying_persons": 1 } }"#,
        );
        assert_eq!(care(&under).expense_limit, dollars(2_500));
        assert_eq!(care(&under).credit, dollars(875));

        // No count recorded: read as one person, and said so.
        let assumed = estimate(
            r#"{ "schema": "estimate-scenario/v1", "filing_status": "single",
                  "wages": "50000", "credits": { "dependent_care_paid": "7000" } }"#,
        );
        let d = care(&assumed);
        assert!(d.qualifying_persons_assumed);
        assert_eq!((d.qualifying_persons, d.credit), (1, dollars(1_050)));
        assert!(codes(&assumed).contains(&"dependent_care_qualifying_persons_assumed"));
    }

    #[test]
    fn a_joint_return_is_limited_by_the_lower_earner() {
        // MFJ wages 120,000, the spouse's 2,000 of it. Line 3 = 3,000;
        // line 4 = 118,000; line 5 = 2,000 → line 6 = 2,000. AGI 120,000 →
        // 35%: 700. Tax: 120,000 − 32,200 = 87,800 → 2,480 + 12% × 63,000
        // = 10,040.
        let e = estimate(
            r#"{ "schema": "estimate-scenario/v1", "filing_status": "mfj",
                  "wages": "120000",
                  "credits": { "dependent_care_paid": "5000",
                               "dependent_care_qualifying_persons": 1,
                               "spouse_earned_income": "2000" } }"#,
        );
        let d = care(&e);
        assert_eq!(
            (d.earned_income, d.spouse_earned_income, d.eligible_expenses),
            (dollars(118_000), dollars(2_000), dollars(2_000))
        );
        assert_eq!(d.credit, dollars(700));
        assert_eq!(e.total_tax, dollars(10_040 - 700));
        assert!(!codes(&e).contains(&"dependent_care_spouse_earned_income"));

        // A spouse with no earned income: no credit.
        let none = estimate(
            r#"{ "schema": "estimate-scenario/v1", "filing_status": "mfj",
                  "wages": "120000",
                  "credits": { "dependent_care_paid": "5000",
                               "dependent_care_qualifying_persons": 1,
                               "spouse_earned_income": "0" } }"#,
        );
        assert_eq!(care(&none).credit, Amount::ZERO);

        // Not recorded: the limit is not applied, and the estimate says so.
        let unknown = estimate(
            r#"{ "schema": "estimate-scenario/v1", "filing_status": "mfj",
                  "wages": "120000",
                  "credits": { "dependent_care_paid": "5000",
                               "dependent_care_qualifying_persons": 1 } }"#,
        );
        let d = care(&unknown);
        assert!(!d.spouse_earned_income_given);
        assert_eq!(d.credit, dollars(1_050));
        assert!(codes(&unknown).contains(&"dependent_care_spouse_earned_income"));
    }

    #[test]
    fn the_credit_is_limited_by_tax() {
        // Single wages 20,000: AGI 20,000 → over 15,000 by 5,000 = 3 steps
        // → 47% × 3,000 = 1,410. Tax: 3,900 × 10% = 390, the limit.
        let e = estimate(
            r#"{ "schema": "estimate-scenario/v1", "filing_status": "single",
                  "wages": "20000",
                  "credits": { "dependent_care_paid": "3000",
                               "dependent_care_qualifying_persons": 1 } }"#,
        );
        let d = care(&e);
        assert_eq!((pct(d.rate), d.tentative), (47, dollars(1_410)));
        assert_eq!((d.tax_limit, d.credit), (dollars(390), dollars(390)));
        assert_eq!(e.total_tax, Amount::ZERO);
    }

    #[test]
    fn benefits_within_every_limit_are_excluded_and_reduce_the_credit_base() {
        // MFJ wages 150,000 (box 1, the FSA already out), spouse 60,000;
        // 5,000 FSA, 8,000 paid, two children. Part III: 15 = 5,000; 16 =
        // 8,000; 17 = 5,000; 18 = 90,000; 19 = 60,000; 20 = 5,000; 21 =
        // 7,500 → excluded 5,000, taxable 0. Credit: 27 = 6,000; 29 = 1,000;
        // 30 = 3,000; 31 = 1,000 → 35% (AGI 150,000, not over) = 350.
        let e = estimate(
            r#"{ "schema": "estimate-scenario/v1", "filing_status": "mfj",
                  "wages": "150000",
                  "credits": { "dependent_care_paid": "8000",
                               "dependent_care_qualifying_persons": 2,
                               "dependent_care_fsa": "5000",
                               "spouse_earned_income": "60000" } }"#,
        );
        let d = care(&e);
        let b = d.benefits.as_ref().unwrap();
        assert_eq!(
            (
                b.limited_to_earned_income,
                b.exclusion_limit,
                b.excluded,
                b.taxable
            ),
            (dollars(5_000), dollars(7_500), dollars(5_000), Amount::ZERO)
        );
        assert_eq!(
            (d.limit_after_benefits, d.expenses_after_benefits),
            (Some(dollars(1_000)), Some(dollars(3_000)))
        );
        assert_eq!(d.expense_limit, dollars(1_000));
        assert_eq!(d.credit, dollars(350));
        assert_eq!(e.agi, dollars(150_000));
    }

    #[test]
    fn benefits_over_the_expenses_are_wages_and_leave_no_credit() {
        // MFJ wages 100,000, spouse 40,000; 7,500 FSA, only 4,000 of care.
        // Excluded 4,000; taxable 3,500 → 1040 line 1e, AGI 103,500. The
        // credit: 27 = 3,000 − 28 = 4,000 → 0.
        let e = estimate(
            r#"{ "schema": "estimate-scenario/v1", "filing_status": "mfj",
                  "wages": "100000",
                  "credits": { "dependent_care_paid": "4000",
                               "dependent_care_qualifying_persons": 1,
                               "dependent_care_fsa": "7500",
                               "spouse_earned_income": "40000" } }"#,
        );
        let d = care(&e);
        let b = d.benefits.as_ref().unwrap();
        assert_eq!((b.excluded, b.taxable), (dollars(4_000), dollars(3_500)));
        assert_eq!(e.taxable_care_benefits(), dollars(3_500));
        assert_eq!(e.gross_income, dollars(103_500));
        assert_eq!(e.agi, dollars(103_500));
        assert_eq!((d.expense_limit, d.credit), (Amount::ZERO, Amount::ZERO));
        assert!(codes(&e).contains(&"dependent_care_benefits_taxable"));
        // Box-1 wages stay the 1040 line 1a figure; line 1z adds line 1e.
        assert_eq!(e.wages, dollars(100_000));
        assert_eq!(e.total_wages, dollars(103_500));
        // Part III lines 29 and 30: 3,000 − 4,000 and 4,000 − 4,000.
        assert_eq!(
            (d.limit_after_benefits, d.expenses_after_benefits),
            (Some(Amount::ZERO), Some(Amount::ZERO))
        );
    }

    #[test]
    fn the_exclusion_is_limited_by_the_lower_earner_and_the_section_129_cap() {
        // MFJ wages 200,000, spouse 3,000; 7,500 FSA, 10,000 of care.
        // 17 = 7,500; 19 = 3,000 → excluded 3,000, taxable 4,500.
        let e = estimate(
            r#"{ "schema": "estimate-scenario/v1", "filing_status": "mfj",
                  "wages": "200000",
                  "credits": { "dependent_care_paid": "10000",
                               "dependent_care_qualifying_persons": 1,
                               "dependent_care_fsa": "7500",
                               "spouse_earned_income": "3000" } }"#,
        );
        let b = care(&e).benefits.clone().unwrap();
        assert_eq!((b.excluded, b.taxable), (dollars(3_000), dollars(4_500)));
        assert_eq!(e.agi, dollars(204_500));
        // Lines 4/5: the taxable benefits are the taxpayer's earned income.
        assert_eq!(care(&e).earned_income, dollars(197_000 + 4_500));
        // 27 = 3,000 − 28 = 3,000 → no credit.
        assert_eq!(care(&e).credit, Amount::ZERO);

        // The § 129 cap: 9,000 of benefits, 12,000 of care, both spouses
        // well paid → excluded 7,500, taxable 1,500.
        let e = estimate(
            r#"{ "schema": "estimate-scenario/v1", "filing_status": "mfj",
                  "wages": "200000",
                  "credits": { "dependent_care_paid": "12000",
                               "dependent_care_qualifying_persons": 2,
                               "dependent_care_fsa": "9000",
                               "spouse_earned_income": "90000" } }"#,
        );
        let d = care(&e);
        let b = d.benefits.as_ref().unwrap();
        assert_eq!((b.excluded, b.taxable), (dollars(7_500), dollars(1_500)));
        // 27 = 6,000 − 7,500 → 0: the exclusion used the whole limit.
        assert_eq!(d.credit, Amount::ZERO);
    }

    #[test]
    fn grace_period_and_forfeited_benefits_adjust_line_15() {
        // 3,000 + 500 used in the grace period − 1,000 forfeited = 2,500,
        // all excluded (care 6,000); credit base 3,000 − 2,500 = 500 at 20%
        // (MFJ AGI 220,000) = 100.
        let e = estimate(
            r#"{ "schema": "estimate-scenario/v1", "filing_status": "mfj",
                  "wages": "220000",
                  "credits": { "dependent_care_paid": "6000",
                               "dependent_care_qualifying_persons": 1,
                               "dependent_care_fsa": "3000",
                               "dependent_care_fsa_grace_used": "500",
                               "dependent_care_fsa_forfeited": "1000",
                               "spouse_earned_income": "100000" } }"#,
        );
        let d = care(&e);
        let b = d.benefits.as_ref().unwrap();
        assert_eq!(
            (b.net, b.excluded, b.taxable),
            (dollars(2_500), dollars(2_500), Amount::ZERO)
        );
        assert_eq!(
            (pct(d.rate), d.expense_limit, d.credit),
            (20, dollars(500), dollars(100))
        );
    }

    #[test]
    fn a_separate_return_gets_no_credit_and_the_halved_exclusion() {
        // MFS wages 80,000, spouse 50,000; 5,000 FSA, 6,000 of care:
        // 20 = 5,000; 21 = 3,750 → excluded 3,750, taxable 1,250.
        let e = estimate(
            r#"{ "schema": "estimate-scenario/v1", "filing_status": "mfs",
                  "wages": "80000",
                  "credits": { "dependent_care_paid": "6000",
                               "dependent_care_qualifying_persons": 1,
                               "dependent_care_fsa": "5000",
                               "spouse_earned_income": "50000" } }"#,
        );
        let d = care(&e);
        let b = d.benefits.as_ref().unwrap();
        assert_eq!(
            (
                b.spouse_earned_income,
                b.exclusion_limit,
                b.excluded,
                b.taxable
            ),
            (
                dollars(50_000),
                dollars(3_750),
                dollars(3_750),
                dollars(1_250)
            )
        );
        assert_eq!(e.agi, dollars(81_250));
        assert!(d.barred_mfs);
        assert_eq!(d.credit, Amount::ZERO);
        assert!(codes(&e).contains(&"dependent_care_mfs"));
    }

    #[test]
    fn the_care_credit_comes_before_the_ctc_and_the_ctc_it_displaces_turns_refundable() {
        // MFJ wages 40,000, one child, spouse 20,000. Taxable 7,800 → tax
        // 780. Care: 3,000 at 37% (AGI 40,000: 13 steps) = 1,110, limited
        // to 780. The CTC's Credit Limit Worksheet A then leaves 0: all
        // 2,200 unused, 1,700 refundable (15% × 37,500 = 5,625 is not the
        // limit). Liability 0 − 1,700.
        let with = estimate(
            r#"{ "schema": "estimate-scenario/v1", "filing_status": "mfj",
                  "wages": "40000", "dependents_ctc": 1,
                  "credits": { "dependent_care_paid": "3000",
                               "dependent_care_qualifying_persons": 1,
                               "spouse_earned_income": "20000" } }"#,
        );
        assert_eq!(care(&with).credit, dollars(780));
        assert_eq!(with.ctc.tax_limit, Amount::ZERO);
        assert_eq!(with.ctc.allowed, Amount::ZERO);
        assert_eq!(with.ctc.additional.amount, dollars(1_700));
        assert_eq!(with.total_tax, Amount::ZERO);
        assert_eq!(with.total_liability, dollars(-1_700));

        // Without care the CTC takes the 780 and refunds 1,420: the care
        // credit is worth 280 here, not 780.
        let without = estimate(
            r#"{ "schema": "estimate-scenario/v1", "filing_status": "mfj",
                  "wages": "40000", "dependents_ctc": 1 }"#,
        );
        assert_eq!(without.ctc.allowed, dollars(780));
        assert_eq!(without.ctc.additional.amount, dollars(1_420));
        assert_eq!(without.total_liability, dollars(-1_420));
    }

    #[test]
    fn taxable_benefits_count_as_earned_income_for_the_actc() {
        // MFJ wages 10,000, spouse 5,000; 3,000 FSA and no care: all 3,000
        // taxable. Schedule 8812 line 18a = 13,000 → 15% × 10,500 = 1,575.
        let e = estimate(
            r#"{ "schema": "estimate-scenario/v1", "filing_status": "mfj",
                  "wages": "10000", "dependents_ctc": 1,
                  "credits": { "dependent_care_fsa": "3000",
                               "spouse_earned_income": "5000" } }"#,
        );
        assert_eq!(e.taxable_care_benefits(), dollars(3_000));
        assert_eq!(e.ctc.additional.earned_income, dollars(13_000));
        assert_eq!(e.ctc.additional.amount, dollars(1_575));
    }

    #[test]
    fn taxable_benefits_are_ira_compensation() {
        // Single, box-1 wages 3,000; 2,000 of FSA with no care: all taxable,
        // line 1z = 5,000. A 5,000 IRA contribution deducts in full
        // (§ 219(b)(1)(B) compensation is line 1z), not 3,000.
        let e = estimate(
            r#"{ "schema": "estimate-scenario/v1", "filing_status": "single",
                  "wages": "3000",
                  "ira": { "taxpayer": { "contributed": "5000" } },
                  "credits": { "dependent_care_fsa": "2000" } }"#,
        );
        assert_eq!(e.total_wages, dollars(5_000));
        assert_eq!(e.adjustments.ira.as_ref().unwrap().total, dollars(5_000));
    }

    #[test]
    fn the_american_opportunity_credit_steps_at_2000_and_4000_per_student() {
        let p = params();
        let p = &p.education_credits.value;
        let at = |d: i64| aotc_of(p, dollars(d));
        assert_eq!(at(0), (Amount::ZERO, Amount::ZERO));
        assert_eq!(at(1_500), (dollars(1_500), dollars(1_500)));
        assert_eq!(at(2_000), (dollars(2_000), dollars(2_000)));
        // 2,000 + 25% × 1,000.
        assert_eq!(at(3_000), (dollars(3_000), dollars(2_250)));
        assert_eq!(at(4_000), (dollars(4_000), dollars(2_500)));
        assert_eq!(at(10_000), (dollars(4_000), dollars(2_500)));
    }

    #[test]
    fn forty_percent_of_the_american_opportunity_credit_is_refundable() {
        // Single wages 50,000 (tax 3,820): one AOTC student, 4,000 →
        // 2,500; 1,000 refundable (1040 line 29), 1,500 against tax.
        let e = estimate(
            r#"{ "schema": "estimate-scenario/v1", "filing_status": "single",
                  "wages": "50000",
                  "credits": { "students": [ { "label": "student-1", "credit": "aotc",
                                               "qualified_expenses": "4000" } ] } }"#,
        );
        let x = edu(&e);
        assert_eq!(
            (
                x.aotc_tentative,
                x.aotc_refundable,
                x.aotc_nonrefundable,
                x.nonrefundable
            ),
            (
                dollars(2_500),
                dollars(1_000),
                dollars(1_500),
                dollars(1_500)
            )
        );
        assert_eq!(e.total_tax, dollars(3_820 - 1_500));
        assert_eq!(e.payments.refundable_credits, dollars(1_000));
        assert_eq!(e.total_liability, dollars(3_820 - 2_500));
        assert!(codes(&e).contains(&"education_aotc_eligibility"));

        // No tax at all: the refundable 40% still pays; the rest is lost.
        let e = estimate(
            r#"{ "schema": "estimate-scenario/v1", "filing_status": "single",
                  "wages": "16100",
                  "credits": { "students": [ { "credit": "aotc",
                                               "qualified_expenses": "4000" } ] } }"#,
        );
        let x = edu(&e);
        assert_eq!((x.tax_limit, x.nonrefundable), (Amount::ZERO, Amount::ZERO));
        assert_eq!(x.aotc_refundable, dollars(1_000));
        assert_eq!(e.total_liability, dollars(-1_000));
        assert_eq!(e.payments.total_with_refundable_credits, dollars(1_000));
        assert_eq!(x.students[0].label, "student 1");
    }

    #[test]
    fn tax_free_assistance_reduces_a_students_expenses() {
        // 4,000 − 1,000 of scholarship = 3,000 → 2,250.
        let e = estimate(
            r#"{ "schema": "estimate-scenario/v1", "filing_status": "single",
                  "wages": "50000",
                  "credits": { "students": [ { "credit": "aotc", "qualified_expenses": "4000",
                                               "tax_free_assistance": "1000" } ] } }"#,
        );
        assert_eq!(edu(&e).students[0].adjusted_expenses, dollars(3_000));
        assert_eq!(edu(&e).aotc_tentative, dollars(2_250));
    }

    #[test]
    fn the_lifetime_learning_credit_is_20_percent_of_10000_per_return() {
        // Two LLC students at 6,000 each: 12,000 → 10,000 → 2,000.
        let e = estimate(
            r#"{ "schema": "estimate-scenario/v1", "filing_status": "single",
                  "wages": "50000",
                  "credits": { "students": [
                      { "credit": "llc", "qualified_expenses": "6000" },
                      { "qualified_expenses": "6000" } ] } }"#,
        );
        let x = edu(&e);
        assert_eq!(
            (
                x.llc_expenses,
                x.llc_capped,
                x.llc_tentative,
                x.nonrefundable
            ),
            (
                dollars(12_000),
                dollars(10_000),
                dollars(2_000),
                dollars(2_000)
            )
        );
        assert_eq!(x.aotc_refundable, Amount::ZERO);
        assert_eq!(e.payments.refundable_credits, Amount::ZERO);

        // Under the cap: 20% of the expenses.
        let e = estimate(
            r#"{ "schema": "estimate-scenario/v1", "filing_status": "single",
                  "wages": "50000",
                  "credits": { "students": [ { "credit": "llc", "qualified_expenses": "3000" } ] } }"#,
        );
        assert_eq!(edu(&e).nonrefundable, dollars(600));
    }

    #[test]
    fn both_education_credits_phase_out_over_the_magi_band() {
        let run = |status: &str, wages: &str| {
            estimate(&format!(
                r#"{{ "schema": "estimate-scenario/v1", "filing_status": "{status}",
                      "wages": "{wages}",
                      "credits": {{ "students": [
                          {{ "credit": "aotc", "qualified_expenses": "4000" }},
                          {{ "credit": "llc", "qualified_expenses": "5000" }} ] }} }}"#
            ))
        };
        // Single: full at 80,000, half at 85,000, none at 90,000.
        let full = run("single", "80000");
        let x = edu(&full);
        assert_eq!(x.phaseout_fraction, Rate::from_millionths(1_000_000));
        assert_eq!(
            (x.aotc_after_phaseout, x.llc_after_phaseout),
            (dollars(2_500), dollars(1_000))
        );
        let half = run("single", "85000");
        let x = edu(&half);
        assert_eq!(x.phaseout_fraction, Rate::from_millionths(500_000));
        assert_eq!(
            (
                x.aotc_after_phaseout,
                x.aotc_refundable,
                x.llc_after_phaseout
            ),
            (dollars(1_250), dollars(500), dollars(500))
        );
        let gone = run("single", "90000");
        let x = edu(&gone);
        assert_eq!(
            (x.aotc_after_phaseout, x.llc_after_phaseout),
            (Amount::ZERO, Amount::ZERO)
        );
        // Joint: 160,000-180,000.
        assert_eq!(
            edu(&run("mfj", "160000")).aotc_after_phaseout,
            dollars(2_500)
        );
        // (180,000 − 175,000) ÷ 20,000 = 0.25 → 625.
        assert_eq!(edu(&run("mfj", "175000")).aotc_after_phaseout, money("625"));
        assert_eq!(edu(&run("mfj", "180000")).aotc_after_phaseout, Amount::ZERO);
        // Separate: barred.
        let mfs = run("mfs", "40000");
        let x = edu(&mfs);
        assert!(x.barred_mfs);
        assert_eq!(
            (x.aotc_refundable, x.nonrefundable),
            (Amount::ZERO, Amount::ZERO)
        );
        assert!(codes(&mfs).contains(&"education_credits_mfs"));
    }

    #[test]
    fn the_care_credit_takes_the_tax_before_the_education_credits() {
        // Single wages 20,000: tax 390, all taken by the care credit. The
        // AOTC's nonrefundable 1,500 finds no tax; its refundable 1,000
        // still pays.
        let e = estimate(
            r#"{ "schema": "estimate-scenario/v1", "filing_status": "single",
                  "wages": "20000",
                  "credits": { "dependent_care_paid": "3000",
                               "dependent_care_qualifying_persons": 1,
                               "students": [ { "credit": "aotc", "qualified_expenses": "4000" } ] } }"#,
        );
        assert_eq!(care(&e).credit, dollars(390));
        let x = edu(&e);
        assert_eq!((x.tax_limit, x.nonrefundable), (Amount::ZERO, Amount::ZERO));
        assert_eq!(x.aotc_refundable, dollars(1_000));
        assert_eq!(e.total_liability, dollars(-1_000));
    }

    #[test]
    fn a_bare_expense_total_is_one_lifetime_learning_student() {
        let e = estimate(
            r#"{ "schema": "estimate-scenario/v1", "filing_status": "single",
                  "wages": "50000", "credits": { "education_expenses_paid": "5000" } }"#,
        );
        let x = edu(&e);
        assert!(x.implied_student);
        assert_eq!(x.students[0].credit, EducationCredit::Llc);
        assert_eq!(x.nonrefundable, dollars(1_000));
        assert!(codes(&e).contains(&"education_credit_assumed_llc"));

        // Students recorded beside a total that disagrees: the students win,
        // and the gap is named.
        let e = estimate(
            r#"{ "schema": "estimate-scenario/v1", "filing_status": "single",
                  "wages": "50000",
                  "credits": { "education_expenses_paid": "5000",
                               "students": [ { "credit": "llc", "qualified_expenses": "3000" } ] } }"#,
        );
        assert_eq!(edu(&e).nonrefundable, dollars(600));
        assert!(codes(&e).contains(&"education_expenses_unreconciled"));

        // Nothing recorded: no Form 8863, no Form 2441.
        let e = estimate(
            r#"{ "schema": "estimate-scenario/v1", "filing_status": "single", "wages": "50000" }"#,
        );
        assert!(e.education.is_none() && e.dependent_care.is_none());
    }

    #[test]
    fn a_filing_split_derives_each_spouses_earned_income() {
        let s: Scenario = serde_json::from_str(
            r#"{ "schema": "estimate-scenario/v1", "filing_status": "mfj",
                  "filing_split": {
                    "spouse_a": { "wages": "90000",
                                  "credits": { "dependent_care_paid": "5000",
                                               "dependent_care_qualifying_persons": 1 } },
                    "spouse_b": { "wages": "1500" } } }"#,
        )
        .unwrap();
        let split = s.filing_split.as_ref().unwrap();
        let p = params();
        let [(mfj, mfj_st), (a, a_st), _] = split.returns().unwrap();
        // Joint: line 5 is spouse B's 1,500 → the credit base.
        let joint = compute_as(&p, &mfj, mfj_st, "2026-10-02");
        assert_eq!(care(&joint).eligible_expenses, dollars(1_500));
        // Separate: barred.
        let sep = compute_as(&p, &a, a_st, "2026-10-02");
        assert!(care(&sep).barred_mfs);
        // The plain estimate over the split-only file reads the same.
        let plain = crate::estimate::compute(&p, &s, "2026-10-02");
        assert_eq!(care(&plain).eligible_expenses, dollars(1_500));

        // A split block cannot state it by hand.
        let bad: Scenario = serde_json::from_str(
            r#"{ "schema": "estimate-scenario/v1", "filing_status": "mfj",
                  "filing_split": {
                    "spouse_a": { "credits": { "spouse_earned_income": "1" } },
                    "spouse_b": {} } }"#,
        )
        .unwrap();
        let err = bad.filing_split.unwrap().returns().unwrap_err().to_string();
        assert!(err.contains("credits.spouse_earned_income"), "{err}");
    }

    #[test]
    fn credit_figures_with_a_sign_contract_are_rejected_when_negative() {
        for (json, field) in [
            (
                r#"{ "credits": { "dependent_care_fsa": "-1" } }"#,
                "credits.dependent_care_fsa",
            ),
            (
                r#"{ "credits": { "spouse_earned_income": "-1" } }"#,
                "credits.spouse_earned_income",
            ),
            (
                r#"{ "credits": { "students": [ { "qualified_expenses": "-1" } ] } }"#,
                "credits.students[0].qualified_expenses",
            ),
            (
                r#"{ "credits": { "dependent_care_fsa": "100",
                                  "dependent_care_fsa_forfeited": "200" } }"#,
                "dependent_care_fsa_forfeited",
            ),
        ] {
            let f: HouseholdFigures = serde_json::from_str(json).unwrap();
            let err = f.validated("test").unwrap_err().to_string();
            assert!(err.contains(field), "{err}");
        }
    }
}
