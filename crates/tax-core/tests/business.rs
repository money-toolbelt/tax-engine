//! The Schedule C block of `tax-estimate/v1` (money-toolbelt/tax-engine#24)
//! on an invented household: a business begun in March with start-up
//! costs, expenses, § 179 equipment bought in installments and a de minimis
//! item, and a second business not yet begun.

use std::path::Path;

use serde_json::Value;
use tax_core::drive::{Backend, MemoryRoot};
use tax_core::store::Store;

fn estimate() -> Value {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/business/root");
    let scenario = "estimates/2026-scenario.json";
    let text = std::fs::read_to_string(root.join(scenario)).unwrap();
    let store = Store::new(Backend::new(MemoryRoot::new(vec![(
        scenario.to_string(),
        text,
    )])));
    tax_core::commands::estimate::estimate(&store, 2026, "2026-09-30").unwrap()
}

fn money(v: &Value) -> &str {
    v["amount"].as_str().unwrap()
}

fn rule<'a>(b: &'a Value, id: &str) -> &'a Value {
    b["rules"]
        .as_array()
        .unwrap()
        .iter()
        .find(|r| r["id"] == id)
        .unwrap_or_else(|| panic!("rule {id} missing"))
}

#[test]
fn a_begun_business_reports_its_schedule_c_with_the_rules_behind_it() {
    let v = estimate();
    // 30,000 less: start-up 5,055.56 + de minimis 900 (27a), § 179 4,000
    // (13), supplies 2,000, half the 120 meal, half the 1,200 utilities.
    assert_eq!(money(&v["income"]["schedule_c_net"]), "17384.44");
    let b = &v["business"][0];
    assert_eq!(b["id"], "studio");
    assert_eq!(b["status"], "begun");
    assert_eq!(b["begin_date"], "2026-03-01");
    assert_eq!(money(&b["expenses"]), "12615.56");
    assert_eq!(money(&b["net_profit"]), "17384.44");
    // Schedule SE: 92.35% of 17,384.44 is 16,054.53; 12.4% of it is
    // 1,990.76 and 2.9% is 465.58. The business carries all of its owner's.
    assert_eq!(money(&b["se_tax"]), "2456.34");
    assert_eq!(money(&b["se_tax_deduction"]), "1228.17");
    assert_eq!(money(&rule(b, "se_tax")["amount"]), "2456.34");
    // § 199A: 17,384.44 less 1,228.17 is 16,156.27; 20% is 3,231.25, under
    // 20% of taxable income (66,156.27 AGI less the 16,100 standard
    // deduction, 50,056.27).
    assert_eq!(money(&b["qbi_deduction"]), "3231.25");
    assert_eq!(money(&v["qbi"]["taxable_income"]), "50056.27");
    assert_eq!(money(&v["taxable_income"]["total"]), "46825.02");
    assert_eq!(money(&rule(b, "qbi")["amount"]), "3231.25");
    let se = &v["schedule_se"];
    assert_eq!(money(&se["people"][0]["net_earnings"]), "16054.53");
    // One earner: the box-1 wages stand in for Social Security wages.
    assert_eq!(money(&se["people"][0]["social_security_wages"]), "50000.00");
    assert_eq!(se["people"][0]["social_security_wages_assumed"], true);
    assert_eq!(money(&v["adjustments"]["self_employment_tax"]), "1228.17");
    let lines: Vec<(&str, &str)> = b["lines"]
        .as_array()
        .unwrap()
        .iter()
        .map(|l| (l["line"].as_str().unwrap(), money(&l["amount"])))
        .collect();
    assert_eq!(
        lines,
        [
            ("13", "4000.00"),
            ("22", "2000.00"),
            ("24b", "60.00"),
            ("25", "600.00"),
            ("27a", "5955.56"),
        ]
    );
    // § 195: 5,000 the first year, 1,000 over 180 months from March.
    assert_eq!(money(&b["startup"]["deduction"]), "5055.56");
    assert_eq!(money(&b["startup"]["carried_forward"]), "944.44");
    let startup = rule(b, "sec195.startup");
    assert_eq!(money(&startup["amount"]), "5055.56");
    assert_eq!(
        startup["figures"],
        serde_json::json!(["businesses.0.costs.0.amount"])
    );
    let citation = startup["citation"].as_array().unwrap();
    assert!(citation[0]["text"]
        .as_str()
        .unwrap()
        .starts_with("IRC § 195"));
    assert!(citation[0]["url"]
        .as_str()
        .unwrap()
        .starts_with("https://www.law.cornell.edu/"));
    // The workstation: two installments, one asset, expensed under § 179.
    let ws = &b["assets"][0];
    assert_eq!(ws["rows"], serde_json::json!([4, 5]));
    assert_eq!(money(&ws["section_179_allowed"]), "4000.00");
    let s179 = rule(b, "sec179");
    assert_eq!(money(&s179["amount"]), "4000.00");
    assert_eq!(s179["params"], "section_179");
    assert_eq!(
        s179["figures"],
        serde_json::json!(["businesses.0.costs.4.amount", "businesses.0.costs.5.amount"])
    );
    assert_eq!(money(&rule(b, "de_minimis")["amount"]), "900.00");
    assert!(rule(b, "schedule_c.business_use")["amount"].is_null());
    assert!(rule(b, "equipment.installments")["explanation"]
        .as_str()
        .unwrap()
        .contains("installments"));
    // Catalog order: the Schedule C rule first.
    assert_eq!(b["rules"][0]["id"], "schedule_c");
    assert_eq!(money(&v["form_4562"]["section_179"]["allowed"]), "4000.00");
}

#[test]
fn a_business_not_begun_carries_its_start_up_costs_forward() {
    let v = estimate();
    let b = &v["business"][1];
    // No `id` in the scenario: the position stands in.
    assert_eq!(b["id"], "1");
    assert_eq!(b["status"], "not_begun");
    assert!(b["begin_date"].is_null());
    assert_eq!(money(&b["net_profit"]), "0.00");
    assert_eq!(money(&b["startup"]["deduction"]), "0.00");
    // No profit: none of its owner's self-employment tax.
    assert_eq!(money(&b["se_tax"]), "0.00");
    assert_eq!(money(&b["qbi_deduction"]), "0.00");
    assert_eq!(money(&b["startup"]["carried_forward"]), "3000.00");
    let waiting = rule(b, "sec195.not_begun");
    assert_eq!(money(&waiting["amount"]), "3000.00");
    assert!(waiting["explanation"]
        .as_str()
        .unwrap()
        .contains("has not begun yet"));
    assert!(v["warnings"]
        .as_array()
        .unwrap()
        .iter()
        .any(|w| w["code"] == "business_not_begun"));
}

#[test]
fn every_rule_carries_a_linked_citation() {
    let catalog: Value = serde_json::from_str(tax_core::estimate::rules::RULES_JSON).unwrap();
    for r in catalog["rules"].as_array().unwrap() {
        let c = r["citation"].as_array().unwrap();
        assert!(c.iter().any(|c| c["url"].is_string()), "{}", r["id"]);
    }
}
