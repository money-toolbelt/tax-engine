//! § 199A on invented businesses, against the 2026 parameters (single:
//! threshold $201,750, phase-in range $75,000).

use super::*;
use crate::estimate::business::{Business, BusinessCost, BusinessOwner, CostCategory};
use crate::estimate::equipment::Context;
use crate::estimate::params::Params as AllParams;
use crate::estimate::{schedule_c, schedule_se};

fn d(dollars: i64) -> Amount {
    Amount::from_dollars(dollars)
}

fn cents(c: i64) -> Amount {
    Amount::from_cents(c)
}

fn business(profit: i64, wages: i64) -> Business {
    let mut costs = Vec::new();
    if wages > 0 {
        costs.push(BusinessCost {
            date: "2026-06-30".into(),
            amount: d(wages),
            category: CostCategory::Wages,
            ..BusinessCost::default()
        });
    }
    Business {
        began: Some("2025-01-01".into()),
        gross_receipts: d((profit + wages).max(0)),
        other_income: d((profit + wages).min(0)),
        costs,
        ..Business::default()
    }
}

fn cents_business(profit: i64) -> Business {
    Business {
        began: Some("2025-01-01".into()),
        gross_receipts: cents(profit),
        ..Business::default()
    }
}

fn run(businesses: &[Business], sstb: &[bool], taxable_income: i64) -> QbiDeduction {
    let p = AllParams::load(2026).unwrap();
    let c = schedule_c::compute(
        businesses,
        2026,
        &Context {
            status: FilingStatus::Single,
            wages: Amount::ZERO,
            section_179: &p.section_179.value,
        },
    );
    let se = schedule_se::compute(
        &c,
        &schedule_se::Inputs {
            fica: &p.fica.value,
            social_security_wages: [
                (BusinessOwner::Taxpayer, Some(Amount::ZERO)),
                (BusinessOwner::Spouse, None),
            ],
            default_wages: [
                (BusinessOwner::Taxpayer, Amount::ZERO),
                (BusinessOwner::Spouse, Amount::ZERO),
            ],
            additional_medicare_threshold: d(200_000),
            medicare_wages: Amount::ZERO,
            additional_medicare_rate: Rate::from_millionths(9_000),
        },
    );
    compute(
        &c,
        &se,
        sstb,
        &Inputs {
            params: &p.qbi.value,
            status: FilingStatus::Single,
            year: 2026,
            taxable_income: d(taxable_income),
            net_capital_gain: Amount::ZERO,
        },
    )
}

#[test]
fn below_the_threshold_twenty_percent_of_income_less_half_the_se_tax() {
    // 50,000 profit; Schedule SE 7,064.78, half 3,532.39; QBI 46,467.61.
    let q = run(&[business(50_000, 0)], &[], 100_000);
    assert_eq!(q.businesses[0].qbi, cents(4_646_761));
    assert_eq!(q.deduction, cents(929_352));
    assert_eq!(q.businesses[0].deduction, q.deduction);
    assert!(q.businesses[0].wage_limit.is_none());
}

#[test]
fn the_deduction_is_capped_at_twenty_percent_of_taxable_income() {
    let q = run(&[business(50_000, 0)], &[], 40_000);
    assert_eq!(q.income_cap, d(8_000));
    assert_eq!(q.deduction, d(8_000));
}

#[test]
fn above_the_range_the_w2_wage_limit_binds() {
    // 160,000 profit after 40,000 of wages; half the SE tax is 11,303.64.
    let q = run(&[business(160_000, 40_000)], &[], 300_000);
    let b = &q.businesses[0];
    assert_eq!(b.w2_wages, d(40_000));
    assert_eq!(b.qbi, cents(14_869_636));
    // 50% of wages (20,000) beats 25% (10,000); 20% of QBI is 29,739.27.
    assert_eq!(b.wage_limit, Some(d(20_000)));
    assert_eq!(q.deduction, d(20_000));
}

#[test]
fn inside_the_range_the_limit_phases_in() {
    // Half way through the range: half the excess over the limit comes off.
    let q = run(&[business(160_000, 40_000)], &[], 239_250);
    assert_eq!(q.over_threshold, d(37_500));
    // 29,739.27 − (9,739.27 × 50%, 4,869.64).
    assert_eq!(q.deduction, cents(2_486_963));
}

#[test]
fn a_service_business_above_the_range_counts_nothing() {
    let q = run(&[business(160_000, 40_000)], &[true], 300_000);
    assert_eq!(q.businesses[0].applicable_share, Rate::from_millionths(0));
    assert_eq!(q.deduction, Amount::ZERO);
    let below = run(&[business(50_000, 0)], &[true], 100_000);
    assert_eq!(below.deduction, cents(929_352));
}

#[test]
fn a_business_s_loss_nets_against_the_other_s_income() {
    // Owner's net 20,000: half the SE tax is 1,412.96, all on the profit.
    let q = run(&[business(30_000, 0), business(-10_000, 0)], &[], 100_000);
    assert_eq!(q.businesses[0].qbi, cents(2_858_704));
    assert_eq!(q.businesses[1].qbi, d(-10_000));
    assert_eq!(q.businesses[0].netted_qbi, cents(1_858_704));
    assert_eq!(q.deduction, cents(371_741));
    assert_eq!(q.businesses[1].deduction, Amount::ZERO);
}

#[test]
fn a_net_loss_carries_forward() {
    let q = run(&[business(-5_000, 0)], &[], 50_000);
    assert_eq!(q.deduction, Amount::ZERO);
    assert_eq!(q.loss_carryforward, d(5_000));
}

#[test]
fn the_minimum_deduction_lifts_a_small_one_to_four_hundred_dollars() {
    // 2,000 profit; half the SE tax 141.30; QBI 1,858.70; 20% is 371.74.
    let q = run(&[business(2_000, 0)], &[], 50_000);
    assert_eq!(q.combined, cents(37_174));
    assert!(q.minimum_applied);
    assert_eq!(q.deduction, d(400));
    // The $1,000 is of qualified income, after half the SE tax: a
    // 1,076.02 profit leaves exactly 1,000.00, 1,076.01 leaves 999.99.
    let at = run(&[cents_business(107_602)], &[], 50_000);
    assert_eq!(at.businesses[0].qbi, d(1_000));
    assert!(at.minimum_applied);
    assert_eq!(at.deduction, d(400));
    let under = run(&[cents_business(107_601)], &[], 50_000);
    assert_eq!(under.businesses[0].qbi, cents(99_999));
    assert!(!under.minimum_applied);
    assert_eq!(under.deduction, d(200));
    // Where 20% already exceeds $400 the minimum does nothing.
    let large = run(&[business(50_000, 0)], &[], 100_000);
    assert!(!large.minimum_applied);
    assert_eq!(large.deduction, cents(929_352));
}

fn equipment(placed: &str, dollars: i64) -> BusinessCost {
    BusinessCost {
        date: placed.into(),
        amount: d(dollars),
        category: CostCategory::Equipment,
        placed_in_service: Some(placed.into()),
        bonus: Some(false),
        ..BusinessCost::default()
    }
}

#[test]
fn equipment_s_unadjusted_basis_can_set_the_wage_limit() {
    // 10,000 of wages and a 1,000,000 machine placed in service this year:
    // 25% of wages plus 2.5% of the machine (27,500) beats 50% of wages.
    let mut b = business(400_000, 10_000);
    b.costs.push(equipment("2026-02-01", 1_000_000));
    let q = run(&[b], &[], 600_000);
    let r = &q.businesses[0];
    assert_eq!(r.ubia, d(1_000_000));
    assert_eq!(r.wage_limit, Some(d(27_500)));
}

#[test]
fn property_past_its_ten_year_period_leaves_the_basis() {
    // Placed in service in March 2016: its period ended March 2026. One
    // from March 2017 still counts.
    let mut b = business(200_000, 10_000);
    b.began = Some("2015-01-01".into());
    b.costs.push(equipment("2016-03-01", 100_000));
    b.costs.push(equipment("2017-03-01", 50_000));
    let q = run(&[b], &[], 600_000);
    assert_eq!(q.businesses[0].ubia, d(50_000));
}
