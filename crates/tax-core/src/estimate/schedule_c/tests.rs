//! Schedule C from a ledger: invented businesses and figures only.

use super::*;
use crate::estimate::business::{BusinessCost, CostCategory};

fn d(dollars: i64) -> Amount {
    Amount::from_dollars(dollars)
}

fn cost(date: &str, dollars: i64, category: CostCategory) -> BusinessCost {
    BusinessCost {
        date: date.into(),
        amount: d(dollars),
        category,
        ..BusinessCost::default()
    }
}

fn business(began: Option<&str>, receipts: i64, costs: Vec<BusinessCost>) -> Business {
    Business {
        name: "Example Studio".into(),
        began: began.map(str::to_string),
        gross_receipts: d(receipts),
        costs,
        ..Business::default()
    }
}

#[test]
fn the_first_year_deduction_phases_down_dollar_for_dollar_over_fifty_thousand() {
    // Reg. § 1.195-1(c): the full $5,000 up to a $50,000 pool, nothing at
    // $55,000 or more, and never more than the pool itself.
    assert_eq!(startup_first_year(d(3_000)), d(3_000));
    assert_eq!(startup_first_year(d(50_000)), d(5_000));
    assert_eq!(startup_first_year(d(52_000)), d(3_000));
    assert_eq!(startup_first_year(d(55_000)), Amount::ZERO);
    assert_eq!(startup_first_year(d(80_000)), Amount::ZERO);
}

#[test]
fn start_up_costs_amortize_from_the_month_the_business_began() {
    // $23,000 pool, begun in July: $5,000 now, $18,000 over 180 months,
    // six of them (July–December) this year: $18,000 × 6 / 180 = $600.
    let s = startup_costs(d(23_000), Some((2026, 7)), 2026);
    assert_eq!(s.first_year_deduction, d(5_000));
    assert_eq!(s.amortizable, d(18_000));
    assert_eq!(s.months_this_year, 6);
    assert_eq!(s.amortization, d(600));
    assert_eq!(s.deduction, d(5_600));
    assert_eq!(s.remaining, d(17_400));
    assert_eq!(s.rule, "sec195.startup");
    // The next year: no first-year deduction, twelve months.
    let next = startup_costs(d(23_000), Some((2026, 7)), 2027);
    assert_eq!(next.first_year_deduction, Amount::ZERO);
    assert_eq!(next.months_this_year, 12);
    assert_eq!(next.amortization, d(1_200));
}

#[test]
fn the_years_of_amortization_sum_to_the_pool_to_the_cent() {
    // An awkward pool: 100,000.07 less nothing first-year (over $55,000).
    let pool = Amount::from_cents(10_000_007);
    let mut total = Amount::ZERO;
    for year in 2026..=2042 {
        let s = startup_costs(pool, Some((2026, 3)), year);
        total += s.deduction;
        if year == 2041 {
            // March 2026 + 180 months ends February 2041.
            assert_eq!(s.months_this_year, 2);
        }
        if year == 2042 {
            assert_eq!(s.months_this_year, 0);
            assert_eq!(s.remaining, Amount::ZERO);
        }
    }
    assert_eq!(total, pool);
}

#[test]
fn a_business_not_yet_begun_deducts_nothing_and_holds_its_pool() {
    let s = startup_costs(d(4_000), None, 2026);
    assert_eq!(s.deduction, Amount::ZERO);
    assert_eq!(s.remaining, d(4_000));
    assert_eq!(s.rule, "sec195.not_begun");
    // Begun after the tax year: the same.
    let later = startup_costs(d(4_000), Some((2027, 2)), 2026);
    assert_eq!(later.deduction, Amount::ZERO);
    assert_eq!(later.began_month.as_deref(), Some("2027-02"));
}

#[test]
fn each_cost_gets_its_treatment_from_its_date_and_category() {
    let b = business(
        Some("2026-04-01"),
        20_000,
        vec![
            cost("2026-02-10", 1_200, CostCategory::LegalProfessional), // start-up
            cost("2026-03-01", 300, CostCategory::Organizational),      // start-up
            cost("2026-03-15", 2_000, CostCategory::Equipment),         // capital
            cost("2026-05-01", 900, CostCategory::Advertising),         // line 8
            cost("2026-06-01", 400, CostCategory::Meals),               // line 24b, half
            cost("2027-01-05", 50, CostCategory::Office),               // later year
        ],
    );
    let r = compute_business(0, &b, 2026, &[]);
    let treatments: Vec<Treatment> = r.costs.iter().map(|c| c.treatment).collect();
    assert_eq!(
        treatments,
        [
            Treatment::StartUp,
            Treatment::StartUp,
            Treatment::Capital,
            Treatment::Expense,
            Treatment::Expense,
            Treatment::LaterYear,
        ]
    );
    assert_eq!(r.costs[1].rule, "sec195.organizational");
    assert_eq!(r.costs[4].deductible, d(200));
    assert_eq!(r.costs[4].line, Some("24b"));
    assert_eq!(r.capital_costs, d(2_000));
    // Pool $1,500, all deducted in the first year.
    let s = r.startup.as_ref().unwrap();
    assert_eq!(s.pool, d(1_500));
    assert_eq!(s.deduction, d(1_500));
    assert_eq!(
        r.lines,
        vec![("8", d(900)), ("24b", d(200)), ("27a", d(1_500))]
    );
    assert_eq!(r.total_expenses, d(2_600));
    assert_eq!(r.net_profit, d(17_400));
}

#[test]
fn only_the_business_share_is_deducted() {
    let mut phone = cost("2026-05-01", 1_000, CostCategory::Utilities);
    phone.business_use = Some("62.5".into());
    let mut lunch = cost("2026-05-02", 100, CostCategory::Meals);
    lunch.business_use = Some("50".into());
    let r = compute_business(
        0,
        &business(Some("2026-01-01"), 0, vec![phone, lunch]),
        2026,
        &[],
    );
    assert_eq!(r.costs[0].business_amount, d(625));
    assert_eq!(r.costs[0].deductible, d(625));
    // A meal: half of its business half.
    assert_eq!(r.costs[1].deductible, d(25));
    assert_eq!(r.net_profit, d(-650));
    let s = ScheduleC {
        net: r.net_profit,
        businesses: vec![r],
        equipment: Equipment::default(),
    };
    let ids = s.rule_ids();
    assert!(ids.contains(&"schedule_c.business_use"), "{ids:?}");
    assert!(ids.contains(&"schedule_c.loss"), "{ids:?}");
}

#[test]
fn a_cost_from_an_earlier_year_after_the_start_is_not_deducted_again() {
    let b = business(
        Some("2025-03-01"),
        0,
        vec![
            cost("2025-01-15", 800, CostCategory::Advertising), // start-up, 2025 start
            cost("2025-06-01", 500, CostCategory::Supplies),    // its own year
            cost("2026-02-01", 100, CostCategory::Supplies),    // this year
        ],
    );
    let r = compute_business(0, &b, 2026, &[]);
    assert_eq!(r.costs[1].treatment, Treatment::PriorYear);
    assert_eq!(r.costs[1].deductible, Amount::ZERO);
    // The $800 pool was deducted whole in 2025; nothing amortizes in 2026.
    let s = r.startup.as_ref().unwrap();
    assert_eq!(s.first_year_deduction, Amount::ZERO);
    assert_eq!(s.deduction, Amount::ZERO);
    assert_eq!(r.total_expenses, d(100));
}

#[test]
fn every_business_on_the_return_sums_into_the_net() {
    let a = business(
        Some("2026-01-01"),
        10_000,
        vec![cost("2026-02-01", 1_000, CostCategory::Supplies)],
    );
    let b = business(
        Some("2026-01-01"),
        0,
        vec![cost("2026-02-01", 3_000, CostCategory::Office)],
    );
    let p = crate::estimate::params::Params::load(2026).unwrap();
    let c = compute(
        &[a, b],
        2026,
        &equipment::Context {
            status: crate::estimate::FilingStatus::Single,
            wages: Amount::ZERO,
            section_179: &p.section_179.value,
        },
    );
    assert_eq!(c.businesses.len(), 2);
    assert_eq!(c.net, d(6_000));
}

#[test]
fn every_rule_a_treatment_can_name_is_in_the_catalog() {
    use crate::estimate::rules;
    for id in [
        "schedule_c",
        "schedule_c.entity",
        "schedule_c.loss",
        "schedule_c.business_use",
        "schedule_c.capital",
        "schedule_c.timing",
        "schedule_c.meals",
        "schedule_c.ordinary_necessary",
        "sec195.startup",
        "sec195.not_begun",
        "sec195.organizational",
    ] {
        assert!(
            rules::get(id).is_some(),
            "rule {id} missing from params/rules.json"
        );
    }
}

#[test]
fn formation_costs_after_the_start_are_other_expenses_and_equipment_before_it_is_capital() {
    let b = business(
        Some("2026-03-01"),
        0,
        vec![
            cost("2026-02-01", 700, CostCategory::Equipment), // before the start
            cost("2026-04-01", 250, CostCategory::Organizational), // after it
        ],
    );
    let r = compute_business(0, &b, 2026, &[]);
    assert_eq!(r.costs[0].treatment, Treatment::Capital);
    assert_eq!(r.costs[1].treatment, Treatment::Expense);
    assert_eq!(r.costs[1].line, Some(CostCategory::Organizational.line()));
    assert_eq!(r.costs[1].deductible, d(250));
    assert_eq!(r.costs[1].rule, "sec195.organizational");
    // Nothing reached the § 195 pool.
    assert!(r.startup.is_none());
    assert_eq!(r.net_profit, d(-250));
}

#[test]
fn a_pool_of_fifty_five_thousand_or_more_takes_no_first_year_deduction() {
    let b = business(
        Some("2026-07-01"),
        0,
        vec![cost("2026-01-05", 72_000, CostCategory::LegalProfessional)],
    );
    let r = compute_business(0, &b, 2026, &[]);
    let s = r.startup.as_ref().unwrap();
    assert_eq!(s.first_year_deduction, Amount::ZERO);
    // $72,000 over 180 months, six of them: $2,400.
    assert_eq!(s.amortization, d(2_400));
    assert_eq!(r.net_profit, d(-2_400));
}
