//! **Schedule SE** — self-employment tax on each owner's Schedule C profit,
//! the § 164(f) deduction for half of it, and the Additional Medicare Tax
//! on self-employment income (Form 8959 Part II).
//!
//! Per person (each spouse files their own Schedule SE on a joint return):
//!
//! - Line 3: the person's Schedule C profits and losses combined (a loss in
//!   one business offsets another's profit, not the other spouse's).
//! - Line 4a: line 3 × 92.35% (§ 1402(a)(12): one minus the employer half
//!   of the FICA rates). Below $400 there is no tax and no Schedule SE
//!   (§ 1402(b)(2)).
//! - Social Security, 12.4% (§ 1401(a)), on line 4a up to the wage base less
//!   the person's own Social Security wages and tips (W-2 boxes 3 and 7,
//!   line 8a; § 1402(b)(1)).
//! - Medicare, 2.9% (§ 1401(b)(1)), on all of line 4a.
//! - § 164(f): half the tax is an adjustment to income (Schedule 1 line 15).
//!
//! The rates are the FICA block's employee rates doubled (§ 3101 against
//! § 1401), so a year's parameters carry them once.
//!
//! Form 8959 Part II: 0.9% on the household's self-employment income (each
//! person's line 4a, a loss as zero) over the filing status's threshold,
//! the threshold first reduced by the Medicare wages (lines 9 to 11;
//! § 1401(b)(2)(B)).
//!
//! Not modeled: the farm and nonfarm optional methods, church employee
//! income, and Social Security wages above the household's box-1 wages.
//!
//! Pure: no clock, no I/O.

use super::amount::{Amount, Rate};
use super::business::BusinessOwner;
use super::params::Fica;
use super::schedule_c::ScheduleC;

/// § 1402(b)(2): no self-employment income below $400 of net earnings.
/// Statutory, not indexed.
pub const MINIMUM_NET_EARNINGS: Amount = Amount::from_cents(40_000);

/// One person's Schedule SE.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Person {
    pub owner: BusinessOwner,
    /// Line 3: the person's Schedule C nets combined.
    pub net_profit: Amount,
    /// Line 4a: `net_profit × 92.35%`, zero when the profit is not positive.
    pub net_earnings: Amount,
    /// Line 4c / 6: `net_earnings` when at least $400, else zero.
    pub self_employment_income: Amount,
    /// Line 8a: the Social Security wages the wage base is reduced by.
    pub social_security_wages: Amount,
    /// `true` when `social_security_wages` is the engine's default, not an
    /// input.
    pub wages_assumed: bool,
    /// Line 9: what is left of the wage base.
    pub wage_base_left: Amount,
    /// Line 10: 12.4% of the lesser of line 6 and line 9.
    pub social_security_tax: Amount,
    /// Line 11: 2.9% of line 6.
    pub medicare_tax: Amount,
    /// Line 12: lines 10 + 11 (Schedule 2 line 4).
    pub tax: Amount,
    /// Line 13: half of line 12 (Schedule 1 line 15).
    pub deduction: Amount,
}

/// The return's Schedule SE figures.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ScheduleSe {
    /// One entry per person with a business, taxpayer first.
    pub people: Vec<Person>,
    /// Every person's line 12.
    pub tax: Amount,
    /// Every person's line 13.
    pub deduction: Amount,
    /// Form 8959 Part II.
    pub additional_medicare: AdditionalMedicareSe,
}

/// Form 8959 Part II.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct AdditionalMedicareSe {
    /// Line 8: every person's self-employment income.
    pub self_employment_income: Amount,
    /// Line 11: the threshold (line 9) less the Medicare wages (line 10),
    /// at least zero.
    pub threshold_left: Amount,
    /// Line 12: line 8 over line 11.
    pub over_threshold: Amount,
    /// Line 13: line 12 × 0.9%.
    pub tax: Amount,
}

/// The engine's inputs to Schedule SE beyond the Schedule C figures.
pub struct Inputs<'a> {
    pub fica: &'a Fica,
    /// Each person's Social Security wages (`None`: not recorded).
    pub social_security_wages: [(BusinessOwner, Option<Amount>); 2],
    /// The default for a person whose Social Security wages are not
    /// recorded.
    pub default_wages: [(BusinessOwner, Amount); 2],
    /// Form 8959: the filing status's threshold, the household's Medicare
    /// wages and the rate.
    pub additional_medicare_threshold: Amount,
    pub medicare_wages: Amount,
    pub additional_medicare_rate: Rate,
}

fn double(rate: Rate) -> Rate {
    Rate::from_millionths(rate.millionths() * 2)
}

/// § 1402(a)(12): 1 − 7.65%, from the employee rates.
fn net_earnings_share(fica: &Fica) -> Rate {
    Rate::from_millionths(
        1_000_000 - fica.social_security_rate.millionths() - fica.medicare_rate.millionths(),
    )
}

/// The return's Schedule SE.
pub fn compute(c: &ScheduleC, inputs: &Inputs) -> ScheduleSe {
    let fica = inputs.fica;
    let base = fica.social_security_wage_base.value;
    let mut people = Vec::new();
    for owner in [BusinessOwner::Taxpayer, BusinessOwner::Spouse] {
        let mine: Vec<_> = c.businesses.iter().filter(|b| b.owner == owner).collect();
        if mine.is_empty() {
            continue;
        }
        let net_profit: Amount = mine.iter().map(|b| b.net_profit).sum();
        let net_earnings = net_earnings_share(fica).apply(net_profit.clamp_low());
        let self_employment_income = if net_earnings >= MINIMUM_NET_EARNINGS {
            net_earnings
        } else {
            Amount::ZERO
        };
        let recorded = inputs
            .social_security_wages
            .iter()
            .find(|(o, _)| *o == owner)
            .and_then(|(_, w)| *w);
        let assumed = inputs
            .default_wages
            .iter()
            .find(|(o, _)| *o == owner)
            .map_or(Amount::ZERO, |(_, w)| *w);
        let social_security_wages = recorded.unwrap_or(assumed);
        let wage_base_left = (base - social_security_wages).clamp_low();
        let social_security_tax =
            double(fica.social_security_rate).apply(self_employment_income.min(wage_base_left));
        let medicare_tax = double(fica.medicare_rate).apply(self_employment_income);
        let tax = social_security_tax + medicare_tax;
        people.push(Person {
            owner,
            net_profit,
            net_earnings,
            self_employment_income,
            social_security_wages,
            wages_assumed: recorded.is_none(),
            wage_base_left,
            social_security_tax,
            medicare_tax,
            tax,
            // Half, to the cent, half-up.
            deduction: tax.scaled(1, 2),
        });
    }
    let self_employment_income: Amount = people.iter().map(|p| p.self_employment_income).sum();
    let threshold_left = (inputs.additional_medicare_threshold - inputs.medicare_wages).clamp_low();
    let over_threshold = (self_employment_income - threshold_left).clamp_low();
    ScheduleSe {
        tax: people.iter().map(|p| p.tax).sum(),
        deduction: people.iter().map(|p| p.deduction).sum(),
        people,
        additional_medicare: AdditionalMedicareSe {
            self_employment_income,
            threshold_left,
            over_threshold,
            tax: inputs.additional_medicare_rate.apply(over_threshold),
        },
    }
}

impl ScheduleSe {
    /// One business's share of its owner's tax and deduction, by its share
    /// of the owner's positive Schedule C profits (a business at a loss
    /// carries none). `None` when the owner has no Schedule SE.
    pub fn business_share(
        &self,
        owner: BusinessOwner,
        profit: Amount,
        profits: Amount,
    ) -> Option<(Amount, Amount)> {
        let p = self.people.iter().find(|p| p.owner == owner)?;
        if !profit.is_positive() || !profits.is_positive() {
            return Some((Amount::ZERO, Amount::ZERO));
        }
        let share = |x: Amount| x.scaled(profit.cents(), profits.cents());
        Some((share(p.tax), share(p.deduction)))
    }
}

#[cfg(test)]
mod tests;
