//! Equipment depreciation from a ledger: invented items and figures only.
//! Percentages are Pub 946 Tables A-1 to A-5.

use super::*;
use crate::estimate::business::{Business, BusinessCost};
use crate::estimate::params::Params;
use crate::estimate::schedule_c::{self, ScheduleC, Treatment};

fn d(dollars: i64) -> Amount {
    Amount::from_dollars(dollars)
}

fn params() -> Params {
    Params::load(2026).unwrap()
}

fn equipment(date: &str, dollars: i64, placed: Option<&str>) -> BusinessCost {
    BusinessCost {
        date: date.into(),
        amount: d(dollars),
        category: CostCategory::Equipment,
        placed_in_service: placed.map(str::to_string),
        ..BusinessCost::default()
    }
}

fn business(receipts: i64, costs: Vec<BusinessCost>) -> Business {
    Business {
        began: Some("2026-01-01".into()),
        gross_receipts: d(receipts),
        costs,
        ..Business::default()
    }
}

fn run(b: &[Business], year: i64, wages: i64) -> ScheduleC {
    let p = params();
    schedule_c::compute(
        b,
        year,
        &Context {
            status: FilingStatus::Single,
            wages: d(wages),
            section_179: &p.section_179.value,
        },
    )
}

fn no_bonus(mut c: BusinessCost) -> BusinessCost {
    c.bonus = Some(false);
    c
}

#[test]
fn every_table_column_sums_to_one_hundred_percent() {
    assert_eq!(HY_5.iter().sum::<i64>(), HUNDRED);
    assert_eq!(HY_7.iter().sum::<i64>(), HUNDRED);
    for q in 0..4 {
        assert_eq!(MQ_5[q].iter().sum::<i64>(), HUNDRED, "5-year Q{}", q + 1);
        assert_eq!(MQ_7[q].iter().sum::<i64>(), HUNDRED, "7-year Q{}", q + 1);
    }
}

#[test]
fn bonus_is_one_hundred_percent_after_january_19_2025_and_phases_down_before() {
    assert_eq!(
        bonus_rate((2025, 1, 20), 2026),
        Rate::from_millionths(1_000_000)
    );
    assert_eq!(
        bonus_rate((2025, 1, 19), 2026),
        Rate::from_millionths(200_000)
    );
    assert_eq!(
        bonus_rate((2024, 6, 1), 2025),
        Rate::from_millionths(400_000)
    );
    assert_eq!(bonus_rate((2024, 6, 1), 2027), Rate::from_millionths(0));
}

#[test]
fn a_computer_bought_this_year_is_expensed_by_bonus_depreciation() {
    let c = run(
        &[business(
            10_000,
            vec![equipment("2026-05-01", 3_000, Some("2026-05-10"))],
        )],
        2026,
        0,
    );
    let a = &c.equipment.assets[0];
    assert_eq!(a.method, Method::Gds);
    assert_eq!(a.bonus, d(3_000));
    assert_eq!(a.deduction, d(3_000));
    assert_eq!(c.businesses[0].lines, vec![("13", d(3_000))]);
    assert_eq!(c.net, d(7_000));
    assert!(a.rules.contains(&"bonus"), "{:?}", a.rules);
}

#[test]
fn without_bonus_macrs_follows_the_half_year_table_year_after_year() {
    let b = [business(
        0,
        vec![no_bonus(equipment(
            "2026-03-01",
            10_000,
            Some("2026-03-01"),
        ))],
    )];
    // 20%, then 32%, 19.2%, 11.52%, 11.52%, 5.76%, then nothing.
    for (year, want) in [
        (2026, 200_000),
        (2027, 320_000),
        (2028, 192_000),
        (2029, 115_200),
        (2030, 115_200),
        (2031, 57_600),
        (2032, 0),
    ] {
        let a = &run(&b, year, 0).equipment.assets[0];
        assert_eq!(a.deduction, Amount::from_cents(want), "{year}");
        assert_eq!(a.recovery_year, year - 2025);
    }
}

#[test]
fn more_than_forty_percent_in_the_last_quarter_switches_to_mid_quarter() {
    // $1,000 in February and $9,000 in November: 90% in Q4.
    let c = run(
        &[business(
            0,
            vec![
                no_bonus(equipment("2026-02-01", 1_000, Some("2026-02-01"))),
                no_bonus(equipment("2026-11-01", 9_000, Some("2026-11-01"))),
            ],
        )],
        2026,
        0,
    );
    let mq = c.equipment.mid_quarter.as_ref().unwrap();
    assert!(mq.applies);
    assert_eq!(mq.fourth_quarter_basis, d(9_000));
    // Q1: 35% of 1,000; Q4: 5% of 9,000.
    assert_eq!(
        c.equipment.assets[0].convention,
        Some(Convention::MidQuarter(1))
    );
    assert_eq!(c.equipment.assets[0].depreciation, d(350));
    assert_eq!(c.equipment.assets[1].depreciation, d(450));
    assert!(c.equipment.assets[1].rules.contains(&"macrs.mid_quarter"));
    // Exactly 40% stays half-year.
    let even = run(
        &[business(
            0,
            vec![
                no_bonus(equipment("2026-02-01", 6_000, Some("2026-02-01"))),
                no_bonus(equipment("2026-11-01", 4_000, Some("2026-11-01"))),
            ],
        )],
        2026,
        0,
    );
    assert!(!even.equipment.mid_quarter.as_ref().unwrap().applies);
}

#[test]
fn an_item_acquired_before_the_obbba_date_takes_the_phase_down_rate() {
    let mut c = equipment("2024-12-01", 10_000, Some("2026-02-01"));
    c.acquired = Some("2024-12-01".into());
    let a = &run(&[business(0, vec![c])], 2026, 0).equipment.assets[0];
    // 20% bonus, then 20% of the 8,000 left.
    assert_eq!(a.bonus, d(2_000));
    assert_eq!(a.depreciation, d(1_600));
    assert_eq!(a.deduction, d(3_600));
}

#[test]
fn section_179_expenses_the_business_share_within_the_income_limit() {
    let mut c = equipment("2026-04-01", 5_000, Some("2026-04-01"));
    c.section_179 = true;
    c.business_use = Some("80".into());
    let s = run(&[business(0, vec![c])], 2026, 50_000);
    let a = &s.equipment.assets[0];
    assert_eq!(a.section_179_allowed, d(4_000));
    assert_eq!(a.bonus, Amount::ZERO);
    assert_eq!(a.deduction, d(4_000));
    let y = s.equipment.section_179.as_ref().unwrap();
    assert_eq!(y.limit, d(2_560_000));
    assert_eq!(y.allowed, d(4_000));
    assert_eq!(y.carryover, Amount::ZERO);
}

#[test]
fn section_179_beyond_business_income_carries_over() {
    let mut c = no_bonus(equipment("2026-04-01", 3_000, Some("2026-04-01")));
    c.section_179 = true;
    let s = run(&[business(1_000, vec![c])], 2026, 0);
    let y = s.equipment.section_179.as_ref().unwrap();
    assert_eq!(y.business_income_limit, d(1_000));
    assert_eq!(y.allowed, d(1_000));
    assert_eq!(y.carryover, d(2_000));
    // The basis is still reduced by the full election: no MACRS remains.
    assert_eq!(s.equipment.assets[0].depreciable_basis, Amount::ZERO);
    assert!(s
        .equipment
        .warnings
        .iter()
        .any(|(c, _)| *c == "section_179_carryover"));
}

#[test]
fn section_179_needs_more_than_half_business_use() {
    let mut c = equipment("2026-04-01", 2_000, Some("2026-04-01"));
    c.section_179 = true;
    c.business_use = Some("50".into());
    let s = run(&[business(0, vec![c])], 2026, 50_000);
    let a = &s.equipment.assets[0];
    assert_eq!(a.section_179_elected, Amount::ZERO);
    // A computer is not listed: bonus still applies to its business half.
    assert_eq!(a.bonus, d(1_000));
    assert!(s
        .equipment
        .warnings
        .iter()
        .any(|(c, _)| *c == "section_179_needs_business_use"));
}

#[test]
fn listed_property_at_half_use_or_less_is_straight_line_ads() {
    let mut c = equipment("2026-03-01", 10_000, Some("2026-03-01"));
    c.listed = true;
    c.business_use = Some("40".into());
    let b = [business(0, vec![c])];
    // $4,000 over 5 years, half-year: 10%, then 20%.
    let first = &run(&b, 2026, 0).equipment.assets[0];
    assert_eq!(first.method, Method::AdsStraightLine);
    assert_eq!(first.bonus, Amount::ZERO);
    assert_eq!(first.deduction, d(400));
    assert_eq!(run(&b, 2027, 0).equipment.assets[0].deduction, d(800));
    let total: Amount = (2026..=2032)
        .map(|y| run(&b, y, 0).equipment.assets[0].deduction)
        .sum();
    assert_eq!(total, d(4_000));
}

#[test]
fn the_de_minimis_safe_harbor_expenses_a_small_item_in_the_year_paid() {
    let mut b = business(0, vec![equipment("2026-04-01", 2_000, Some("2026-04-02"))]);
    b.de_minimis_years = vec![2026];
    b.accounting_policy_since = Some("2025-12-01".into());
    let s = run(std::slice::from_ref(&b), 2026, 0);
    assert_eq!(s.equipment.assets[0].method, Method::DeMinimis);
    assert_eq!(s.equipment.assets[0].deduction, Amount::ZERO);
    assert_eq!(s.businesses[0].costs[0].treatment, Treatment::Expense);
    assert_eq!(s.businesses[0].costs[0].rule, "de_minimis");
    assert_eq!(s.businesses[0].lines, vec![("27a", d(2_000))]);
    // Not deducted again the next year.
    assert_eq!(run(std::slice::from_ref(&b), 2027, 0).net, Amount::ZERO);

    // A procedure adopted after the year began: depreciated instead.
    b.accounting_policy_since = Some("2026-02-01".into());
    let late = run(std::slice::from_ref(&b), 2026, 0);
    assert_eq!(late.equipment.assets[0].method, Method::Gds);
    assert!(late
        .equipment
        .warnings
        .iter()
        .any(|(c, _)| *c == "de_minimis_policy_missing"));
}

#[test]
fn installments_of_one_item_form_its_basis_whenever_paid() {
    let mut first = equipment("2026-02-01", 1_500, Some("2026-03-01"));
    first.item = Some("camera".into());
    let mut second = equipment("2027-02-01", 1_500, Some("2026-03-01"));
    second.item = Some("camera".into());
    let mut b = business(0, vec![first, second]);
    // Over $2,500 in total: never de minimis, even if elected.
    b.de_minimis_years = vec![2026];
    b.accounting_policy_since = Some("2025-01-01".into());
    let s = run(&[b], 2026, 0);
    assert_eq!(s.equipment.assets.len(), 1);
    let a = &s.equipment.assets[0];
    assert_eq!(a.asset.cost, d(3_000));
    assert_eq!(a.deduction, d(3_000));
    assert!(a.rules.contains(&"equipment.installments"));
}

#[test]
fn equipment_bought_before_the_business_began_is_in_service_from_the_start() {
    let mut b = business(
        0,
        vec![no_bonus(equipment(
            "2025-11-01",
            10_000,
            Some("2025-12-01"),
        ))],
    );
    b.began = Some("2026-02-01".into());
    let s = run(&[b.clone()], 2026, 0);
    assert_eq!(
        s.equipment.assets[0].placed_in_service.as_deref(),
        Some("2026-02-01")
    );
    assert_eq!(s.equipment.assets[0].recovery_year, 1);
    assert_eq!(s.equipment.assets[0].deduction, d(2_000));
    // Nothing in 2025, before the business began.
    assert_eq!(
        run(&[b], 2025, 0).equipment.assets[0].deduction,
        Amount::ZERO
    );
}

#[test]
fn equipment_not_yet_in_service_deducts_nothing_and_is_named() {
    let s = run(
        &[business(0, vec![equipment("2026-12-20", 1_000, None)])],
        2026,
        0,
    );
    assert_eq!(s.equipment.assets[0].method, Method::NotInService);
    assert_eq!(s.net, Amount::ZERO);
    assert!(s
        .equipment
        .warnings
        .iter()
        .any(|(c, _)| *c == "business_equipment_not_in_service"));
}

#[test]
fn every_rule_an_asset_can_name_is_in_the_catalog() {
    for id in [
        "equipment.placed_in_service",
        "equipment.installments",
        "sec179",
        "sec179.business_use",
        "bonus",
        "bonus.elect_out",
        "macrs.gds",
        "macrs.mid_quarter",
        "listed.ads",
        "de_minimis",
    ] {
        assert!(
            crate::estimate::rules::get(id).is_some(),
            "rule {id} missing from params/rules.json"
        );
    }
}

#[test]
fn de_minimis_skips_an_item_with_an_unreadable_row_instead_of_panicking() {
    let mut b = business(0, vec![equipment("not a date", 500, Some("2026-04-02"))]);
    b.de_minimis_years = vec![2026];
    b.accounting_policy_since = Some("2025-12-01".into());
    let mut a = assets(std::slice::from_ref(&b));
    let mut notes = Vec::new();
    de_minimis(std::slice::from_ref(&b), &mut a, &mut notes);
    assert_eq!(a[0].de_minimis_year, None);
}
