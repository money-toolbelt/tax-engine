//! Form 8606 against hand-filled forms. Every figure is synthetic. The
//! expected lines are worked here by hand, in line order, with line 10 to
//! six places and lines 11–12 to the cent (see the module doc).

use super::*;
use crate::estimate::engine::{compute, ClosingBalances, Estimate};
use crate::estimate::params::Params;
use crate::estimate::scenario::Scenario;
use serde_json::{json, Value};

const AS_OF: &str = "2026-10-01";

fn scenario(mut v: Value) -> Scenario {
    v["schema"] = json!("estimate-scenario/v1");
    Scenario::from_value(&v, 2026, "test").unwrap()
}

fn estimate(v: Value) -> Estimate {
    compute(&Params::load(2026).unwrap(), &scenario(v), AS_OF)
}

fn cents(c: i64) -> Amount {
    Amount::from_cents(c)
}

fn d(dollars: i64) -> Amount {
    Amount::from_dollars(dollars)
}

fn form(e: &Estimate, owner: IraOwner) -> &Form8606 {
    e.ira_8606
        .iter()
        .find(|f| f.owner == owner)
        .unwrap_or_else(|| panic!("no Form 8606 for {owner:?}: {:?}", e.ira_8606))
}

fn warning<'a>(e: &'a Estimate, code: &str) -> Option<&'a str> {
    e.warnings
        .iter()
        .find(|w| w.code == code)
        .map(|w| w.message.as_str())
}

fn part_i(f: &Form8606) -> &PartI {
    f.part_i.as_ref().expect("Part I")
}

fn distributed(f: &Form8606) -> &Distributed {
    part_i(f).distributed.as_ref().expect("lines 4–13")
}

fn pro_rata(f: &Form8606) -> &ProRata {
    distributed(f).pro_rata.as_ref().expect("lines 6–12")
}

fn part_ii(f: &Form8606) -> &PartII {
    f.part_ii.as_ref().expect("Part II")
}

/// A single filer covered at work, well past the § 219(g) and Roth bands,
/// with the given `ira.taxpayer` block.
fn backdoor(taxpayer: Value) -> Estimate {
    estimate(json!({ "filing_status": "single", "wages": "200000",
        "ira": { "taxpayer": taxpayer } }))
}

// ---------------------------------------------------------------- backdoor ----

#[test]
fn a_clean_backdoor_is_taxed_on_its_earnings_only() {
    // 7,500 nondeductible, converted with 10 of earnings, nothing left on
    // December 31.
    let e = backdoor(json!({ "contributed": "7500", "active_participant": true,
        "conversions": [{ "date": "2026-03-02", "amount": "7510" }],
        "year_end_value": "0" }));
    let f = form(&e, IraOwner::Taxpayer);
    // The deduction is settled past the band without the IRA income, so no
    // Worksheet 1-1 and lines 6–12 are filled.
    assert!(f.worksheet.is_none());
    let p = part_i(f);
    assert_eq!((p.line1, p.line2, p.line3), (d(7_500), d(0), d(7_500)));
    let dd = distributed(f);
    assert_eq!((dd.line4, dd.line5), (d(0), d(7_500)));
    let r = pro_rata(f);
    assert_eq!(
        (r.line6, r.line7, r.line8, r.line9),
        (d(0), d(0), d(7_510), d(7_510))
    );
    // 7,500 ÷ 7,510 = 0.99866844… → 0.998668; × 7,510 = 7,499.99668 → 7,500.00.
    assert_eq!(r.line10, Rate::from_millionths(998_668));
    assert_eq!((r.line11, r.line12), (d(7_500), d(0)));
    assert_eq!(dd.line13, d(7_500));
    assert_eq!(p.line14, d(0));
    let c = part_ii(f);
    assert_eq!((c.line16, c.line17, c.line18), (d(7_510), d(7_500), d(10)));
    assert_eq!(f.taxable, d(10));
    assert_eq!(f.pro_rata_taxable, d(0));
    // 1040 lines 4a/4b and AGI.
    assert_eq!(e.ira_distributions(), Some(d(7_510)));
    assert_eq!(e.ira_taxable(), d(10));
    assert_eq!(e.gross_income, d(200_010));
    assert_eq!(e.agi, d(200_010));
    assert!(warning(&e, "ira_pro_rata").is_none());
    assert!(warning(&e, "ira_year_end_value_assumed").is_none());
}

#[test]
fn a_broker_match_converted_with_the_contribution_is_the_taxable_part() {
    // A 3% match (225) credited inside the traditional IRA and converted
    // with the contribution: the match has no basis.
    let e = backdoor(json!({ "contributed": "7500", "active_participant": true,
        "broker_match": "225",
        "conversions": [{ "date": "2026-03-20", "amount": "7725" }],
        "year_end_value": "0" }));
    let f = form(&e, IraOwner::Taxpayer);
    let r = pro_rata(f);
    // 7,500 ÷ 7,725 = 0.97087378… → 0.970874; × 7,725 = 7,500.00165 → 7,500.00.
    assert_eq!(r.line10, Rate::from_millionths(970_874));
    assert_eq!(r.line11, d(7_500));
    assert_eq!(part_ii(f).line18, d(225));
    assert_eq!(f.taxable, d(225));
    // Not a contribution: the IRA deduction block sees only the 7,500.
    let ira = e.adjustments.ira.as_ref().unwrap();
    assert_eq!(ira.holders[0].contributed, d(7_500));
    assert_eq!(ira.holders[0].excess, d(0));
}

#[test]
fn a_match_left_in_the_ira_on_december_31_is_shared_out_pro_rata() {
    // Converted 7,500 before the 225 match landed; the match is still in
    // the traditional IRA on December 31.
    let e = backdoor(json!({ "contributed": "7500", "active_participant": true,
        "broker_match": "225",
        "conversions": [{ "date": "2026-01-10", "amount": "7500" }],
        "year_end_value": "225" }));
    let f = form(&e, IraOwner::Taxpayer);
    let r = pro_rata(f);
    assert_eq!(r.line9, d(7_725));
    assert_eq!(r.line10, Rate::from_millionths(970_874));
    // 7,500 × 0.970874 = 7,281.555 → 7,281.56.
    assert_eq!(r.line11, cents(728_156));
    assert_eq!(part_ii(f).line18, cents(21_844));
    assert_eq!(part_i(f).line14, cents(21_844));
    // With nothing left on December 31 the conversion would be untaxed.
    assert_eq!(f.pro_rata_taxable, cents(21_844));
    let w = warning(&e, "ira_pro_rata").expect("pro-rata note");
    assert!(w.contains("$218.44"), "{w}");
    assert!(w.contains("broker match"), "{w}");
}

#[test]
fn a_leftover_pre_tax_balance_matches_the_hand_filled_form() {
    // A 50,000 pre-tax rollover IRA still open on December 31.
    let e = backdoor(json!({ "contributed": "7500", "active_participant": true,
        "conversions": [{ "date": "2026-02-02", "amount": "7500" }],
        "year_end_value": "50000" }));
    let f = form(&e, IraOwner::Taxpayer);
    // Line 1 7,500; 2 0; 3 7,500; 4 0; 5 7,500; 6 50,000; 7 0; 8 7,500;
    // 9 57,500; 10 7,500 ÷ 57,500 = 0.13043478 → 0.130435;
    // 11 7,500 × 0.130435 = 978.2625 → 978.26; 12 0; 13 978.26;
    // 14 7,500 − 978.26 = 6,521.74; 16 7,500; 17 978.26; 18 6,521.74.
    let r = pro_rata(f);
    assert_eq!((r.line6, r.line9), (d(50_000), d(57_500)));
    assert_eq!(r.line10, Rate::from_millionths(130_435));
    assert_eq!(r.line11, cents(97_826));
    assert_eq!(distributed(f).line13, cents(97_826));
    assert_eq!(part_i(f).line14, cents(652_174));
    let c = part_ii(f);
    assert_eq!(
        (c.line16, c.line17, c.line18),
        (d(7_500), cents(97_826), cents(652_174))
    );
    assert_eq!(f.pro_rata_taxable, cents(652_174));
    assert_eq!(e.agi, cents(20_652_174));
    // Line 14 is what the next year opens with.
    let closing = ClosingBalances::of(&e);
    assert_eq!(
        closing.ira_basis,
        vec![(IraOwner::Taxpayer, cents(652_174))]
    );
}

#[test]
fn basis_carried_in_from_the_prior_year_comes_out_untaxed() {
    // Last year's stranded 6,521.74 (line 14) plus this year's 7,500, all
    // converted with nothing left on December 31.
    let e = backdoor(json!({ "contributed": "7500", "active_participant": true,
        "basis_carryforward": "6521.74",
        "conversions": [{ "date": "2026-04-01", "amount": "14021.74" }],
        "year_end_value": "0" }));
    let f = form(&e, IraOwner::Taxpayer);
    let p = part_i(f);
    assert_eq!(
        (p.line1, p.line2, p.line3),
        (d(7_500), cents(652_174), cents(1_402_174))
    );
    let r = pro_rata(f);
    assert_eq!(r.line10, Rate::from_millionths(1_000_000));
    assert_eq!(r.line11, cents(1_402_174));
    assert_eq!(part_ii(f).line18, d(0));
    assert_eq!(p.line14, d(0));
    assert_eq!(e.ira_taxable(), d(0));
}

#[test]
fn a_missing_december_31_value_is_assumed_and_said() {
    // No `year_end_value`: the IRA is taken to hold the money known to have
    // gone in, at cost, less what came out — here 7,500 + 225 − 7,500.
    let e = backdoor(json!({ "contributed": "7500", "active_participant": true,
        "broker_match": "225",
        "conversions": [{ "date": "2026-01-10", "amount": "7500" }] }));
    let f = form(&e, IraOwner::Taxpayer);
    assert!(f.year_end_assumed);
    // A conversion against basis: line 6 decides its taxable share.
    assert!(f.shares_basis);
    assert_eq!(f.year_end_value, d(225));
    assert_eq!(part_ii(f).line18, cents(21_844));
    let w = warning(&e, "ira_year_end_value_assumed").expect("assumption named");
    assert!(w.contains("`ira.taxpayer.year_end_value`"), "{w}");
    assert!(w.contains("assumed $225.00"), "{w}");
    assert!(w.contains("no pre-tax balance from earlier years"), "{w}");
    assert!(w.contains("Form 5498 box 5"), "{w}");

    // Everything converted: the assumption is a zero balance, still named.
    let clean = backdoor(json!({ "contributed": "7500", "active_participant": true,
        "conversions": [{ "date": "2026-01-10", "amount": "7500" }] }));
    let f = form(&clean, IraOwner::Taxpayer);
    assert_eq!((f.year_end_value, f.taxable), (d(0), d(0)));
    assert!(warning(&clean, "ira_year_end_value_assumed")
        .unwrap()
        .contains("assumed $0.00"));
}

#[test]
fn no_basis_means_no_assumption_and_a_fully_taxable_conversion() {
    // A conversion of pre-tax money with no basis anywhere: Part II alone,
    // line 17 zero, and the December 31 value never matters.
    let e = estimate(json!({ "filing_status": "single", "wages": "150000",
        "ira": { "taxpayer": {
            "conversions": [{ "date": "2026-06-01", "amount": "20000" }] } } }));
    let f = form(&e, IraOwner::Taxpayer);
    assert!(f.part_i.is_none());
    assert_eq!(part_ii(f).line17, d(0));
    assert_eq!(f.taxable, d(20_000));
    assert!(!f.year_end_assumed);
    // Line 6 decides nothing here, so no IRA missing from it could matter.
    assert!(!f.shares_basis);
    assert!(warning(&e, "ira_year_end_value_assumed").is_none());
    // A conversion puts the total on line 4a (1040 Exception 2).
    assert_eq!(e.ira_distributions(), Some(d(20_000)));
    assert_eq!(e.ira_taxable(), d(20_000));
}

#[test]
fn a_fully_taxable_distribution_goes_on_line_4b_alone() {
    let e = estimate(json!({ "filing_status": "single", "wages": "90000",
        "ira": { "taxpayer": {
            "distributions": [{ "date": "2026-05-01", "amount": "10000" }] } } }));
    let f = form(&e, IraOwner::Taxpayer);
    assert!(!f.files());
    assert_eq!(f.taxable, d(10_000));
    assert_eq!(e.ira_distributions(), None);
    assert_eq!(e.ira_taxable(), d(10_000));
    assert_eq!(e.agi, d(100_000));
    let w = warning(&e, "ira_early_distribution").expect("§ 72(t) named");
    assert!(w.contains("§ 72(t)"), "{w}");
}

// ------------------------------------------------------------- line 4 ----

#[test]
fn a_contribution_made_after_december_31_stays_out_of_the_ratio() {
    // Last year's 7,000 converted in February; this year's 7,500 goes in
    // next March (line 4), so it is basis but not in the December 31 value.
    let e = backdoor(json!({ "contributed": "7500", "active_participant": true,
        "contributed_after_year_end": "7500", "basis_carryforward": "7000",
        "conversions": [{ "date": "2026-02-10", "amount": "7000" }],
        "year_end_value": "0" }));
    let f = form(&e, IraOwner::Taxpayer);
    let p = part_i(f);
    assert_eq!(p.line3, d(14_500));
    let dd = distributed(f);
    assert_eq!((dd.line4, dd.line5), (d(7_500), d(7_000)));
    assert_eq!(pro_rata(f).line10, Rate::from_millionths(1_000_000));
    assert_eq!(part_ii(f).line18, d(0));
    assert_eq!(p.line14, d(7_500));
    // The assumed value counts only in-year money: 7,000 + 0 − 7,000.
    let no_value = backdoor(json!({ "contributed": "7500", "active_participant": true,
        "contributed_after_year_end": "7500", "basis_carryforward": "7000",
        "conversions": [{ "date": "2026-02-10", "amount": "7000" }] }));
    assert_eq!(form(&no_value, IraOwner::Taxpayer).year_end_value, d(0));
}

// ------------------------------------------------- Worksheet 1-1 paths ----

#[test]
fn inside_the_band_worksheet_1_1_sets_the_magi_and_line_13() {
    // Covered, single, 85,000 of wages — inside the 81,000–91,000 band — with
    // 1,000 of basis, a 7,000 contribution and a 5,000 conversion against a
    // 20,000 December 31 value.
    let e = estimate(json!({ "filing_status": "single", "wages": "85000",
        "ira": { "taxpayer": { "contributed": "7000", "active_participant": true,
            "basis_carryforward": "1000",
            "conversions": [{ "date": "2026-05-01", "amount": "5000" }],
            "year_end_value": "20000" } } }));
    let f = form(&e, IraOwner::Taxpayer);
    // Worksheet: 1 1,000; 2 7,000; 3 8,000; 4 20,000; 5 5,000; 6 25,000;
    // 7 0.32; 8 1,600; 9 3,400; 10 3,400; 11 0.
    let w = f.worksheet.as_ref().expect("Worksheet 1-1");
    assert_eq!((w.line3, w.line6), (d(8_000), d(25_000)));
    assert_eq!(w.line7, Rate::from_millionths(320_000));
    assert_eq!(
        (w.line8, w.line9, w.line10, w.line11),
        (d(1_600), d(3_400), d(3_400), d(0))
    );
    // MAGI 85,000 + 3,400 = 88,400: the 7,500 limit less 7,500 × 7,400 ÷
    // 10,000 = 5,550 leaves 1,950 deductible, 5,050 nondeductible.
    let ira = e.adjustments.ira.as_ref().unwrap();
    assert_eq!(ira.magi, d(88_400));
    assert_eq!(ira.holders[0].deductible, d(1_950));
    // Form 8606: 1 5,050; 2 1,000; 3 6,050; 4 0; 5 6,050 ≥ worksheet line 8,
    // so lines 6–12 are blank, 13 1,600; 14 4,450; 16 5,000; 17 1,600; 18 3,400.
    let p = part_i(f);
    assert_eq!((p.line1, p.line3), (d(5_050), d(6_050)));
    let dd = distributed(f);
    assert!(dd.pro_rata.is_none());
    assert_eq!((dd.line5, dd.line13), (d(6_050), d(1_600)));
    assert_eq!(p.line14, d(4_450));
    let c = part_ii(f);
    assert_eq!(
        (c.line16, c.line17, c.line18),
        (d(5_000), d(1_600), d(3_400))
    );
    assert_eq!(e.agi, d(85_000 + 3_400 - 1_950));
    let note = warning(&e, "ira_worksheet_1_1").expect("worksheet named");
    assert!(note.contains("leaves lines 6–12 blank"), "{note}");
}

#[test]
fn below_line_8_form_8606_runs_in_full_and_its_taxable_amount_is_the_returns() {
    // The same IRA at 60,000 of wages: fully deductible, so line 5 is only
    // the 1,000 of carried basis — below worksheet line 8 (1,600).
    let e = estimate(json!({ "filing_status": "single", "wages": "60000",
        "ira": { "taxpayer": { "contributed": "7000", "active_participant": true,
            "basis_carryforward": "1000",
            "conversions": [{ "date": "2026-05-01", "amount": "5000" }],
            "year_end_value": "20000" } } }));
    let f = form(&e, IraOwner::Taxpayer);
    assert_eq!(f.worksheet.as_ref().unwrap().line9, d(3_400));
    let ira = e.adjustments.ira.as_ref().unwrap();
    assert_eq!(
        ira.magi,
        d(63_400),
        "the deduction keys on the worksheet's MAGI"
    );
    assert_eq!(ira.holders[0].deductible, d(7_000));
    // 5 1,000; 6 20,000; 8 5,000; 9 25,000; 10 0.04; 11 200; 18 4,800; 14 800.
    let r = pro_rata(f);
    assert_eq!(r.line10, Rate::from_millionths(40_000));
    assert_eq!(r.line11, d(200));
    assert_eq!(part_ii(f).line18, d(4_800));
    assert_eq!(part_i(f).line14, d(800));
    assert_eq!(e.agi, d(60_000 + 4_800 - 7_000));
    let note = warning(&e, "ira_worksheet_1_1").expect("worksheet named");
    assert!(note.contains("runs in full"), "{note}");
}

#[test]
fn the_rental_allowance_counts_the_returns_taxable_ira_income_not_the_worksheets() {
    // MFJ, 120,000 of wages, a 20,000 rental loss inside the § 469(i)
    // phaseout, and the IRA of the test above: Worksheet 1-1 counts 3,400,
    // but the contribution is fully deductible, so Form 8606 runs in full and
    // 4,800 is taxable. The allowance MAGI takes the 4,800.
    let e = estimate(json!({ "filing_status": "mfj", "wages": "120000",
        "schedule_e_net": "-20000",
        "ira": { "taxpayer": { "contributed": "7000", "active_participant": true,
            "basis_carryforward": "1000",
            "conversions": [{ "date": "2026-05-01", "amount": "5000" }],
            "year_end_value": "20000" } } }));
    let f = form(&e, IraOwner::Taxpayer);
    assert_eq!(f.worksheet.as_ref().unwrap().line9, d(3_400));
    assert_eq!(f.taxable, d(4_800));
    // The worksheet's MAGI sets the deduction: 120,000 + 3,400 − the
    // 13,300 the allowance allowed at that MAGI = 110,100, under the joint
    // band, so all 7,000 deduct.
    let ira = e.adjustments.ira.as_ref().unwrap();
    assert_eq!(ira.magi, d(110_100));
    assert_eq!(ira.holders[0].deductible, d(7_000));
    // The allowance: MAGI 120,000 + 4,800 = 124,800, 24,800 over 100,000,
    // so 25,000 − 12,400 = 12,600 allowed and 7,400 suspended.
    assert_eq!(e.passive.allowance_magi, d(124_800));
    assert_eq!(e.passive.special_allowance, d(12_600));
    assert_eq!(e.passive.allowed, d(-12_600));
    assert_eq!(e.passive.suspended_carryforward, d(7_400));
    assert_eq!(e.gross_income, d(120_000 + 4_800 - 12_600));
    assert_eq!(e.agi, d(120_000 + 4_800 - 12_600 - 7_000));
}

// ---------------------------------------------------- MAGIs and surtaxes ----

#[test]
fn the_roth_limit_leaves_the_conversion_out_of_its_magi() {
    // 150,000 of wages and a 20,000 conversion: the IRA MAGI is 170,000,
    // past the 153,000–168,000 Roth band, but § 408A(c)(3)(B)(i) leaves
    // the conversion out, so the direct Roth limit is whole.
    let e = estimate(json!({ "filing_status": "single", "wages": "150000",
        "ira": { "taxpayer": {
            "conversions": [{ "date": "2026-06-01", "amount": "20000" }] } } }));
    let ira = e.adjustments.ira.as_ref().unwrap();
    assert_eq!(ira.magi, d(170_000));
    assert_eq!(ira.roth_magi, d(150_000));
    assert_eq!(ira.holders[0].roth_limit, d(7_500));
}

#[test]
fn a_conversion_is_not_net_investment_income_but_raises_the_niit_magi() {
    let with = estimate(json!({ "filing_status": "single", "wages": "180000",
        "interest": "50000",
        "ira": { "taxpayer": {
            "conversions": [{ "date": "2026-06-01", "amount": "30000" }] } } }));
    let without = estimate(json!({ "filing_status": "single", "wages": "180000",
        "interest": "50000" }));
    // § 1411(c)(5): the conversion is not net investment income …
    assert_eq!(with.niit.net_investment_income, d(50_000));
    assert_eq!(without.niit.net_investment_income, d(50_000));
    // … but AGI (the NIIT MAGI) rises by it: 230,000 → 260,000 over the
    // 200,000 threshold, so the base is the whole 50,000, not 30,000.
    assert_eq!(without.niit.base, d(30_000));
    assert_eq!(with.niit.base, d(50_000));
}

// ------------------------------------------------------------- spouses ----

#[test]
fn each_spouse_on_a_joint_return_files_their_own_form() {
    let e = estimate(json!({ "filing_status": "mfj", "wages": "400000",
        "ira": {
            "taxpayer": { "contributed": "7500", "active_participant": true,
                "conversions": [{ "date": "2026-02-01", "amount": "7500" }],
                "year_end_value": "0" },
            "spouse": { "contributed": "7500", "active_participant": true,
                "conversions": [{ "date": "2026-02-01", "amount": "7500" }],
                "year_end_value": "7500" } } }));
    assert_eq!(e.ira_8606.len(), 2);
    assert_eq!(form(&e, IraOwner::Taxpayer).taxable, d(0));
    // The spouse's 7,500 still on December 31 shares the basis: 0.5.
    let s = form(&e, IraOwner::Spouse);
    assert_eq!(pro_rata(s).line10, Rate::from_millionths(500_000));
    assert_eq!(s.taxable, d(3_750));
    assert_eq!(e.ira_taxable(), d(3_750));
    let w = warning(&e, "ira_pro_rata").unwrap();
    assert!(w.starts_with("the spouse's"), "{w}");
}

#[test]
fn the_spouses_figures_on_a_separate_return_are_named_not_counted() {
    let e = estimate(json!({ "filing_status": "mfs", "wages": "120000",
        "ira": { "taxpayer": {},
            "spouse": { "conversions": [{ "date": "2026-02-01", "amount": "7500" }] } } }));
    assert!(e.ira_8606.is_empty());
    assert_eq!(e.ira_taxable(), d(0));
    let w = warning(&e, "ira_spouse_not_on_this_return").expect("named");
    assert!(w.contains("conversions"), "{w}");
}

#[test]
fn a_split_combines_each_blocks_own_ira_on_the_joint_return() {
    let s = scenario(json!({ "filing_status": "mfj", "filing_split": {
        "spouse_a": { "wages": "200000", "ira": { "taxpayer": {
            "contributed": "7500", "active_participant": true,
            "conversions": [{ "date": "2026-02-01", "amount": "7500" }],
            "year_end_value": "0" } } },
        "spouse_b": { "wages": "150000", "ira": { "taxpayer": {
            "conversions": [{ "date": "2026-03-01", "amount": "1000" }] } } } } }));
    let e = compute(&Params::load(2026).unwrap(), &s, AS_OF);
    assert_eq!(form(&e, IraOwner::Taxpayer).taxable, d(0));
    assert_eq!(form(&e, IraOwner::Spouse).taxable, d(1_000));
}

#[test]
fn a_split_blocks_spouse_carries_no_form_8606_figures() {
    let mut v = json!({ "filing_status": "mfj", "filing_split": {
        "spouse_a": { "wages": "1", "ira": { "taxpayer": {},
            "spouse": { "year_end_value": "100" } } },
        "spouse_b": { "wages": "1" } } });
    v["schema"] = json!("estimate-scenario/v1");
    let err = Scenario::from_value(&v, 2026, "test").unwrap_err();
    assert!(err.to_string().contains("year_end_value"), "{err}");
}

#[test]
fn account_designations_belong_to_the_top_level_and_name_each_ira_once() {
    let load = |ira: Value| {
        let mut v = json!({ "filing_status": "mfj", "ira": ira });
        v["schema"] = json!("estimate-scenario/v1");
        Scenario::from_value(&v, 2026, "test")
    };
    let ok = load(json!({ "accounts": [
        { "provider": "rhd", "account": "22222222", "owner": "taxpayer", "label": "dummy" },
        { "provider": "m1f", "account": "acct-1111", "owner": "spouse" } ] }))
    .unwrap();
    let accounts = ok.figures.ira.unwrap().accounts;
    assert_eq!(accounts[1].owner, IraOwner::Spouse);
    for (ira, needle) in [
        (
            json!({ "accounts": [{ "provider": "rhd", "account": " ", "owner": "taxpayer" }] }),
            "ira.accounts[0] needs both",
        ),
        (
            json!({ "accounts": [
                { "provider": "rhd", "account": "22222222", "owner": "taxpayer" },
                { "provider": "rhd", "account": "22222222", "owner": "spouse" } ] }),
            "an IRA belongs to one person",
        ),
        (
            json!({ "accounts": [{ "provider": "rhd", "account": "X", "owner": "joint" }] }),
            "unknown variant",
        ),
    ] {
        let err = load(ira).unwrap_err();
        assert!(err.to_string().contains(needle), "{needle}: {err}");
    }
    // A spouse block's designations would feed nothing: refused.
    let mut v = json!({ "filing_status": "mfj", "filing_split": {
        "spouse_a": { "wages": "1", "ira": { "accounts": [
            { "provider": "rhd", "account": "X", "owner": "taxpayer" } ] } },
        "spouse_b": { "wages": "1" } } });
    v["schema"] = json!("estimate-scenario/v1");
    let err = Scenario::from_value(&v, 2026, "test").unwrap_err();
    assert!(
        err.to_string().contains("top-level `ira.accounts`"),
        "{err}"
    );
}

// ----------------------------------------------------------- validation ----

#[test]
fn bad_ira_figures_are_usage_errors_naming_the_field() {
    for (holder, needle) in [
        (
            json!({ "basis_carryforward": "-1" }),
            "ira.taxpayer.basis_carryforward",
        ),
        (
            json!({ "year_end_value": "-5" }),
            "ira.taxpayer.year_end_value",
        ),
        (
            json!({ "contributed": "100", "contributed_after_year_end": "200" }),
            "contributed_after_year_end",
        ),
        (
            json!({ "conversions": [{ "date": "03/02/2026", "amount": "1" }] }),
            "ira.taxpayer.conversions[0].date",
        ),
        (
            json!({ "distributions": [{ "date": "2026-03-02", "amount": "0" }] }),
            "ira.taxpayer.distributions[0].amount",
        ),
    ] {
        let mut v = json!({ "filing_status": "single", "ira": { "taxpayer": holder } });
        v["schema"] = json!("estimate-scenario/v1");
        let err = Scenario::from_value(&v, 2026, "test").unwrap_err();
        assert!(err.to_string().contains(needle), "{needle}: {err}");
    }
}

#[test]
fn a_conversion_dated_outside_the_year_is_named() {
    let e = backdoor(json!({ "contributed": "7500", "active_participant": true,
        "conversions": [{ "date": "2025-12-30", "amount": "7500" }],
        "year_end_value": "0" }));
    let w = warning(&e, "ira_distribution_outside_year").expect("named");
    assert!(w.contains("2025-12-30"), "{w}");
}

// ------------------------------------------------------------- rounding ----

#[test]
fn a_rounded_up_ratio_never_takes_lines_11_and_12_past_the_basis() {
    // 200,000 ÷ 300,000 = 0.6666… → 0.666667, which on 150,000 each gives
    // 100,000.05 twice — 0.10 past line 5. Line 12 gives the dime back.
    let i = Inputs {
        owner: IraOwner::Taxpayer,
        basis: d(200_000),
        contributions: d(0),
        in_year: d(0),
        converted: d(150_000),
        distributed: d(150_000),
        worksheet: false,
    };
    let c = super::compute(&i, d(0), d(0));
    let p = c.part_i.unwrap();
    let dd = p.distributed.unwrap();
    let r = dd.pro_rata.unwrap();
    assert_eq!(r.line10, Rate::from_millionths(666_667));
    assert_eq!(r.line11, cents(10_000_005));
    assert_eq!(r.line12, cents(9_999_995));
    assert_eq!(dd.line13, d(200_000));
    assert_eq!(p.line14, d(0));
}

#[test]
fn when_line_12_cannot_absorb_the_overshoot_line_11_gives_the_rest_back() {
    // 200,000 of basis against a 300,000 conversion and nothing else:
    // 0.666667 × 300,000 = 200,000.10, a dime past line 5 with no line 12
    // to take it from. Then the same with a one-cent distribution beside
    // it: line 12 rounds to 0.01 against an 0.11 overshoot.
    for (distributed, line12) in [(cents(0), cents(0)), (cents(1), cents(0))] {
        let i = Inputs {
            owner: IraOwner::Taxpayer,
            basis: d(200_000),
            contributions: d(0),
            in_year: d(0),
            converted: d(300_000),
            distributed,
            worksheet: false,
        };
        let c = super::compute(&i, d(0), d(0));
        let p = c.part_i.unwrap();
        let dd = p.distributed.unwrap();
        let r = dd.pro_rata.unwrap();
        assert_eq!(r.line10, Rate::from_millionths(666_667), "{distributed}");
        assert_eq!(r.line12, line12, "{distributed}");
        assert_eq!(r.line11, d(200_000), "{distributed}");
        assert!(r.line11 + r.line12 <= dd.line5, "{distributed}");
        assert_eq!(dd.line13, d(200_000));
        assert!(!p.line14.is_negative());
        assert_eq!(p.line14, d(0));
        // The conversion's taxable part is what the basis did not cover.
        assert_eq!(c.part_ii.unwrap().line18, d(100_000));
    }
}

#[test]
fn line_10_prints_as_a_six_place_decimal() {
    assert_eq!(decimal(Rate::from_millionths(130_435)), "0.130435");
    assert_eq!(decimal(Rate::from_millionths(1_000_000)), "1.000000");
}

// ------------------------------------------------------------ the DTO ----

#[test]
fn the_json_blanks_the_lines_the_form_leaves_blank() {
    let e = backdoor(json!({ "contributed": "7500", "active_participant": true,
        "conversions": [{ "date": "2026-02-02", "amount": "7500" }],
        "year_end_value": "50000" }));
    let v = form(&e, IraOwner::Taxpayer).json();
    assert_eq!(v["owner"], "taxpayer");
    assert_eq!(v["part_i"]["line_10"], "0.130435");
    assert_eq!(v["part_i"]["line_14"]["amount"], "6521.74");
    assert_eq!(v["part_ii"]["line_18"]["amount"], "6521.74");
    assert_eq!(v["pro_rata_taxable"]["amount"], "6521.74");
    assert!(v["worksheet_1_1"].is_null());
    assert_eq!(v["conversions"][0]["date"], "2026-02-02");

    // Without a conversion or distribution, lines 4–13 are blank.
    let held = backdoor(json!({ "contributed": "7500", "active_participant": true }));
    let v = form(&held, IraOwner::Taxpayer).json();
    assert!(v["part_i"]["line_4"].is_null());
    assert!(v["part_i"]["line_10"].is_null());
    assert_eq!(v["part_i"]["line_14"]["amount"], "7500.00");
    assert!(v["part_ii"].is_null());
}

// ------------------------------------------- the captured December 31 value ----

/// The 50,000 pre-tax balance of the hand-filled form above, written by
/// `tax pull`'s positions fill from captures dated `captures`.
fn captured(captures: Value) -> Value {
    let as_of = captures
        .as_object()
        .and_then(|c| c.values().filter_map(Value::as_str).min())
        .unwrap()
        .to_string();
    json!({ "filing_status": "single", "wages": "200000",
        "ira": { "taxpayer": { "contributed": "7500", "active_participant": true,
            "conversions": [{ "date": "2026-02-02", "amount": "7500" }],
            "year_end_value": "50000" } },
        "pulled": { "ira.taxpayer.year_end_value": {
            "provider": "positions", "as_of": as_of, "captures": captures } } })
}

#[test]
fn a_value_captured_before_december_31_is_provisional_and_dated() {
    let e = estimate(captured(json!({ "rhd": "2026-10-20" })));
    let f = form(&e, IraOwner::Taxpayer);
    // The same arithmetic as the hand figure: line 6 is the reading.
    assert_eq!(pro_rata(f).line6, d(50_000));
    assert_eq!(f.year_end_source.as_str(), "provisional");
    assert!(!f.year_end_assumed);
    assert!(warning(&e, "ira_year_end_value_assumed").is_none());
    let w = warning(&e, "ira_year_end_value_provisional").expect("named provisional");
    for needle in [
        "$50000.00",
        "as of rhd 2026-10-20",
        "standing in for the 2026-12-31 balance",
        "whose figures are dated December 31 to January 7 reads the year-end balance",
        "first import an export dated in it, then pull",
        "`tax note figure ira.taxpayer.year_end_value`",
    ] {
        assert!(w.contains(needle), "{needle}: {w}");
    }
    let pr = warning(&e, "ira_pro_rata").unwrap();
    assert!(
        pr.contains("$50000.00 (provisional — the captured balance as of rhd 2026-10-20)"),
        "{pr}"
    );
    let v = f.json();
    assert_eq!(v["year_end_value_source"], "provisional");
    assert_eq!(v["year_end_value_as_of"], "2026-10-20");
    assert_eq!(v["year_end_value_captures"], json!({ "rhd": "2026-10-20" }));
}

#[test]
fn a_value_captured_after_december_31_is_the_year_end_reading() {
    // Two providers read; the stamp is dated by the older.
    let e = estimate(captured(
        json!({ "rhd": "2026-12-31", "m1f": "2027-01-04" }),
    ));
    let f = form(&e, IraOwner::Taxpayer);
    assert_eq!(f.year_end_source.as_str(), "captured");
    assert!(warning(&e, "ira_year_end_value_provisional").is_none());
    let w = warning(&e, "ira_year_end_value_captured").expect("the days after named");
    assert!(w.contains("up to 4 day(s) after December 31"), "{w}");
    assert!(w.contains("as of m1f 2027-01-04, rhd 2026-12-31"), "{w}");
    assert_eq!(f.json()["year_end_value_as_of"], "2026-12-31");

    // A reading taken on December 31 itself says nothing more.
    let e = estimate(captured(json!({ "rhd": "2026-12-31" })));
    assert_eq!(
        form(&e, IraOwner::Taxpayer).year_end_source.as_str(),
        "captured"
    );
    assert!(warning(&e, "ira_year_end_value_captured").is_none());
}

#[test]
fn a_hand_figure_over_the_stamp_is_stated() {
    // Recorded by hand since the pull wrote it: the ledger describes the
    // live value, so the stamp no longer speaks for it.
    let mut v = captured(json!({ "rhd": "2026-10-20" }));
    v["sources"] = json!({ "ira.taxpayer.year_end_value": {
        "value": "50000", "source": { "kind": "document", "ref": "dummy 5498" },
        "rationale": "dummy", "recorded_on": "2027-02-01" } });
    let e = estimate(v);
    let f = form(&e, IraOwner::Taxpayer);
    assert_eq!(f.year_end_source, YearEndSource::Stated);
    assert!(warning(&e, "ira_year_end_value_provisional").is_none());
    assert!(f.json()["year_end_value_as_of"].is_null());
    // Another fill's stamp is not the positions fill's reading either.
    let mut other = captured(json!({ "rhd": "2026-10-20" }));
    other["pulled"]["ira.taxpayer.year_end_value"]["provider"] = json!("income");
    let e = estimate(other);
    assert_eq!(
        form(&e, IraOwner::Taxpayer).year_end_source,
        YearEndSource::Stated
    );
}

/// Tax withheld from a distribution (Form 1099-R box 4) is a payment on 1040
/// line 25b, credited like the W-2's (§ 3405(f)(1), § 31(a)) and treated as
/// paid evenly (§ 6654(g)(1)). Without the distribution on the return the
/// payment is counted without its income, and that is named.
///
/// ```text
/// single, wages 90,000, distribution 10,000, retirement_withholding 1,000
///   withholding credit 1,000 higher, balance 1,000 lower, liability unchanged
///   the trail's `retirement` part 1,000
/// the same withholding with no distribution: retirement_withholding_without_distribution
/// ```
#[test]
fn tax_withheld_from_a_distribution_is_a_payment() {
    let distribution =
        json!({ "taxpayer": { "distributions": [{ "date": "2026-05-01", "amount": "10000" }] } });
    let without = estimate(json!({ "filing_status": "single", "wages": "90000",
        "ira": distribution }));
    let with = estimate(json!({ "filing_status": "single", "wages": "90000",
        "ira": distribution, "retirement_withholding": "1000" }));
    assert_eq!(with.payments.retirement_withholding, d(1_000));
    assert_eq!(
        with.payments.withholding_credit,
        without.payments.withholding_credit + d(1_000)
    );
    assert_eq!(with.balance, without.balance - d(1_000));
    assert_eq!(with.total_liability, without.total_liability);
    assert_eq!(
        with.safe_harbor.explain.projected_withholding.retirement,
        d(1_000)
    );
    assert!(warning(&with, "retirement_withholding_without_distribution").is_none());
    let w = warning(&with, "ira_early_distribution").expect("named");
    assert!(w.contains("`retirement_withholding`"), "{w}");

    let alone = estimate(json!({ "filing_status": "single", "wages": "90000",
        "retirement_withholding": "1000" }));
    assert_eq!(alone.payments.retirement_withholding, d(1_000));
    let w = warning(&alone, "retirement_withholding_without_distribution").expect("named");
    assert!(w.contains("$1000.00") && w.contains("1099-R box 2a"), "{w}");
}

#[test]
fn a_value_captured_after_the_year_end_window_is_provisional() {
    // m1f's capture is six weeks after December 31: not a year-end reading.
    let e = estimate(captured(
        json!({ "rhd": "2026-12-31", "m1f": "2027-02-11" }),
    ));
    let f = form(&e, IraOwner::Taxpayer);
    assert_eq!(f.year_end_source.as_str(), "provisional");
    assert!(warning(&e, "ira_year_end_value_provisional").is_some());
    // The last day of the window still reads as the year end.
    let e = estimate(captured(json!({ "rhd": "2027-01-07" })));
    assert_eq!(
        form(&e, IraOwner::Taxpayer).year_end_source.as_str(),
        "captured"
    );
}
