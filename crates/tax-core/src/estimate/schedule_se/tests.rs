//! Schedule SE on invented figures, against the 2026 parameters (wage base
//! $184,500; employee rates 6.2% and 1.45%).

use super::*;
use crate::estimate::business::Business;
use crate::estimate::equipment::Context;
use crate::estimate::params::Params;
use crate::estimate::schedule_c;
use crate::estimate::FilingStatus;

fn d(dollars: i64) -> Amount {
    Amount::from_dollars(dollars)
}

fn business(owner: BusinessOwner, profit: i64) -> Business {
    // A loss is other income below zero: the ledger has no costs.
    Business {
        owner,
        began: Some("2025-01-01".into()),
        gross_receipts: d(profit.max(0)),
        other_income: d(profit.min(0)),
        ..Business::default()
    }
}

fn cents_business(profit: i64) -> Business {
    Business {
        began: Some("2025-01-01".into()),
        gross_receipts: Amount::from_cents(profit),
        ..Business::default()
    }
}

fn run(businesses: &[Business], ss_wages: [Option<i64>; 2], medicare_wages: i64) -> ScheduleSe {
    let p = Params::load(2026).unwrap();
    let c = schedule_c::compute(
        businesses,
        2026,
        &Context {
            status: FilingStatus::Mfj,
            wages: Amount::ZERO,
            section_179: &p.section_179.value,
        },
    );
    compute(
        &c,
        &Inputs {
            fica: &p.fica.value,
            social_security_wages: [
                (BusinessOwner::Taxpayer, ss_wages[0].map(d)),
                (BusinessOwner::Spouse, ss_wages[1].map(d)),
            ],
            default_wages: [
                (BusinessOwner::Taxpayer, Amount::ZERO),
                (BusinessOwner::Spouse, Amount::ZERO),
            ],
            additional_medicare_threshold: d(200_000),
            medicare_wages: d(medicare_wages),
            additional_medicare_rate: Rate::from_millionths(9_000),
        },
    )
}

#[test]
fn a_profit_pays_fifteen_point_three_percent_of_ninety_two_point_three_five() {
    let se = run(
        &[business(BusinessOwner::Taxpayer, 20_000)],
        [None, None],
        0,
    );
    let p = &se.people[0];
    assert_eq!(p.net_earnings, d(18_470));
    // 12.4% and 2.9% of 18,470.
    assert_eq!(p.social_security_tax, Amount::from_cents(229_028));
    assert_eq!(p.medicare_tax, Amount::from_cents(53_563));
    assert_eq!(se.tax, Amount::from_cents(282_591));
    // Half of 2,825.91, half-up.
    assert_eq!(se.deduction, Amount::from_cents(141_296));
    assert!(p.wages_assumed);
}

#[test]
fn under_four_hundred_dollars_of_net_earnings_owes_nothing() {
    // 433 × 92.35% = 399.88.
    let se = run(&[business(BusinessOwner::Taxpayer, 433)], [None, None], 0);
    assert_eq!(se.people[0].net_earnings, Amount::from_cents(39_988));
    assert_eq!(se.tax, Amount::ZERO);
    // At the cent: 433.12 × 92.35% rounds to 399.99, 433.13 to 400.00, the
    // first amount that owes.
    let below = run(&[cents_business(43_312)], [None, None], 0);
    assert_eq!(below.people[0].net_earnings, Amount::from_cents(39_999));
    assert_eq!(below.tax, Amount::ZERO);
    let at = run(&[cents_business(43_313)], [None, None], 0);
    assert_eq!(at.people[0].net_earnings, d(400));
    assert_eq!(at.people[0].self_employment_income, d(400));
    // 12.4% and 2.9% of 400.
    assert_eq!(at.tax, Amount::from_cents(6_120));
}

#[test]
fn wages_use_up_the_social_security_wage_base_first() {
    let se = run(
        &[business(BusinessOwner::Taxpayer, 20_000)],
        [Some(180_000), None],
        0,
    );
    let p = &se.people[0];
    assert_eq!(p.wage_base_left, d(4_500));
    // 12.4% of the 4,500 left; Medicare on all 18,470.
    assert_eq!(p.social_security_tax, d(558));
    assert_eq!(p.medicare_tax, Amount::from_cents(53_563));
    assert!(!p.wages_assumed);
}

#[test]
fn a_loss_offsets_its_owner_s_profits_but_not_the_other_spouse_s() {
    let se = run(
        &[
            business(BusinessOwner::Taxpayer, 20_000),
            business(BusinessOwner::Taxpayer, -5_000),
            business(BusinessOwner::Spouse, -3_000),
        ],
        [None, None],
        0,
    );
    let taxpayer = &se.people[0];
    assert_eq!(taxpayer.net_profit, d(15_000));
    assert_eq!(taxpayer.net_earnings, Amount::from_cents(1_385_250));
    let spouse = &se.people[1];
    assert_eq!(spouse.owner, BusinessOwner::Spouse);
    assert_eq!(spouse.tax, Amount::ZERO);
    assert_eq!(se.tax, taxpayer.tax);
}

#[test]
fn additional_medicare_tax_reaches_self_employment_income_over_what_wages_leave() {
    let se = run(
        &[business(BusinessOwner::Taxpayer, 20_000)],
        [None, None],
        190_000,
    );
    let a = &se.additional_medicare;
    assert_eq!(a.self_employment_income, d(18_470));
    assert_eq!(a.threshold_left, d(10_000));
    assert_eq!(a.over_threshold, d(8_470));
    // 0.9% of 8,470.
    assert_eq!(a.tax, Amount::from_cents(7_623));
}

#[test]
fn each_profitable_business_carries_its_share_of_its_owner_s_tax() {
    let se = run(
        &[
            business(BusinessOwner::Taxpayer, 30_000),
            business(BusinessOwner::Taxpayer, 10_000),
        ],
        [None, None],
        0,
    );
    let (tax, _) = se
        .business_share(BusinessOwner::Taxpayer, d(30_000), d(40_000))
        .unwrap();
    assert_eq!(tax, se.tax.scaled(3, 4));
    assert_eq!(
        se.business_share(BusinessOwner::Taxpayer, d(-1_000), d(40_000)),
        Some((Amount::ZERO, Amount::ZERO))
    );
    assert_eq!(
        se.business_share(BusinessOwner::Spouse, d(1_000), d(1_000)),
        None
    );
}
