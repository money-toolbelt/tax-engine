//! Golden tests for the estimate engine.
//!
//! Every expected value below is **hand-computed** and the arithmetic is
//! written out in the comments, so a reviewer can check the engine against
//! the IRS tables without running anything. Bracket amounts come from
//! Rev. Proc. 2025-32 § 4.01 Tables 1-4; the published cumulative tax at each
//! bracket floor is verified separately in `params.rs`.
//!
//! **All figures here are synthetic.** Nothing in this file comes from a real
//! return (AGENTS.md invariant #1).

use super::*;
use crate::estimate::form_4797::LookbackYear;
use crate::estimate::params::Params;
use crate::estimate::scenario::{FilingSplit, Scenario};

fn params() -> Params {
    Params::load(2026).expect("committed TY2026 params parse")
}

fn scenario(json: &str) -> Scenario {
    serde_json::from_str(json).expect("test scenario parses")
}

/// The three returns of a `filing_split`, computed the way the command does:
/// each validated figure set under its own status. `(MFJ, MFS-A, MFS-B)`.
fn split_estimates(p: &Params, split: &FilingSplit, date: &str) -> (Estimate, Estimate, Estimate) {
    let [(mfj_f, mfj_st), (a_f, a_st), (b_f, b_st)] = split.returns().unwrap();
    (
        compute_as(p, &mfj_f, mfj_st, date),
        compute_as(p, &a_f, a_st, date),
        compute_as(p, &b_f, b_st, date),
    )
}

fn dollars(d: i64) -> Amount {
    Amount::from_dollars(d)
}

fn money(s: &str) -> Amount {
    Amount::parse(s).unwrap()
}

fn codes(estimate: &Estimate) -> Vec<&str> {
    estimate.warnings.iter().map(|w| w.code.as_str()).collect()
}

/// (a) MFS wage-only baseline — the simplest complete path: standard
/// deduction, ordinary rates only, no credits, no surtaxes, and a
/// safe-harbor shortfall with no prior year on file.
///
/// ```text
/// AGI              = 90,000                      (wages only)
/// deduction        = 16,100 standard (MFS)       itemized = 0, so standard wins
/// taxable income   = 90,000 - 16,100  = 73,900
/// ordinary tax (MFS table)
///   10% x 12,400                      =  1,240
///   12% x (50,400 - 12,400) = 38,000  =  4,560
///   22% x (73,900 - 50,400) = 23,500  =  5,170
///                                       -------
///                                        10,970
/// CTC / Additional Medicare / NIIT    =      0   (no children; wages < 125,000 MFS)
/// total liability                     = 10,970
/// payments (withholding)              =  9,000
/// balance due                         =  1,970
///
/// safe harbor: no prior year, so only 90% of current-year tax is available
///   required   = 0.90 x 10,970 = 9,873.00
///   shortfall  = 9,873.00 - 9,000 = 873.00
///   de minimis: 10,970 - 9,000 = 1,970 >= 1,000, so no exception
///
/// quarterly schedule (as of 2026-01-01, all four due dates upcoming)
///   withholding is deemed paid evenly: 9,000 / 4 = 2,250 per period
///   each installment must reach 25% of 9,873.00 = 2,468.25 cumulative
///   Q1: need 2,468.25, credited 2,250.00               -> pay 219 (218.25 rounded up)
///   Q2: need 4,936.50, credited 4,500 + 219   = 4,719  -> pay 218 (217.50)
///   Q3: need 7,404.75, credited 6,750 + 437   = 7,187  -> pay 218 (217.75)
///   Q4: need 9,873.00, credited 9,000 + 655   = 9,655  -> pay 218 (218.00)
///                                                         total 873 = shortfall
/// ```
#[test]
fn golden_a_mfs_wage_only_baseline() {
    let p = params();
    let s = scenario(
        r#"{
          "schema": "estimate-scenario/v1",
          "filing_status": "mfs",
          "wages": "90000",
          "federal_withholding_ytd": "9000"
        }"#,
    );
    let e = compute(&p, &s, "2026-01-01");

    assert_eq!(e.agi, dollars(90_000));
    assert_eq!(e.deduction.chosen, DeductionKind::Standard);
    assert_eq!(e.deduction.amount, dollars(16_100));
    assert_eq!(e.tax.taxable_income, dollars(73_900));
    assert_eq!(e.tax.ordinary_income, dollars(73_900));
    assert_eq!(e.tax.preferential_income, Amount::ZERO);
    assert_eq!(e.tax.ordinary_tax, dollars(10_970));
    assert_eq!(e.tax.before_credits, dollars(10_970));
    assert_eq!(e.ctc.allowed, Amount::ZERO);
    assert_eq!(e.additional_medicare.liability, Amount::ZERO);
    assert_eq!(e.niit.liability, Amount::ZERO);
    assert_eq!(e.total_liability, dollars(10_970));
    assert_eq!(e.payments.total, dollars(9_000));
    assert_eq!(e.balance, dollars(1_970));
    assert_eq!(e.balance_kind(), "due");

    let sh = &e.safe_harbor;
    assert_eq!(sh.binding_id, "current_year");
    assert_eq!(sh.required, money("9873.00"));
    assert_eq!(sh.shortfall, money("873.00"));
    assert!(!sh.de_minimis_applies);
    assert_eq!(sh.status, "short");
    assert_eq!(sh.prior_year_multiplier, None);
    // The prior-year target is reported as unavailable rather than omitted.
    assert!(
        !sh.targets
            .iter()
            .find(|t| t.id == "prior_year")
            .unwrap()
            .available
    );

    let pays: Vec<Amount> = sh.schedule.iter().map(|i| i.pay).collect();
    assert_eq!(
        pays,
        vec![dollars(219), dollars(218), dollars(218), dollars(218)]
    );

    // The bracket ladder decomposes the ordinary tax it sits beside — the
    // three MFS slices from the arithmetic above, summing to it exactly.
    //   10% × 12,400                      = 1,240
    //   12% × (50,400 − 12,400) = 38,000  = 4,560
    //   22% × (73,900 − 50,400) = 23,500  = 5,170
    let bands = &e.tax.ordinary_bands;
    assert_eq!(bands.len(), 3);
    assert_eq!(
        bands.iter().map(|b| (b.income, b.tax)).collect::<Vec<_>>(),
        vec![
            (dollars(12_400), dollars(1_240)),
            (dollars(38_000), dollars(4_560)),
            (dollars(23_500), dollars(5_170)),
        ]
    );
    let ladder_sum: Amount = bands.iter().map(|b| b.tax).sum();
    assert_eq!(ladder_sum, e.tax.ordinary_tax);
    // The last ordinary dollar sits in the 22% bracket.
    assert_eq!(
        e.tax.marginal_ordinary_rate,
        Some(Rate::parse("0.22").unwrap())
    );
    // Effective rates measure the liability against its bases:
    //   10,970 / 73,900 = 0.148444 (taxable)   10,970 / 90,000 = 0.121889 (AGI)
    assert_eq!(
        e.effective_rate_taxable,
        Some(Rate::from_millionths(148_444))
    );
    assert_eq!(e.effective_rate_agi, Some(Rate::from_millionths(121_889)));
    assert_eq!(sh.schedule_total, dollars(873));
    assert_eq!(sh.schedule[0].due, "2026-04-15");
    assert_eq!(sh.schedule[3].due, "2027-01-15");
    assert!(sh.schedule.iter().all(|i| i.status == "upcoming"));
    assert_eq!(sh.schedule[0].cumulative_required, money("2468.25"));
    assert_eq!(sh.schedule[0].cumulative_credited, money("2250.00"));

    // A plain wage scenario should not raise AMT or capital-loss noise.
    let codes = codes(&e);
    assert!(codes.contains(&"state"));
    assert!(codes.contains(&"v0_scope"));
    // Schedule AI is not the plain engine's: `estimate::analyses` attaches
    // it (estimate::annualized), so this run carries neither it nor its
    // warning.
    assert!(e.annualized.is_none());
    assert!(!codes.contains(&"annualized_prorated"));
    assert!(codes.contains(&"no_prior_year"));
    assert!(!codes.contains(&"amt"), "{codes:?}");
    assert!(
        !codes.iter().any(|c| c.starts_with("pending_param")),
        "{codes:?}"
    );
}

/// An all-preferential year: every taxable dollar is long-term gain, so there
/// is NO ordinary income — the ladder is empty, the marginal ordinary rate is
/// `None` (no ordinary dollar exists to have a rate), while the effective
/// rates still measure the (preferential) liability against their bases.
///
/// ```text
/// AGI            = 100,000 long-term gains
/// deduction      = 16,100 standard (MFS)
/// taxable        = 83,900 — all preferential, ordinary income = 0
/// ```
#[test]
fn zero_ordinary_income_has_no_marginal_rate_and_an_empty_ladder() {
    let p = params();
    let s = scenario(
        r#"{
          "schema": "estimate-scenario/v1",
          "filing_status": "mfs",
          "long_term_gains": "100000"
        }"#,
    );
    let e = compute(&p, &s, "2026-01-01");

    assert_eq!(e.tax.ordinary_income, Amount::ZERO);
    assert_eq!(e.tax.preferential_income, dollars(83_900));
    assert!(e.tax.ordinary_bands.is_empty());
    assert_eq!(e.tax.ordinary_tax, Amount::ZERO);
    assert_eq!(e.tax.marginal_ordinary_rate, None);
    // The effective rates still exist — their bases are positive.
    assert!(e.effective_rate_agi.is_some());
    assert!(e.effective_rate_taxable.is_some());
}

/// Next-dollar rates by character, hand-computed against golden (a)'s MFS
/// wage-only base (AGI 90,000; taxable 73,900, mid-22% bracket; MAGI far
/// under the 125,000 MFS NIIT threshold, so no surtax joins any probe).
///
/// ```text
/// taxable interest / short-term gain: 22% ordinary        → $220 on $1,000
/// long-term / qualified: stacks at [73,900, 74,900] — above the MFS 0%-band
///   top (49,450), inside the 15% band (top 306,850)       → $150 on $1,000
/// tax-exempt: zero by construction (§ 103)
/// ```
#[test]
fn next_dollar_rates_without_niit_are_the_bare_bracket_rates() {
    let p = params();
    let s = scenario(
        r#"{
          "schema": "estimate-scenario/v1",
          "filing_status": "mfs",
          "wages": "90000",
          "federal_withholding_ytd": "9000"
        }"#,
    );
    let nd = crate::estimate::next_dollar::analyze(
        &p,
        &s.effective_figures(),
        FilingStatus::Mfs,
        "2026-01-01",
    );
    assert_eq!(nd.probe, dollars(1_000));
    let of = |c: &str| {
        nd.rates
            .iter()
            .find(|r| r.character == c)
            .unwrap_or_else(|| panic!("character {c} missing"))
    };
    assert_eq!(of("taxable_interest").tax_on_probe, dollars(220));
    assert_eq!(of("taxable_interest").rate, Rate::parse("0.22").unwrap());
    assert_eq!(of("short_term_gain").tax_on_probe, dollars(220));
    assert_eq!(of("long_term_gain").tax_on_probe, dollars(150));
    assert_eq!(of("long_term_gain").rate, Rate::parse("0.15").unwrap());
    assert_eq!(of("qualified_dividend").tax_on_probe, dollars(150));
    assert_eq!(of("tax_exempt").tax_on_probe, Amount::ZERO);
    assert_eq!(of("tax_exempt").rate, Rate::from_millionths(0));
}

/// Above the NIIT MAGI threshold every INVESTMENT character picks up the 3.8%
/// surtax on top of its bracket rate (wage income would not — Additional
/// Medicare is wage-based and cancels in the difference).
///
/// ```text
/// Base: MFS wages 300,000 → AGI 300,000, taxable 283,900 (35% bracket,
/// top 384,350). MAGI is 175,000 over the 125,000 MFS threshold and base
/// NII = 0, so the NIIT base grows dollar-for-dollar with each probe.
/// taxable interest / short-term: 35% + 3.8%               → $388 on $1,000
/// long-term / qualified: [283,900, 284,900] inside the 15% band
///   (top 306,850): 15% + 3.8%                             → $188 on $1,000
/// ```
#[test]
fn next_dollar_rates_pick_up_niit_above_the_magi_threshold() {
    let p = params();
    let s = scenario(
        r#"{
          "schema": "estimate-scenario/v1",
          "filing_status": "mfs",
          "wages": "300000"
        }"#,
    );
    let nd = crate::estimate::next_dollar::analyze(
        &p,
        &s.effective_figures(),
        FilingStatus::Mfs,
        "2026-01-01",
    );
    let of = |c: &str| nd.rates.iter().find(|r| r.character == c).unwrap();
    assert_eq!(of("taxable_interest").tax_on_probe, dollars(388));
    assert_eq!(of("taxable_interest").rate, Rate::parse("0.388").unwrap());
    assert_eq!(of("short_term_gain").tax_on_probe, dollars(388));
    assert_eq!(of("long_term_gain").tax_on_probe, dollars(188));
    // No open LT loss → no crossover note; the preferential rate needs no
    // explaining.
    assert!(of("long_term_gain").note.is_none());
    assert_eq!(of("qualified_dividend").tax_on_probe, dollars(188));
    assert_eq!(of("tax_exempt").tax_on_probe, Amount::ZERO);
}

/// The reason this module is a finite difference and not a rate table: with a
/// long-term loss carryforward still open, an extra LONG-TERM dollar prices
/// at the ORDINARY rate — it shrinks the LT loss, which un-shields a
/// short-term dollar in the Schedule D netting. A table would say 15%+NIIT.
/// Qualified dividends bypass the netting and keep the preferential rate.
///
/// ```text
/// Base: MFS wages 300,000 + ST gains 50,000 − LT carryforward 20,000
///   Schedule D: LT net −20,000 offsets ST → 30,000, all SHORT-TERM character
///   AGI 330,000; NII 30,000; MAGI 205,000 over the 125,000 threshold
///   taxable 313,900 — inside the 35% bracket (top 384,350)
/// LT probe +1,000: LT net −19,000 → ST-character income 31,000
///   ordinary +350, NIIT +38                                → $388 on $1,000
/// Qualified probe: stacks at [313,900, 314,900], inside the 15% band
///   (top 306,850)? NO — above it → 20% + 3.8%              → $238 on $1,000
/// ```
#[test]
fn next_dollar_long_term_prices_ordinary_while_a_lt_loss_carryforward_is_open() {
    let p = params();
    let s = scenario(
        r#"{
          "schema": "estimate-scenario/v1",
          "filing_status": "mfs",
          "wages": "300000",
          "short_term_gains": "50000",
          "long_term_loss_carryforward": "20000"
        }"#,
    );
    let nd = crate::estimate::next_dollar::analyze(
        &p,
        &s.effective_figures(),
        FilingStatus::Mfs,
        "2026-01-01",
    );
    let of = |c: &str| nd.rates.iter().find(|r| r.character == c).unwrap();
    // The headline: the LT dollar costs exactly what the ST dollar costs.
    assert_eq!(of("long_term_gain").tax_on_probe, dollars(388));
    assert_eq!(
        of("long_term_gain").rate,
        of("short_term_gain").rate,
        "an LT dollar must price ordinary while it only shrinks the LT loss"
    );
    // The crossover is NAMED on the row, with the exact remaining loss —
    // the surface answers "why 40.8% on a long-term dollar?" itself.
    let note = of("long_term_gain").note.as_deref().unwrap_or_default();
    assert!(
        note.contains("$20000.00") && note.contains("ordinary rate"),
        "the LT note must name the crossover figure: {note}"
    );
    // Qualified dividends bypass the netting: preferential 20% band + NIIT.
    assert_eq!(of("qualified_dividend").tax_on_probe, dollars(238));
}

/// (b) MFJ with large short-term gains, a loss carryforward, preferential
/// income, NIIT, Additional Medicare Tax, and a binding 110% prior-year safe
/// harbor that produces a real 1040-ES schedule mid-year.
///
/// ```text
/// Schedule D netting
///   short-term net = 120,000 - 20,000 carryforward = 100,000  (ordinary rates)
///   long-term  net =  30,000                                  (preferential)
///   net total      = 130,000, so no loss allowance is in play
///
/// AGI = wages 300,000 + interest 2,000 + ordinary dividends 6,000
///       + capital 130,000                                     = 438,000
/// deduction      = 32,200 standard (MFJ; nothing itemized)
/// taxable income = 438,000 - 32,200                           = 405,800
///
/// stacking: preferential = qualified dividends 4,000 + LTCG 30,000 = 34,000
///           ordinary     = 405,800 - 34,000                        = 371,800
///
/// ordinary tax (MFJ table)
///   10% x 24,800                          =  2,480
///   12% x (100,800 - 24,800)  =  76,000   =  9,120   (cumulative 11,600)
///   22% x (211,400 - 100,800) = 110,600   = 24,332   (cumulative 35,932)
///   24% x (371,800 - 211,400) = 160,400   = 38,496
///                                           ------
///                                           74,428
/// preferential: the 34,000 slice sits on [371,800 .. 405,800], entirely
///   inside the 15% band (0% band ends at 98,900; 15% band ends at 613,700)
///   15% x 34,000                          =  5,100
/// tax before credits = 74,428 + 5,100     = 79,528
///
/// CTC: 2 x 2,200 = 4,400 claimed
///   AGI over the 400,000 MFJ threshold = 38,000 -> 38 steps x 50 = 1,900
///   allowed = 4,400 - 1,900                                      =  2,500
///
/// Additional Medicare: 0.9% x (300,000 - 250,000)                =    450
///   (the employer withheld 0.9% x (300,000 - 200,000) = 900, credited below)
/// NIIT: NII = 2,000 + 6,000 + 130,000 = 138,000
///       MAGI over 250,000 = 188,000, so the base is NII
///       3.8% x 138,000                                          =  5,244
///
/// total liability = 79,528 - 2,500 + 450 + 5,244                = 82,722
/// payments = withholding 40,000 + AddMed withheld 900 + estimated 5,000
///                                                               = 45,900
/// balance due                                                   = 36,822
///
/// safe harbor
///   90% of current year  = 0.90 x 82,722 = 74,449.80
///   110% of prior year   = 1.10 x 60,000 = 66,000.00   (prior AGI 280,000 > 150,000)
///   the smaller binds -> required 66,000, shortfall 66,000 - 45,900 = 20,100
///
/// quarterly schedule as of 2026-08-12 (Q1 and Q2 already past)
///   withholding credit 40,900 spread evenly = 10,225 per period
///   installments are 25% of 66,000 = 16,500 each
///   Q1 04-15 need 16,500, credited 10,225 + 5,000 estimated = 15,225 -> SHORT
///   Q2 06-15 need 33,000, credited 20,450 + 5,000           = 25,450 -> SHORT
///   Q3 09-15 need 49,500, credited 30,675 + 5,000 = 35,675  -> pay 13,825
///   Q4 01-15 need 66,000, credited 40,900 + 5,000 + 13,825 = 59,725 -> pay 6,275
///                                                        total 20,100 = shortfall
/// ```
#[test]
fn golden_b_mfj_gains_niit_addmed_and_a_quarterly_schedule() {
    let p = params();
    let s = scenario(
        r#"{
          "schema": "estimate-scenario/v1",
          "tax_year": 2026,
          "filing_status": "mfj",
          "wages": "300000",
          "federal_withholding_ytd": "40000",
          "additional_medicare_withheld": "900",
          "short_term_gains": "120000",
          "long_term_gains": "30000",
          "capital_loss_carryforward": "20000",
          "ordinary_dividends": "6000",
          "qualified_dividends": "4000",
          "interest": "2000",
          "dependents_ctc": 2,
          "prior_year": { "total_tax": "60000", "agi": "280000" },
          "estimated_payments": [{ "date": "2026-04-15", "amount": "5000" }]
        }"#,
    );
    let e = compute(&p, &s, "2026-08-12");

    // Schedule D
    assert_eq!(e.capital.short_term_net, dollars(100_000));
    assert_eq!(e.capital.long_term_net, dollars(30_000));
    assert_eq!(e.capital.ordinary_component, dollars(100_000));
    assert_eq!(e.capital.preferential_component, dollars(30_000));
    assert_eq!(e.capital.deductible_loss, Amount::ZERO);
    assert_eq!(e.capital.carryforward_to_next_year, Amount::ZERO);

    assert_eq!(e.agi, dollars(438_000));
    assert_eq!(e.deduction.chosen, DeductionKind::Standard);
    assert_eq!(e.tax.taxable_income, dollars(405_800));
    assert_eq!(e.tax.preferential_income, dollars(34_000));
    assert_eq!(e.tax.ordinary_income, dollars(371_800));
    assert_eq!(e.tax.ordinary_tax, dollars(74_428));
    assert_eq!(e.tax.preferential_tax, dollars(5_100));
    assert_eq!(e.tax.before_credits, dollars(79_528));

    // The whole preferential slice lands in one band, at 15%.
    assert_eq!(e.tax.preferential_bands.len(), 1);
    assert_eq!(e.tax.preferential_bands[0].rate.to_string(), "0.15");
    assert_eq!(e.tax.preferential_bands[0].income, dollars(34_000));

    assert_eq!(e.ctc.claimed, dollars(4_400));
    assert_eq!(e.ctc.phaseout_reduction, dollars(1_900));
    assert_eq!(e.ctc.allowed, dollars(2_500));
    assert!(!e.ctc.limited_by_tax);

    assert_eq!(e.additional_medicare.liability, dollars(450));
    assert_eq!(e.niit.net_investment_income, dollars(138_000));
    assert_eq!(e.niit.base, dollars(138_000));
    assert_eq!(e.niit.liability, dollars(5_244));

    assert_eq!(e.total_liability, dollars(82_722));
    assert_eq!(e.payments.withholding_credit, dollars(40_900));
    assert_eq!(e.payments.total, dollars(45_900));
    assert_eq!(e.balance, dollars(36_822));

    let sh = &e.safe_harbor;
    assert_eq!(sh.targets[0].amount, money("74449.80"));
    assert_eq!(sh.targets[1].amount, dollars(66_000));
    assert_eq!(sh.binding_id, "prior_year");
    assert!(sh.binding_label.contains("110%"));
    assert_eq!(sh.required, dollars(66_000));
    assert_eq!(sh.shortfall, dollars(20_100));
    assert_eq!(sh.status, "short");
    assert_eq!(sh.prior_year_multiplier.unwrap().to_string(), "1.1");
    assert!(!sh.de_minimis_applies);

    let statuses: Vec<&str> = sh.schedule.iter().map(|i| i.status).collect();
    assert_eq!(statuses, vec!["short", "short", "upcoming", "upcoming"]);
    let pays: Vec<Amount> = sh.schedule.iter().map(|i| i.pay).collect();
    assert_eq!(
        pays,
        vec![Amount::ZERO, Amount::ZERO, dollars(13_825), dollars(6_275)]
    );
    assert_eq!(sh.schedule_total, dollars(20_100));
    assert_eq!(sh.schedule_total, sh.shortfall);
    assert_eq!(sh.schedule[0].cumulative_credited, dollars(15_225));
    assert_eq!(sh.schedule[2].cumulative_required, dollars(49_500));

    let codes = codes(&e);
    // The $20k prior loss is a short-term carryover that nets within short-term;
    // its character is now tracked, not flagged as an untracked simplification.
    assert_eq!(e.capital.short_term_carryforward_applied, dollars(20_000));
    assert_eq!(e.capital.short_term_net, dollars(100_000));
    assert!(!codes.contains(&"carryforward_character"));
    assert!(codes.contains(&"past_installment_short"));
    // The employer's Additional Medicare withholding was supplied, so the
    // "your balance is overstated" warning must NOT fire.
    assert!(
        !codes.contains(&"additional_medicare_withholding"),
        "{codes:?}"
    );
}

/// (c) Itemizing wins because of the medical floor, and the pending-confidence
/// SALT parameter surfaces as a warning.
///
/// ```text
/// AGI = 120,000 (wages only)
/// itemized
///   medical:    30,000 paid - 7.5% x 120,000 = 9,000 floor = 21,000
///   SALT:       12,000 paid, cap 40,400 (no phase-down below 505,000 AGI)
///                                                          = 12,000
///   mortgage:                                                 9,000
///   charitable:  3,000 paid - 0.5% x 120,000 = 600 floor   =  2,400
///                                                            ------
///                                                            44,400
/// standard (MFJ) = 32,200, so itemizing wins by 12,200
/// taxable income = 120,000 - 44,400 = 75,600
/// ordinary tax (MFJ table)
///   10% x 24,800                       = 2,480
///   12% x (75,600 - 24,800) = 50,800   = 6,096
///                                        -----
///                                        8,576
/// total liability 8,576 against 12,000 withheld -> refund 3,424
/// safe harbor: required 0.90 x 8,576 = 7,718.40, already covered; and since
///   tax less withholding is negative, the $1,000 de-minimis exception applies
///   too, so no 1040-ES vouchers are scheduled.
/// ```
#[test]
fn golden_c_itemized_wins_on_the_medical_floor() {
    let p = params();
    let s = scenario(
        r#"{
          "schema": "estimate-scenario/v1",
          "filing_status": "mfj",
          "wages": "120000",
          "federal_withholding_ytd": "12000",
          "itemized": {
            "medical_paid": "30000",
            "salt_paid": "12000",
            "mortgage_interest": "9000",
            "charitable": "3000"
          }
        }"#,
    );
    let e = compute(&p, &s, "2026-01-01");

    let it = &e.deduction.itemized;
    assert_eq!(it.medical_floor, dollars(9_000));
    assert_eq!(it.medical_deductible, dollars(21_000));
    assert_eq!(it.salt_cap, dollars(40_400));
    assert_eq!(it.salt_deductible, dollars(12_000));
    assert_eq!(it.charitable_floor, dollars(600));
    assert_eq!(it.charitable_deductible, dollars(2_400));
    assert_eq!(it.total, dollars(44_400));

    assert_eq!(e.deduction.standard, dollars(32_200));
    assert_eq!(e.deduction.chosen, DeductionKind::Itemized);
    assert_eq!(e.deduction.amount, dollars(44_400));
    assert_eq!(e.tax.taxable_income, dollars(75_600));
    assert_eq!(e.tax.ordinary_tax, dollars(8_576));
    assert_eq!(e.total_liability, dollars(8_576));
    assert_eq!(e.balance, dollars(-3_424));
    assert_eq!(e.balance_kind(), "refund");

    let sh = &e.safe_harbor;
    assert_eq!(sh.required, money("7718.40"));
    assert_eq!(sh.shortfall, Amount::ZERO);
    assert!(sh.de_minimis_applies);
    assert_eq!(sh.status, "covered");
    assert!(sh.schedule.iter().all(|i| i.pay.is_zero()));

    // The TY2026 SALT cap is statutory (§ 164(b)(7)) and confirmed: using it
    // raises no pending-param caveat.
    let codes = codes(&e);
    assert!(!codes.contains(&"pending_param:salt"), "{codes:?}");
    // The SALT deduction is an AMT addback — now COMPUTED rather than warned:
    // the addback is the deducted (capped) SALT, and for this scenario the
    // exemption keeps AMT at zero, so no `amt_applies` warning fires.
    assert_eq!(e.amt.addback, e.deduction.itemized.salt_deductible);
    assert_eq!(e.amt.amt, Amount::ZERO);
    assert!(!codes.contains(&"amt_applies"), "{codes:?}");

    // Were the cap pending, the same run would have to say so, naming the
    // parameter, its source and what confirms it.
    let mut pending = params();
    pending.salt.confidence = crate::estimate::params::Confidence::Pending;
    pending.salt.confirm_with = Some("the TY2026 Schedule A instructions".into());
    let e = compute(&pending, &s, "2026-01-01");
    let salt_warning = e
        .warnings
        .iter()
        .find(|w| w.code == "pending_param:salt")
        .unwrap();
    assert!(salt_warning.message.contains("pending-confidence"));
    assert!(salt_warning.message.contains("§ 164(b)(7)"));
    assert!(salt_warning
        .message
        .contains("Confirmed by: the TY2026 Schedule A instructions"));
}

/// (d) MFJ vs MFS on identical figures, which is what `--compare` renders.
/// The capital-loss allowance is the status difference the comparison exists
/// to show: $3,000 jointly, $1,500 separately.
///
/// ```text
/// carryforward 10,000 with no gains -> a 10,000 net capital loss
///   MFJ: 3,000 deductible, 7,000 carried forward; AGI 100,000 - 3,000 =  97,000
///   MFS: 1,500 deductible, 8,500 carried forward; AGI 100,000 - 1,500 =  98,500
/// taxable income
///   MFJ:  97,000 - 32,200 standard = 64,800
///   MFS:  98,500 - 16,100 standard = 82,400
/// tax
///   MFJ: 10% x 24,800 = 2,480; 12% x (64,800 - 24,800) = 4,800   ->  7,280
///   MFS: 10% x 12,400 = 1,240; 12% x 38,000 = 4,560;
///        22% x (82,400 - 50,400) = 7,040                         -> 12,840
///   filing separately costs 5,560 more on the same numbers
/// ```
#[test]
fn golden_d_compare_mfj_vs_mfs_including_the_capital_loss_cap() {
    let p = params();
    let s = scenario(
        r#"{
          "schema": "estimate-scenario/v1",
          "filing_status": "mfj",
          "wages": "100000",
          "federal_withholding_ytd": "10000",
          "capital_loss_carryforward": "10000"
        }"#,
    );
    let joint = compute_as(&p, &s.figures, FilingStatus::Mfj, "2026-01-01");
    let separate = compute_as(&p, &s.figures, FilingStatus::Mfs, "2026-01-01");

    assert_eq!(joint.capital.loss_cap, dollars(3_000));
    assert_eq!(joint.capital.deductible_loss, dollars(3_000));
    assert_eq!(joint.capital.carryforward_to_next_year, dollars(7_000));
    assert_eq!(joint.agi, dollars(97_000));
    assert_eq!(joint.tax.taxable_income, dollars(64_800));
    assert_eq!(joint.total_liability, dollars(7_280));

    assert_eq!(separate.capital.loss_cap, dollars(1_500));
    assert_eq!(separate.capital.deductible_loss, dollars(1_500));
    assert_eq!(separate.capital.carryforward_to_next_year, dollars(8_500));
    assert_eq!(separate.agi, dollars(98_500));
    assert_eq!(separate.tax.taxable_income, dollars(82_400));
    assert_eq!(separate.total_liability, dollars(12_840));

    assert_eq!(
        separate.total_liability - joint.total_liability,
        dollars(5_560)
    );

    // Both runs must flag that the loss did not fully deduct this year.
    for e in [&joint, &separate] {
        assert!(codes(e).contains(&"carryforward_generated"));
    }
}

/// The 0% capital-gains band is real money for a low-ordinary-income year,
/// and the stacking rule is what makes it work: preferential income sits on
/// top of ordinary income, so a small ordinary base leaves room underneath
/// the 0% ceiling.
///
/// ```text
/// AGI = 20,000 wages + 90,000 long-term gains = 110,000
/// taxable income = 110,000 - 32,200 standard  =  77,800
/// preferential = 90,000 capped at taxable income
///   ordinary = 77,800 - 77,800 = 0 ... but preferential cannot exceed
///   taxable income, so preferential = 77,800 and ordinary = 0
/// The 90,000 slice sits on [0 .. 77,800]; the MFJ 0% band ends at 98,900,
/// so all of it is taxed at 0% and the total tax is zero.
/// ```
#[test]
fn preferential_stacking_uses_the_zero_rate_band_first() {
    let p = params();
    let s = scenario(
        r#"{
          "schema": "estimate-scenario/v1",
          "filing_status": "mfj",
          "wages": "20000",
          "long_term_gains": "90000"
        }"#,
    );
    let e = compute(&p, &s, "2026-01-01");
    assert_eq!(e.agi, dollars(110_000));
    assert_eq!(e.tax.taxable_income, dollars(77_800));
    assert_eq!(e.tax.ordinary_income, Amount::ZERO);
    assert_eq!(e.tax.preferential_income, dollars(77_800));
    assert_eq!(e.tax.preferential_bands.len(), 1);
    assert_eq!(e.tax.preferential_bands[0].rate.to_string(), "0");
    assert_eq!(e.tax.before_credits, Amount::ZERO);
}

/// A preferential slice that spans two bands has to split at the breakpoint.
///
/// ```text
/// AGI = 80,000 wages + 600,000 long-term gains = 680,000
/// taxable income = 680,000 - 32,200            = 647,800
/// ordinary income = 647,800 - 600,000          =  47,800
/// the 600,000 slice sits on [47,800 .. 647,800]:
///    0%: 98,900 - 47,800                       =  51,100 -> 0
///   15%: 613,700 - 98,900                      = 514,800 -> 77,220
///   20%: 647,800 - 613,700                     =  34,100 ->  6,820
/// ```
#[test]
fn preferential_stacking_splits_across_bands() {
    let p = params();
    let s = scenario(
        r#"{
          "schema": "estimate-scenario/v1",
          "filing_status": "mfj",
          "wages": "80000",
          "long_term_gains": "600000"
        }"#,
    );
    let e = compute(&p, &s, "2026-01-01");
    assert_eq!(e.tax.ordinary_income, dollars(47_800));
    let bands = &e.tax.preferential_bands;
    assert_eq!(bands.len(), 3);
    assert_eq!(bands[0].income, dollars(51_100));
    assert_eq!(bands[0].tax, Amount::ZERO);
    assert_eq!(bands[1].income, dollars(514_800));
    assert_eq!(bands[1].tax, dollars(77_220));
    assert_eq!(bands[2].income, dollars(34_100));
    assert_eq!(bands[2].tax, dollars(6_820));
    assert_eq!(e.tax.preferential_tax, dollars(84_040));
}

/// The SALT phase-down: above 505,000 of AGI the 40,400 cap falls by 30 cents
/// per dollar, never below the 10,000 floor.
///
/// ```text
/// AGI 600,000 -> over = 95,000; 30% x 95,000 = 28,500
///   cap = 40,400 - 28,500 = 11,900   (still above the 10,000 floor)
/// AGI 700,000 -> over = 195,000; 30% x 195,000 = 58,500
///   cap = 40,400 - 58,500 < 10,000, so the floor holds it at 10,000
/// ```
#[test]
fn salt_cap_phases_down_to_its_floor() {
    let p = params();
    let at = |agi: i64| {
        let s = scenario(&format!(
            r#"{{
              "schema": "estimate-scenario/v1",
              "filing_status": "mfj",
              "wages": "{agi}",
              "itemized": {{ "salt_paid": "60000" }}
            }}"#
        ));
        compute(&p, &s, "2026-01-01").deduction.itemized.salt_cap
    };
    assert_eq!(at(400_000), dollars(40_400));
    assert_eq!(at(600_000), dollars(11_900));
    assert_eq!(at(700_000), dollars(10_000));
}

/// The CTC phaseout charges a full $50 step for a *fraction* of $1,000 over
/// the threshold — $1 over costs the same as $999 over.
#[test]
fn ctc_phaseout_rounds_the_step_up() {
    let p = params();
    let at = |wages: &str| {
        let s = scenario(&format!(
            r#"{{
              "schema": "estimate-scenario/v1",
              "filing_status": "mfj",
              "wages": "{wages}",
              "dependents_ctc": 3
            }}"#
        ));
        let e = compute(&p, &s, "2026-01-01");
        (e.ctc.phaseout_reduction, e.ctc.after_phaseout)
    };
    assert_eq!(at("400000"), (Amount::ZERO, dollars(6_600)));
    assert_eq!(at("400001"), (dollars(50), dollars(6_550)));
    assert_eq!(at("401000"), (dollars(50), dollars(6_550)));
    assert_eq!(at("401001"), (dollars(100), dollars(6_500)));
    // A high enough AGI wipes the credit out entirely, never past zero.
    assert_eq!(at("600000"), (dollars(6_600), Amount::ZERO));
}

/// Schedule 8812, tax below the credit: the nonrefundable part stops at tax
/// and the remainder is refunded as the Additional Child Tax Credit.
///
/// ```text
/// MFJ, wages 50,000, two children, withholding 2,000
/// taxable income  = 50,000 - 32,200 = 17,800  -> tax 10% = 1,780
/// line 12  credit after phaseout   = 2 x 2,200       = 4,400 (AGI < 400,000)
/// line 13  tax limit               = 1,780
/// line 14  nonrefundable           = 1,780
/// line 16a unused                  = 4,400 - 1,780   = 2,620
/// line 16b refundable cap          = 2 x 1,700       = 3,400
/// line 17  smaller                 = 2,620
/// line 20  15% x (50,000 - 2,500)  = 7,125
/// line 27  ACTC                    = 2,620  (every unused dollar refunded)
/// total tax (1040 line 24)         = 0
/// total liability                  = 0 - 2,620       = -2,620
/// balance                          = -2,620 - 2,000  = -4,620 (refund)
/// safe harbor: 90% of max(-2,620, 0) = 0 required
/// ```
#[test]
fn actc_refunds_the_credit_tax_cannot_absorb() {
    let e = compute(
        &params(),
        &scenario(
            r#"{ "schema": "estimate-scenario/v1", "filing_status": "mfj",
                  "wages": "50000", "dependents_ctc": 2,
                  "federal_withholding_ytd": "2000" }"#,
        ),
        "2026-01-01",
    );
    assert_eq!(e.tax.before_credits, dollars(1_780));
    assert_eq!(e.ctc.tax_limit, dollars(1_780));
    assert_eq!(e.ctc.allowed, dollars(1_780));
    assert!(e.ctc.limited_by_tax);
    let a = &e.ctc.additional;
    assert_eq!(a.unused, dollars(2_620));
    assert_eq!(a.refundable_cap, dollars(3_400));
    assert_eq!(a.capped, dollars(2_620));
    assert_eq!(a.earned_income, dollars(50_000));
    assert_eq!(a.earned_income_over_threshold, dollars(47_500));
    assert_eq!(a.earned_income_limit, dollars(7_125));
    assert_eq!(a.social_security, None);
    assert_eq!(a.amount, dollars(2_620));
    assert_eq!(a.limited_by, ActcLimit::None);
    assert_eq!(e.total_tax, Amount::ZERO);
    assert_eq!(e.total_liability, dollars(-2_620));
    assert_eq!(e.balance, dollars(-4_620));
    // 1040 line 33 = withholding 2,000 + ACTC 2,620; against line 24 (0)
    // it reaches the same refund as `balance`.
    assert_eq!(e.payments.total, dollars(2_000));
    assert_eq!(e.payments.refundable_credits, dollars(2_620));
    assert_eq!(e.payments.total_with_refundable_credits, dollars(4_620));
    assert_eq!(
        e.total_tax - e.payments.total_with_refundable_credits,
        e.balance
    );
    assert_eq!(e.safe_harbor.required, Amount::ZERO);
    assert!(codes(&e).contains(&"actc_earned_income"));
}

/// Schedule 8812, tax above the credit: the whole credit is nonrefundable and
/// nothing is left for Part II.
///
/// ```text
/// MFJ, wages 120,000, two children
/// taxable income = 120,000 - 32,200 = 87,800
/// tax = 10% x 24,800 + 12% x (87,800 - 24,800) = 2,480 + 7,560 = 10,040
/// line 14 nonrefundable = 4,400; line 16a unused = 0; ACTC = 0
/// total tax = total liability = 10,040 - 4,400 = 5,640
/// ```
#[test]
fn actc_is_zero_when_tax_absorbs_the_whole_credit() {
    let e = compute(
        &params(),
        &scenario(
            r#"{ "schema": "estimate-scenario/v1", "filing_status": "mfj",
                  "wages": "120000", "dependents_ctc": 2 }"#,
        ),
        "2026-01-01",
    );
    assert_eq!(e.tax.before_credits, dollars(10_040));
    assert_eq!(e.ctc.allowed, dollars(4_400));
    assert!(!e.ctc.limited_by_tax);
    assert_eq!(e.ctc.additional.unused, Amount::ZERO);
    assert_eq!(e.ctc.additional.amount, Amount::ZERO);
    assert_eq!(e.ctc.additional.limited_by, ActcLimit::None);
    assert_eq!(e.total_tax, dollars(5_640));
    assert_eq!(e.total_liability, dollars(5_640));
    assert!(!codes(&e).contains(&"actc_earned_income"));
}

/// The two Part II limits each binding in turn.
///
/// ```text
/// per-child cap: MFJ, wages 40,000, two children
///   tax 10% x (40,000 - 32,200) = 780; unused 4,400 - 780 = 3,620
///   cap 3,400 < earned-income limit 15% x 37,500 = 5,625  -> ACTC 3,400
/// earned income: HOH, wages 10,000, one child
///   taxable 0 (standard deduction 24,150), tax 0; unused 2,200
///   cap 1,700; earned-income limit 15% x (10,000 - 2,500) = 1,125 -> ACTC 1,125
/// under the threshold: HOH, wages 2,000, one child -> line 19 is 0, ACTC 0
/// ```
#[test]
fn actc_is_capped_per_child_and_by_earned_income() {
    let p = params();
    let cap = compute(
        &p,
        &scenario(
            r#"{ "schema": "estimate-scenario/v1", "filing_status": "mfj",
                  "wages": "40000", "dependents_ctc": 2 }"#,
        ),
        "2026-01-01",
    );
    assert_eq!(cap.ctc.additional.unused, dollars(3_620));
    assert_eq!(cap.ctc.additional.earned_income_limit, dollars(5_625));
    assert_eq!(cap.ctc.additional.amount, dollars(3_400));
    assert_eq!(cap.ctc.additional.limited_by, ActcLimit::RefundableCap);

    let earned = compute(
        &p,
        &scenario(
            r#"{ "schema": "estimate-scenario/v1", "filing_status": "hoh",
                  "wages": "10000", "dependents_ctc": 1 }"#,
        ),
        "2026-01-01",
    );
    let a = &earned.ctc.additional;
    assert_eq!(earned.ctc.allowed, Amount::ZERO);
    assert_eq!(a.unused, dollars(2_200));
    assert_eq!(a.capped, dollars(1_700));
    assert_eq!(a.earned_income_over_threshold, dollars(7_500));
    assert_eq!(a.earned_income_limit, dollars(1_125));
    assert_eq!(a.refundable_limit, dollars(1_125));
    assert_eq!(a.amount, dollars(1_125));
    assert_eq!(a.limited_by, ActcLimit::EarnedIncome);
    assert_eq!(earned.total_liability, dollars(-1_125));

    let under = compute(
        &p,
        &scenario(
            r#"{ "schema": "estimate-scenario/v1", "filing_status": "hoh",
                  "wages": "2000", "dependents_ctc": 1 }"#,
        ),
        "2026-01-01",
    );
    assert_eq!(
        under.ctc.additional.earned_income_over_threshold,
        Amount::ZERO
    );
    assert_eq!(under.ctc.additional.amount, Amount::ZERO);
    assert_eq!(under.ctc.additional.limited_by, ActcLimit::EarnedIncome);
}

/// The phaseout reduces the credit BEFORE the split (Schedule 8812 line 12
/// feeds both line 14 and line 16a), so it shrinks the refundable side too.
/// No real household both clears the $400,000 MFJ threshold and owes less
/// tax than its credit, so the threshold is lowered to make the interaction
/// observable.
///
/// ```text
/// MFJ, wages 40,000, two children, phaseout threshold moved to 30,000
/// over = 10,000 -> 10 steps x 50 = 500; line 12 = 4,400 - 500 = 3,900
/// tax 780 -> line 14 = 780; line 16a = 3,900 - 780 = 3,120
/// line 16b = 3,400; line 20 = 5,625 -> ACTC 3,120 (not the 3,400 cap)
/// ```
#[test]
fn the_phaseout_reduces_the_credit_before_the_refundable_split() {
    let mut p = params();
    p.child_tax_credit.value.phaseout_threshold.mfj = dollars(30_000);
    let e = compute(
        &p,
        &scenario(
            r#"{ "schema": "estimate-scenario/v1", "filing_status": "mfj",
                  "wages": "40000", "dependents_ctc": 2 }"#,
        ),
        "2026-01-01",
    );
    assert_eq!(e.ctc.phaseout_reduction, dollars(500));
    assert_eq!(e.ctc.after_phaseout, dollars(3_900));
    assert_eq!(e.ctc.allowed, dollars(780));
    assert_eq!(e.ctc.additional.unused, dollars(3_120));
    assert_eq!(e.ctc.additional.amount, dollars(3_120));
    assert_eq!(e.ctc.additional.limited_by, ActcLimit::None);
    assert_eq!(e.total_liability, dollars(-3_120));
}

/// Part II-B: with three or more children the refundable limit is the
/// greater of line 20 and social security taxes less the EIC.
///
/// ```text
/// MFJ, wages 4,000, three children: tax 0; unused 6,600; cap 5,100
/// line 20 = 15% x 1,500 = 225
/// line 21 = 6.2% x 4,000 + 1.45% x 4,000 = 248 + 58 = 306; EIC 0 -> 306
/// line 26 = max(225, 306) = 306 -> ACTC 306
/// two children, same wages: no Part II-B -> ACTC 225
/// three children, wages 12,000: line 20 = 1,425 > FICA 918 -> ACTC 1,425
/// ```
#[test]
fn three_children_reach_the_social_security_alternative() {
    let p = params();
    let at = |wages: &str, children: u32| {
        compute(
            &p,
            &scenario(&format!(
                r#"{{ "schema": "estimate-scenario/v1", "filing_status": "mfj",
                      "wages": "{wages}", "dependents_ctc": {children} }}"#
            )),
            "2026-01-01",
        )
    };
    let e = at("4000", 3);
    let a = &e.ctc.additional;
    assert_eq!(a.capped, dollars(5_100));
    assert_eq!(a.earned_income_limit, dollars(225));
    let ss = a.social_security.as_ref().expect("Part II-B reached");
    assert_eq!(ss.social_security_tax, dollars(248));
    assert_eq!(ss.medicare_tax, dollars(58));
    assert_eq!(ss.total, dollars(306));
    assert_eq!(ss.net, dollars(306));
    assert_eq!(a.refundable_limit, dollars(306));
    assert_eq!(a.amount, dollars(306));
    assert_eq!(a.limited_by, ActcLimit::SocialSecurity);
    assert!(codes(&e).contains(&"actc_social_security_derived"));

    let two = at("4000", 2);
    assert_eq!(two.ctc.additional.social_security, None);
    assert_eq!(two.ctc.additional.amount, dollars(225));
    assert!(!codes(&two).contains(&"actc_social_security_derived"));

    let higher = at("12000", 3);
    let ss = higher.ctc.additional.social_security.as_ref().unwrap();
    assert_eq!(ss.total, dollars(918));
    assert_eq!(higher.ctc.additional.amount, dollars(1_425));
    assert_eq!(higher.ctc.additional.limited_by, ActcLimit::EarnedIncome);
    assert!(!codes(&higher).contains(&"actc_social_security_derived"));
}

/// Withholding is deemed paid evenly, so late-year extra withholding cures
/// earlier quarters that estimated payments could not reach. Same total
/// payment, very different quarterly picture.
#[test]
fn withholding_is_spread_evenly_but_estimated_payments_count_when_paid() {
    let p = params();
    let base = r#"{
      "schema": "estimate-scenario/v1",
      "filing_status": "mfj",
      "wages": "200000",
      "PAYMENTS": "",
      "prior_year": { "total_tax": "30000", "agi": "190000" }
    }"#;
    let withheld = scenario(&base.replace(
        r#""PAYMENTS": "","#,
        r#""federal_withholding_ytd": "24000","#,
    ));
    let paid_late = scenario(&base.replace(
        r#""PAYMENTS": "","#,
        r#""estimated_payments": [{ "date": "2026-12-31", "amount": "24000" }],"#,
    ));

    let a = compute(&p, &withheld, "2027-01-16");
    let b = compute(&p, &paid_late, "2027-01-16");

    // Identical money and an identical target. MFJ on 200,000 of wages:
    // taxable 167,800; tax = 2,480 + 9,120 + 22% x 67,000 = 26,340.
    // 90% of that is 23,706, which is cheaper than 110% of the prior year
    // (33,000), so the current-year target binds for both runs.
    //
    // 24,000 of payments is deliberately between the target (23,706) and the
    // de-minimis line (26,340 - 1,000 = 25,340): enough to satisfy the safe
    // harbor, not enough to make § 6654(e)(1) waive the analysis outright —
    // which is what actually exercises the per-installment timing rule.
    assert_eq!(a.total_liability, dollars(26_340));
    assert_eq!(a.safe_harbor.binding_id, "current_year");
    assert_eq!(a.safe_harbor.required, money("23706.00"));
    assert_eq!(b.safe_harbor.required, money("23706.00"));
    assert_eq!(a.payments.total, b.payments.total);

    // Evenly-spread withholding meets every installment...
    assert!(a.safe_harbor.schedule.iter().all(|i| i.status == "met"));
    // ...while a single December payment leaves the first three short.
    let late: Vec<&str> = b.safe_harbor.schedule.iter().map(|i| i.status).collect();
    assert_eq!(late, vec!["short", "short", "short", "met"]);
    assert!(codes(&b).contains(&"past_installment_short"));
}

/// Capital losses and gains net against each other by character before the
/// annual allowance applies, and a long-term loss absorbed by short-term gain
/// leaves ordinary-rate income behind (not preferential).
#[test]
fn capital_netting_preserves_character() {
    let p = params();
    let net = |st: &str, lt: &str, cf: &str| {
        let s = scenario(&format!(
            r#"{{
              "schema": "estimate-scenario/v1",
              "filing_status": "mfj",
              "wages": "50000",
              "short_term_gains": "{st}",
              "long_term_gains": "{lt}",
              "capital_loss_carryforward": "{cf}"
            }}"#
        ));
        let e = compute(&p, &s, "2026-01-01");
        e.capital
    };

    // Short-term loss eats long-term gain; the survivor stays long-term.
    let c = net("0", "10000", "4000");
    assert_eq!(c.short_term_net, dollars(-4_000));
    assert_eq!(c.ordinary_component, Amount::ZERO);
    assert_eq!(c.preferential_component, dollars(6_000));

    // Long-term loss eats short-term gain; the survivor stays ordinary.
    let c = net("10000", "-4000", "0");
    assert_eq!(c.ordinary_component, dollars(6_000));
    assert_eq!(c.preferential_component, Amount::ZERO);

    // A net loss is capped at 3,000 for MFJ with the rest carried forward.
    let c = net("1000", "0", "9000");
    assert_eq!(c.net_total, dollars(-8_000));
    assert_eq!(c.deductible_loss, dollars(3_000));
    assert_eq!(c.carryforward_to_next_year, dollars(5_000));
    assert_eq!(c.agi_component(), dollars(-3_000));
}

#[test]
fn capital_carryover_keeps_short_and_long_term_character() {
    let p = params();
    let cap = |st: &str, lt: &str, st_cf: &str, lt_cf: &str| {
        let s = scenario(&format!(
            r#"{{ "schema": "estimate-scenario/v1", "filing_status": "mfj", "wages": "50000",
                  "short_term_gains": "{st}", "long_term_gains": "{lt}",
                  "capital_loss_carryforward": "{st_cf}", "long_term_loss_carryforward": "{lt_cf}" }}"#
        ));
        compute(&p, &s, "2026-01-01").capital
    };

    // A long-term carryover nets WITHIN long-term (not lumped as short-term):
    // 30k LT gain − 20k LT carryover = 10k long-term, taxed at preferential rates.
    let c = cap("0", "30000", "0", "20000");
    assert_eq!(c.long_term_net, dollars(10_000));
    assert_eq!(c.preferential_component, dollars(10_000));
    assert_eq!(c.long_term_carryforward_applied, dollars(20_000));

    // A long-term carryover that outruns its gain carries forward as LONG-term:
    // 5k LT gain − 20k LT carryover = −15k; $3k deducts, 12k carries long-term.
    let c = cap("0", "5000", "0", "20000");
    assert_eq!(c.net_total, dollars(-15_000));
    assert_eq!(c.deductible_loss, dollars(3_000));
    assert_eq!(c.short_term_carryforward_to_next_year, Amount::ZERO);
    assert_eq!(c.long_term_carryforward_to_next_year, dollars(12_000));

    // Both classes lose: the $3k deduction absorbs SHORT-term first, so it is the
    // long-term loss that survives to carry forward.
    let c = cap("-2000", "-5000", "0", "0");
    assert_eq!(c.net_total, dollars(-7_000));
    assert_eq!(c.short_term_carryforward_to_next_year, Amount::ZERO);
    assert_eq!(c.long_term_carryforward_to_next_year, dollars(4_000));

    // A short-term loss partly offset by a long-term gain carries the remainder
    // as short-term: −10k ST + 3k LT = −7k; $3k deducts, 4k carries short-term.
    let c = cap("-10000", "3000", "0", "0");
    assert_eq!(c.short_term_carryforward_to_next_year, dollars(4_000));
    assert_eq!(c.long_term_carryforward_to_next_year, Amount::ZERO);
}

/// The de-minimis test looks at withholding only: § 6654(e)(1) asks whether
/// tax less the § 31 withholding credit is under $1,000. Estimated payments
/// do not count toward it, so an otherwise-identical scenario funded by
/// estimated payments still needs the safe harbor.
#[test]
fn de_minimis_counts_withholding_only() {
    let p = params();
    let build = |field: &str| {
        scenario(&format!(
            r#"{{
              "schema": "estimate-scenario/v1",
              "filing_status": "single",
              "wages": "60000",
              {field}
            }}"#
        ))
    };
    // Single, 60,000 wages: taxable 43,900; tax = 1,240 + 12% x 31,500
    // = 1,240 + 3,780 = 5,020.
    let by_withholding = compute(
        &p,
        &build(r#""federal_withholding_ytd": "4500""#),
        "2026-01-01",
    );
    assert_eq!(by_withholding.total_liability, dollars(5_020));
    // 5,020 - 4,500 = 520 < 1,000 -> no penalty regardless of the target.
    assert!(by_withholding.safe_harbor.de_minimis_applies);
    assert_eq!(by_withholding.safe_harbor.status, "covered");

    let by_estimates = compute(
        &p,
        &build(r#""estimated_payments": [{ "date": "2026-04-15", "amount": "4500" }]"#),
        "2026-01-01",
    );
    assert!(!by_estimates.safe_harbor.de_minimis_applies);
    // 90% of 5,020 = 4,518 required, 4,500 paid -> an 18 dollar shortfall.
    assert_eq!(by_estimates.safe_harbor.shortfall, dollars(18));
}

/// Wages over the employer withholding threshold with no
/// `additional_medicare_withheld` on file overstates the balance due; the
/// engine must say so rather than quietly report a too-large number.
#[test]
fn missing_additional_medicare_withholding_is_named() {
    let p = params();
    let s = scenario(
        r#"{
          "schema": "estimate-scenario/v1",
          "filing_status": "single",
          "wages": "250000",
          "federal_withholding_ytd": "50000"
        }"#,
    );
    let e = compute(&p, &s, "2026-01-01");
    // 0.9% x (250,000 - 200,000 single threshold) = 450 of liability.
    assert_eq!(e.additional_medicare.liability, dollars(450));
    assert!(codes(&e).contains(&"additional_medicare_withholding"));
}

/// A second employer's Additional Medicare withholding (`unlinked_*`, which
/// no pull writes) adds to the pulled employer's share: both are credited,
/// and either alone satisfies the warning.
#[test]
fn unlinked_additional_medicare_withholding_adds_to_the_pulled_share() {
    let p = params();
    let s = scenario(
        r#"{
          "schema": "estimate-scenario/v1",
          "filing_status": "mfj",
          "wages": "500000",
          "federal_withholding_ytd": "90000",
          "additional_medicare_withheld": "900",
          "unlinked_additional_medicare_withheld": "450"
        }"#,
    );
    let e = compute(&p, &s, "2026-01-01");
    assert_eq!(e.payments.additional_medicare_withheld, dollars(1_350));
    assert_eq!(e.additional_medicare.withheld, dollars(1_350));
    assert!(!codes(&e).contains(&"additional_medicare_withholding"));

    let only_unlinked = scenario(
        r#"{
          "schema": "estimate-scenario/v1",
          "filing_status": "mfj",
          "wages": "500000",
          "unlinked_additional_medicare_withheld": "450"
        }"#,
    );
    let e = compute(&p, &only_unlinked, "2026-01-01");
    assert_eq!(e.payments.additional_medicare_withheld, dollars(450));
    assert!(!codes(&e).contains(&"additional_medicare_withholding"));
}

/// Regression: the Qualified Dividends and Capital Gain Tax Worksheet ends by
/// taking the SMALLER of the stacked computation and ordinary rates on all
/// taxable income (line 25 vs line 24). Without it the engine charges 15% on a
/// preferential slice that ordinary rates would tax at 12%.
///
/// ```text
/// MFJ, wages 131,100 + long-term gains 1,900 -> AGI 133,000
/// taxable income = 133,000 - 32,200 = 100,800
/// preferential = 1,900, so ordinary = 98,900
///   stacked: ordinary tax on 98,900 = 2,480 + 12% x 74,100 = 11,372
///            the 1,900 sits on [98,900 .. 100,800]; the 0% band ends at
///            98,900, so all of it lands at 15% = 285
///            total 11,657
///   all-ordinary: tax on the whole 100,800 = 11,600  (Rev. Proc. Table 1
///            publishes exactly this at the top of the 12% bracket)
/// the smaller is 11,600 -> the worksheet cap binds and saves 57
/// ```
#[test]
fn worksheet_takes_the_smaller_of_stacked_and_all_ordinary() {
    let p = params();
    let s = scenario(
        r#"{
          "schema": "estimate-scenario/v1",
          "filing_status": "mfj",
          "wages": "131100",
          "long_term_gains": "1900"
        }"#,
    );
    let e = compute(&p, &s, "2026-01-01");
    assert_eq!(e.tax.taxable_income, dollars(100_800));
    assert_eq!(e.tax.ordinary_income, dollars(98_900));
    assert_eq!(e.tax.stacked_tax, dollars(11_657));
    assert_eq!(e.tax.all_ordinary_tax, dollars(11_600));
    assert!(e.tax.worksheet_cap_applied);
    assert_eq!(e.tax.before_credits, dollars(11_600));

    // Well clear of the crossover the stacked figure is the smaller one and
    // the cap must not fire (golden case (b) territory).
    let s = scenario(
        r#"{
          "schema": "estimate-scenario/v1",
          "filing_status": "mfj",
          "wages": "131100",
          "long_term_gains": "60000"
        }"#,
    );
    let e = compute(&p, &s, "2026-01-01");
    assert!(!e.tax.worksheet_cap_applied);
    assert_eq!(e.tax.before_credits, e.tax.stacked_tax);
}

/// Regression: dates are compared as strings, so a non-zero-padded ISO date
/// (which `parse_iso` accepts) would sort after September and drop an April
/// payment out of every installment. Canonicalizing on load fixes the order.
#[test]
fn payment_dates_are_canonicalized_before_they_are_compared() {
    let p = params();
    let build = |date: &str| {
        scenario(&format!(
            r#"{{
              "schema": "estimate-scenario/v1",
              "filing_status": "single",
              "wages": "200000",
              "estimated_payments": [{{ "date": "{date}", "amount": "20000" }}]
            }}"#
        ))
    };
    // `Scenario::load` canonicalizes after validating; do the same here.
    let mut padded = build("2026-04-15");
    padded.canonicalize_dates();
    let mut ragged = build("2026-4-15");
    ragged.canonicalize_dates();
    assert_eq!(ragged.figures.estimated_payments[0].date, "2026-04-15");

    let a = compute(&p, &padded, "2026-08-12");
    let b = compute(&p, &ragged, "2026-08-12");
    assert_eq!(
        b.safe_harbor.schedule[0].cumulative_credited,
        a.safe_harbor.schedule[0].cumulative_credited
    );
    assert_eq!(b.safe_harbor.schedule_total, a.safe_harbor.schedule_total);
    // The April payment is credited from the first installment onward.
    assert!(a.safe_harbor.schedule[0].cumulative_credited >= dollars(20_000));
}

/// Regression: when § 6654(e)(1) waives the penalty outright, no installment
/// may be reported `short` and the "a penalty may already have accrued"
/// warning must not fire — the verdict directly above says covered.
#[test]
fn de_minimis_waives_the_installment_rows_too() {
    let p = params();
    let s = scenario(
        r#"{
          "schema": "estimate-scenario/v1",
          "filing_status": "single",
          "wages": "60000",
          "federal_withholding_ytd": "4500"
        }"#,
    );
    // Evaluated after every due date has passed, which is when the old code
    // reported four short quarters under a "covered" heading.
    let e = compute(&p, &s, "2027-01-16");
    assert!(e.safe_harbor.de_minimis_applies);
    assert_eq!(e.safe_harbor.status, "covered");
    assert!(e.safe_harbor.schedule.iter().all(|i| i.status == "waived"));
    assert!(e.safe_harbor.schedule.iter().all(|i| i.pay.is_zero()));
    assert!(!codes(&e).contains(&"past_installment_short"));
}

/// Regression: a negative AGI must not produce a negative floor, which would
/// report more medical/charitable deduction than was actually paid.
#[test]
fn agi_relative_floors_never_go_negative() {
    let p = params();
    let s = scenario(
        r#"{
          "schema": "estimate-scenario/v1",
          "filing_status": "mfj",
          "wages": "10000",
          "schedule_e_net": "-50000",
          "real_estate_professional": true,
          "itemized": { "medical_paid": "5000", "charitable": "2000" }
        }"#,
    );
    // real_estate_professional makes the rental non-passive, so the full loss
    // flows to AGI (this regression is about negative-AGI floors, not the § 469
    // passive limit — which is exercised in the passive_loss tests).
    let e = compute(&p, &s, "2026-01-01");
    assert_eq!(e.agi, dollars(-40_000));
    let it = &e.deduction.itemized;
    assert_eq!(it.medical_floor, Amount::ZERO);
    assert_eq!(it.charitable_floor, Amount::ZERO);
    // Never more deductible than was paid.
    assert_eq!(it.medical_deductible, dollars(5_000));
    assert_eq!(it.charitable_deductible, dollars(2_000));
    assert_eq!(e.tax.taxable_income, Amount::ZERO);
}

#[test]
fn student_loan_interest_full_below_the_phaseout() {
    // Forced pending (TY2026's bands are confirmed) to pin the caveat rule.
    let mut p = params();
    p.student_loan_interest.confidence = crate::estimate::params::Confidence::Pending;
    let s = scenario(
        r#"{
          "schema": "estimate-scenario/v1",
          "filing_status": "mfj",
          "wages": "120000",
          "student_loan_interest_paid": "3000"
        }"#,
    );
    let e = compute(&p, &s, "2026-01-01");
    let sli = &e.adjustments.student_loan_interest;
    // $3,000 paid → capped at the $2,500 max; MAGI $120k is below the $175k
    // start, so the full capped amount is deductible.
    assert_eq!(sli.capped, dollars(2_500));
    assert_eq!(sli.deductible, dollars(2_500));
    assert_eq!(e.adjustments.total, dollars(2_500));
    assert_eq!(e.gross_income, dollars(120_000));
    assert_eq!(e.agi, dollars(117_500));
    // The pending-param caveat surfaces only because the deduction is in play.
    assert!(e
        .warnings
        .iter()
        .any(|w| w.code == "pending_param:student_loan_interest"));
}

#[test]
fn student_loan_interest_prorated_inside_the_phaseout() {
    let p = params();
    let s = scenario(
        r#"{
          "schema": "estimate-scenario/v1",
          "filing_status": "mfj",
          "wages": "190000",
          "student_loan_interest_paid": "2000"
        }"#,
    );
    let e = compute(&p, &s, "2026-01-01");
    // MAGI $190k sits halfway through the $175k–$205k band (Rev. Proc.
    // 2025-32 § 4.29) → 50% of the $2,000 capped amount = $1,000.
    assert_eq!(
        e.adjustments.student_loan_interest.deductible,
        dollars(1_000)
    );
    assert_eq!(e.agi, dollars(189_000));
}

#[test]
fn student_loan_interest_zero_above_the_phaseout() {
    let p = params();
    let s = scenario(
        r#"{
          "schema": "estimate-scenario/v1",
          "filing_status": "mfj",
          "wages": "250000",
          "student_loan_interest_paid": "2000"
        }"#,
    );
    let e = compute(&p, &s, "2026-01-01");
    // MAGI $250k is above the $205k end → fully phased out, AGI unchanged.
    assert_eq!(e.adjustments.student_loan_interest.deductible, Amount::ZERO);
    assert_eq!(e.agi, dollars(250_000));
    // The claimed-but-zeroed deduction is named, not silent.
    assert!(
        codes(&e).contains(&"student_loan_interest_phased_out"),
        "{:?}",
        codes(&e)
    );
}

#[test]
fn student_loan_interest_is_barred_for_mfs() {
    // Forced pending, so the "must NOT fire" below is a real check.
    let mut p = params();
    p.student_loan_interest.confidence = crate::estimate::params::Confidence::Pending;
    let s = scenario(
        r#"{
          "schema": "estimate-scenario/v1",
          "filing_status": "mfs",
          "wages": "80000",
          "student_loan_interest_paid": "2000"
        }"#,
    );
    let e = compute(&p, &s, "2026-01-01");
    // MFS cannot claim it (§ 221(e)(2)), even at a low MAGI.
    assert!(e.adjustments.student_loan_interest.barred_mfs);
    assert_eq!(e.adjustments.student_loan_interest.deductible, Amount::ZERO);
    assert_eq!(e.agi, dollars(80_000));
    // The pending-endpoint caveat must NOT fire — the endpoints provably could
    // not have moved a number that is barred to zero regardless.
    assert!(
        !codes(&e).contains(&"pending_param:student_loan_interest"),
        "{:?}",
        codes(&e)
    );
    // But the bar is named — a claimed deduction producing nothing isn't silent.
    assert!(
        codes(&e).contains(&"student_loan_interest_barred"),
        "{:?}",
        codes(&e)
    );
}

#[test]
fn filing_split_joint_return_sums_the_two_spouses() {
    let p = params();
    let s = scenario(
        r#"{
          "schema": "estimate-scenario/v1",
          "filing_status": "mfj",
          "filing_split": {
            "spouse_a": { "wages": "60000", "interest": "1000" },
            "spouse_b": { "wages": "140000", "interest": "2000" }
          }
        }"#,
    );
    let (mfj, a, b) = split_estimates(&p, s.filing_split.as_ref().unwrap(), "2026-01-01");
    // The joint AGI is the two spouses summed; each MFS return is one side.
    assert_eq!(mfj.agi, dollars(203_000)); // 60k+1k + 140k+2k
    assert_eq!(a.agi, dollars(61_000));
    assert_eq!(b.agi, dollars(142_000));
    assert_eq!(mfj.filing_status, FilingStatus::Mfj);
    assert_eq!(a.filing_status, FilingStatus::Mfs);
    assert_eq!(b.filing_status, FilingStatus::Mfs);
}

#[test]
fn mfs_lets_the_low_income_spouse_clear_more_of_the_medical_floor() {
    let p = params();
    let s = scenario(
        r#"{
          "schema": "estimate-scenario/v1",
          "filing_status": "mfj",
          "filing_split": {
            "spouse_a": { "wages": "40000", "itemized": { "medical_paid": "25000" } },
            "spouse_b": { "wages": "200000" }
          }
        }"#,
    );
    let (mfj, a, _) = split_estimates(&p, s.filing_split.as_ref().unwrap(), "2026-01-01");
    // Joint: the 7.5% floor is 7.5% × $240k = $18k, so only $7k of the $25k
    // medical deducts. Spouse A alone: floor 7.5% × $40k = $3k, so $22k deducts
    // — the medical-bunching case that can favor filing separately.
    assert_eq!(mfj.deduction.itemized.medical_deductible, dollars(7_000));
    assert_eq!(a.deduction.itemized.medical_deductible, dollars(22_000));
}

/// The verdict lives in the engine (`SplitComparison`), so each branch is
/// tested here rather than only through the one MFJ-cheaper case the CLI
/// surface exercises. Medical bunching by a modest-income spouse tips the
/// comparison to MFS.
///
/// ```text
/// MFJ   : wages 80,000; medical 30,000; floor 7.5% x 80k = 6,000 -> deduct 24,000
///         standard 32,200 > 24,000 -> standard; taxable 47,800
///         tax = 10% x 24,800 + 12% x 23,000 = 2,480 + 2,760 = 5,240
/// MFS-A : wages 40,000; medical 30,000; floor 7.5% x 40k = 3,000 -> deduct 27,000
///         27,000 > 16,100 standard -> itemize; taxable 13,000
///         tax = 10% x 12,400 + 12% x 600 = 1,240 + 72 = 1,312
/// MFS-B : wages 40,000; standard 16,100; taxable 23,900
///         tax = 10% x 12,400 + 12% x 11,500 = 1,240 + 1,380 = 2,620
/// MFS combined = 3,932; MFJ = 5,240; MFS cheaper by 1,308
/// ```
#[test]
fn split_comparison_calls_mfs_when_medical_bunching_wins() {
    let p = params();
    let s = scenario(
        r#"{
          "schema": "estimate-scenario/v1",
          "filing_status": "mfj",
          "filing_split": {
            "spouse_a": { "wages": "40000", "itemized": { "medical_paid": "30000" } },
            "spouse_b": { "wages": "40000" }
          }
        }"#,
    );
    let (mfj, a, b) = split_estimates(&p, s.filing_split.as_ref().unwrap(), "2026-01-01");
    assert_eq!(mfj.total_liability, dollars(5_240));
    assert_eq!(a.total_liability, dollars(1_312));
    assert_eq!(b.total_liability, dollars(2_620));

    let cmp = SplitComparison::of(&mfj, &a, &b);
    assert_eq!(cmp.mfs_combined, dollars(3_932));
    assert_eq!(cmp.delta, dollars(-1_308)); // MFS combined minus MFJ, negative
    assert!(cmp.delta.is_negative());
    assert_eq!(cmp.cheaper, Cheaper::Mfs);
}

/// Two identical wage-only spouses: the MFS brackets and standard deduction are
/// exactly half the MFJ ones, so filing separately and jointly cost the same to
/// the cent and the verdict is `"equal"`.
///
/// ```text
/// each spouse: wages 20,000; standard 16,100; taxable 3,900; tax 10% = 390
/// MFS combined = 780
/// MFJ         : wages 40,000; standard 32,200; taxable 7,800; tax 10% = 780
/// ```
#[test]
fn split_comparison_calls_equal_when_the_two_sides_tie() {
    let p = params();
    let s = scenario(
        r#"{
          "schema": "estimate-scenario/v1",
          "filing_status": "mfj",
          "filing_split": {
            "spouse_a": { "wages": "20000" },
            "spouse_b": { "wages": "20000" }
          }
        }"#,
    );
    let (mfj, a, b) = split_estimates(&p, s.filing_split.as_ref().unwrap(), "2026-01-01");
    assert_eq!(mfj.total_liability, dollars(780));

    let cmp = SplitComparison::of(&mfj, &a, &b);
    assert_eq!(cmp.mfs_combined, dollars(780));
    assert!(cmp.delta.is_zero());
    assert_eq!(cmp.cheaper, Cheaper::Equal);
}

/// `SplitComparison::divergences` compares a scenario's top-level figures
/// (computed as a joint return) against the `filing_split` sum, and lists only
/// the joint figures that actually differ — so offsetting input differences
/// that net to the same return do NOT trip it, but a genuine mismatch does.
#[test]
fn split_divergences_fire_on_a_real_mismatch_but_not_when_returns_tie() {
    let p = params();
    let split = scenario(
        r#"{
          "schema": "estimate-scenario/v1",
          "filing_status": "mfj",
          "filing_split": {
            "spouse_a": { "wages": "40000" },
            "spouse_b": { "wages": "200000" }
          }
        }"#,
    );
    let (split_mfj, ..) = split_estimates(&p, split.filing_split.as_ref().unwrap(), "2026-01-01");

    // Top-level figures that SUM to the split (240k wages) — offsetting medical
    // below the 7.5% floor nets to the same joint return, so no divergence.
    let agree = scenario(
        r#"{
          "schema": "estimate-scenario/v1",
          "filing_status": "mfj",
          "wages": "240000",
          "itemized": { "medical_paid": "1000" }
        }"#,
    );
    let agree_mfj = compute(&p, &agree, "2026-01-01");
    assert!(divergences(&agree_mfj, &split_mfj).is_empty());

    // Top-level wages that disagree with the split sum → real mismatch.
    let disagree = scenario(
        r#"{
          "schema": "estimate-scenario/v1",
          "filing_status": "mfj",
          "wages": "300000"
        }"#,
    );
    let disagree_mfj = compute(&p, &disagree, "2026-01-01");
    let differ = divergences(&disagree_mfj, &split_mfj);
    assert!(differ.contains(&DivergentFigure::Agi), "{differ:?}");
    assert!(differ.contains(&DivergentFigure::TotalTax), "{differ:?}");
}

/// Schedule E income is taken at face value, and the three things that could
/// change it (QBI, passive-loss ordering, whether it is § 1411 investment
/// income at all) are named in one warning.
#[test]
fn schedule_e_raises_the_qbi_pal_and_1411_caveat() {
    let p = params();
    let s = scenario(
        r#"{
          "schema": "estimate-scenario/v1",
          "filing_status": "mfj",
          "wages": "260000",
          "schedule_e_net": "40000"
        }"#,
    );
    let e = compute(&p, &s, "2026-01-01");
    assert_eq!(e.agi, dollars(300_000));
    // NII is the Schedule E net; MAGI over 250,000 is 50,000, so the base is
    // the smaller of the two: 40,000 x 3.8% = 1,520.
    assert_eq!(e.niit.base, dollars(40_000));
    assert_eq!(e.niit.liability, dollars(1_520));
    assert!(codes(&e).contains(&"qbi_pal_1411"));
}

#[test]
fn a_worksheet_netting_the_same_schedule_e_is_downstream_identical() {
    // The feature's central claim, end to end: a modeled rental whose worksheet
    // nets to +40,000 must produce the SAME AGI, NIIT, DTO Schedule E net, and
    // caveat as the flat `schedule_e_net: 40000` in the test above.
    let p = params();
    let s = scenario(
        r#"{
          "schema": "estimate-scenario/v1",
          "filing_status": "mfj",
          "wages": "260000",
          "schedule_e": [
            { "property": "R", "rents": "60000", "mortgage_interest": "12000",
              "property_tax": "8000" }
          ]
        }"#,
    );
    let e = compute(&p, &s, "2026-01-01");
    assert_eq!(e.agi, dollars(300_000));
    assert_eq!(e.niit.base, dollars(40_000));
    assert_eq!(e.niit.liability, dollars(1_520));
    assert_eq!(e.schedule_e_net, dollars(40_000)); // rents − expenses, on the DTO
    assert!(codes(&e).contains(&"qbi_pal_1411"));
}

#[test]
fn owner_paid_adders_flow_through_the_engine_as_expenses() {
    // The same +40,000 worksheet, with 600 of owner-paid repairs and 400 of
    // owner-paid HOA dues beside the ledger lines: the property nets 1,000
    // less, and that lower net is what reaches AGI and the NII base — the
    // adders are real Schedule E expenses, summed by the engine, not a
    // display-only annotation.
    let p = params();
    let s = scenario(
        r#"{
          "schema": "estimate-scenario/v1",
          "filing_status": "mfj",
          "wages": "260000",
          "schedule_e": [
            { "property": "R", "rents": "60000", "mortgage_interest": "12000",
              "property_tax": "8000", "repairs": "820.20",
              "owner_paid": { "repairs": "600", "hoa": "400" } }
          ]
        }"#,
    );
    let e = compute(&p, &s, "2026-01-01");
    assert_eq!(e.schedule_e_net, Amount::from_cents(3_817_980));
    assert_eq!(e.agi, dollars(260_000) + Amount::from_cents(3_817_980));
    assert_eq!(e.niit.base, Amount::from_cents(3_817_980));
    // The worksheet itself rides on the estimate so surfaces can show the
    // split (ledger 820.20 + 600.00 owner-paid) without re-reading the file.
    assert_eq!(e.schedule_e.len(), 1);
    assert_eq!(e.schedule_e[0].repairs, Amount::from_cents(82_020));
    assert_eq!(e.schedule_e[0].owner_paid.repairs, dollars(600));
    assert_eq!(e.schedule_e[0].net(), e.schedule_e_net);
}

#[test]
fn a_break_even_rental_worksheet_still_raises_the_schedule_e_caveat() {
    // Regression guard: a modeled rental that nets to ZERO must NOT suppress the
    // caveat — PAL / §199A / §1411 still apply to a break-even leveraged rental.
    // The warning triggers on Schedule E *presence*, not the sign of its net.
    let p = params();
    let s = scenario(
        r#"{
          "schema": "estimate-scenario/v1",
          "filing_status": "mfj",
          "wages": "260000",
          "schedule_e": [
            { "property": "R", "rents": "24000", "mortgage_interest": "18000",
              "property_tax": "6000" }
          ]
        }"#,
    );
    let e = compute(&p, &s, "2026-01-01");
    assert_eq!(e.schedule_e_net, dollars(0));
    assert!(
        codes(&e).contains(&"qbi_pal_1411"),
        "presence, not sign, must trigger the Schedule E caveat"
    );
}

fn loss_scenario(wages: &str, schedule_e_net: &str) -> Scenario {
    scenario(&format!(
        r#"{{ "schema": "estimate-scenario/v1", "filing_status": "mfj",
              "wages": "{wages}", "schedule_e_net": "{schedule_e_net}" }}"#
    ))
}

#[test]
fn a_high_magi_rental_loss_is_suspended_not_deducted() {
    // A high-income case: MAGI ($260k) is past the $150k phaseout end, so the $25k
    // allowance is $0 and the entire rental loss is suspended — it does NOT reduce
    // AGI, which stays at wages. The loss banks as a carryforward.
    let e = compute(&params(), &loss_scenario("260000", "-20000"), "2026-01-01");
    assert_eq!(e.passive.special_allowance, Amount::ZERO);
    assert_eq!(e.passive.allowed, Amount::ZERO);
    assert_eq!(e.passive.suspended_carryforward, dollars(20_000));
    assert_eq!(e.agi, dollars(260_000)); // the loss did not touch AGI
    assert!(codes(&e).contains(&"passive_loss_suspended"));
}

#[test]
fn a_low_magi_rental_loss_is_fully_allowed_by_the_25k_special_allowance() {
    // MAGI ($50k) is below the $100k phaseout start → full $25k allowance, and the
    // $20k loss is under it, so it flows entirely into AGI. Nothing suspends.
    let e = compute(&params(), &loss_scenario("50000", "-20000"), "2026-01-01");
    assert_eq!(e.passive.special_allowance, dollars(25_000));
    assert_eq!(e.passive.allowed, dollars(-20_000));
    assert_eq!(e.passive.suspended_carryforward, Amount::ZERO);
    assert_eq!(e.agi, dollars(30_000)); // 50k wages − 20k allowed loss
    assert!(!codes(&e).contains(&"passive_loss_suspended"));
}

#[test]
fn the_special_allowance_phases_out_at_50pct_of_magi_over_100k() {
    // MAGI $120k → $20k over the $100k start → allowance = 25k − 50%×20k = $15k.
    // A $30k loss is allowed only to $15k; the other $15k suspends.
    let e = compute(&params(), &loss_scenario("120000", "-30000"), "2026-01-01");
    assert_eq!(e.passive.special_allowance, dollars(15_000));
    assert_eq!(e.passive.allowed, dollars(-15_000));
    assert_eq!(e.passive.suspended_carryforward, dollars(15_000));
    assert_eq!(e.agi, dollars(105_000)); // 120k − 15k allowed
    assert!(codes(&e).contains(&"passive_loss_suspended"));
}

#[test]
fn real_estate_professional_deducts_the_full_rental_loss() {
    // The election makes the activity non-passive: the full loss reduces AGI at
    // any MAGI, and nothing suspends.
    let s = scenario(
        r#"{ "schema": "estimate-scenario/v1", "filing_status": "mfj",
              "wages": "260000", "schedule_e_net": "-20000",
              "real_estate_professional": true }"#,
    );
    let e = compute(&params(), &s, "2026-01-01");
    assert!(e.passive.non_passive);
    assert_eq!(e.passive.allowed, dollars(-20_000));
    assert_eq!(e.passive.suspended_carryforward, Amount::ZERO);
    assert_eq!(e.agi, dollars(240_000));
    assert!(!codes(&e).contains(&"passive_loss_suspended"));
}

#[test]
fn a_prior_suspended_loss_releases_against_current_passive_income() {
    // $12k of rental income, $30k of prior suspended loss: the income releases
    // $12k of the carryforward (net AGI impact zero), and $18k stays suspended.
    let s = scenario(
        r#"{ "schema": "estimate-scenario/v1", "filing_status": "mfj",
              "wages": "260000", "schedule_e_net": "12000",
              "passive_loss_carryforward": "30000" }"#,
    );
    let e = compute(&params(), &s, "2026-01-01");
    assert_eq!(e.passive.prior_suspended, dollars(30_000));
    assert_eq!(e.passive.allowed, Amount::ZERO); // income fully offset by released loss
    assert_eq!(e.passive.suspended_carryforward, dollars(18_000));
    assert_eq!(e.agi, dollars(260_000));
}

#[test]
fn a_real_estate_professional_with_a_prior_balance_reports_it_coherently() {
    // REP + a $30k opening suspended balance + a current $20k loss: the current
    // loss is fully allowed (non-passive), and the prior balance carries THROUGH
    // unchanged (v0 does not release it). Opening == closing, and the misleading
    // "set real_estate_professional / allowed via allowance" warning does NOT fire.
    let s = scenario(
        r#"{ "schema": "estimate-scenario/v1", "filing_status": "mfj",
              "wages": "260000", "schedule_e_net": "-20000",
              "real_estate_professional": true, "passive_loss_carryforward": "30000" }"#,
    );
    let e = compute(&params(), &s, "2026-01-01");
    assert!(e.passive.non_passive);
    assert_eq!(e.passive.allowed, dollars(-20_000)); // full loss deducts
    assert_eq!(e.passive.prior_suspended, dollars(30_000));
    assert_eq!(e.passive.suspended_carryforward, dollars(30_000)); // carries through
    assert_eq!(e.agi, dollars(240_000));
    assert!(!codes(&e).contains(&"passive_loss_suspended"));
}

#[test]
fn a_mfs_passive_rental_loss_flags_the_lived_apart_allowance_ambiguity() {
    // MFS gets the halved $12,500 allowance only if the spouses lived apart all
    // year — the scenario cannot say, so any MFS passive loss raises the caveat.
    // Wages $40k keep MAGI below the $50k MFS phaseout start → full $12,500.
    let s = scenario(
        r#"{ "schema": "estimate-scenario/v1", "filing_status": "mfs",
              "wages": "40000", "schedule_e_net": "-20000" }"#,
    );
    let e = compute(&params(), &s, "2026-01-01");
    assert_eq!(e.passive.special_allowance, dollars(12_500));
    assert!(codes(&e).contains(&"mfs_passive_allowance"));
}

#[test]
fn disposing_of_the_rental_releases_every_suspended_loss_in_full() {
    // §469(g): a fully-taxable sale lifts the passive limit even at high MAGI where
    // the loss would otherwise suspend. This year's $5k operating loss AND the $30k
    // of prior suspended loss both deduct in full — $35k off AGI — nothing carries.
    let s = scenario(
        r#"{ "schema": "estimate-scenario/v1", "filing_status": "mfj",
              "wages": "260000", "schedule_e_net": "-5000",
              "passive_loss_carryforward": "30000", "rental_disposed": true }"#,
    );
    let e = compute(&params(), &s, "2026-01-01");
    assert!(e.passive.disposed);
    assert_eq!(e.passive.allowed, dollars(-35_000)); // current + released prior
    assert_eq!(e.passive.suspended_carryforward, Amount::ZERO);
    assert_eq!(e.agi, dollars(225_000)); // 260k − 35k released
    assert!(codes(&e).contains(&"passive_loss_released_on_disposition"));
    assert!(!codes(&e).contains(&"passive_loss_suspended"));
}

#[test]
fn on_disposition_the_released_loss_offsets_the_sale_gain() {
    // The "how it looks if I sell it" picture: enter the sale gain in long_term_gains;
    // the $30k of freed suspended loss offsets it, so only the net lands in AGI.
    // 260k wages + 50k LT gain − 30k released loss = 280k.
    let s = scenario(
        r#"{ "schema": "estimate-scenario/v1", "filing_status": "mfj",
              "wages": "260000", "long_term_gains": "50000",
              "passive_loss_carryforward": "30000", "rental_disposed": true }"#,
    );
    let e = compute(&params(), &s, "2026-01-01");
    assert_eq!(e.passive.allowed, dollars(-30_000));
    assert_eq!(e.capital.preferential_component, dollars(50_000));
    assert_eq!(e.agi, dollars(280_000));
}

#[test]
fn a_structured_sale_computes_the_gain_and_quantifies_the_1250_slice() {
    // The legacy v0 shape still loads: $400k price − $300k adjusted basis =
    // $100k § 1001 gain, folded into the long-term class. Of it, the $60k of
    // depreciation taken is unrecaptured § 1250 (quantified, warned). The $30k
    // freed suspended loss offsets: 260k wages + 100k gain − 30k = 330k AGI.
    let s = scenario(
        r#"{ "schema": "estimate-scenario/v1", "filing_status": "mfj",
              "wages": "260000", "passive_loss_carryforward": "30000",
              "rental_disposed": true,
              "rental_sale": { "sale_price": "400000", "adjusted_basis": "300000",
                               "accumulated_depreciation": "60000" } }"#,
    );
    let e = compute(&params(), &s, "2026-01-01");
    let sale = e.rental_sale.clone().expect("outcome present");
    assert_eq!(sale.zone, SaleZone::Gain);
    assert_eq!(sale.amount_realized, dollars(400_000));
    // adjusted 300k = cost 360k − 60k depreciation: the gain basis is the same
    // figure read back, so the v0 file computes the v0 gain.
    assert_eq!(sale.gain_basis, dollars(300_000));
    assert_eq!(sale.loss_basis, dollars(300_000));
    assert_eq!(sale.gain, dollars(100_000));
    assert_eq!(sale.loss_1231, Amount::ZERO);
    assert_eq!(sale.unrecaptured_1250, dollars(60_000));
    assert!(sale.included);
    assert!(sale.releases_passive_losses);
    assert!(sale.depreciation.is_none()); // no close_date, no worksheet
    assert_eq!(e.capital.long_term_gains, dollars(100_000)); // folded in
    assert_eq!(e.capital.preferential_component, dollars(100_000));
    assert_eq!(e.section_1231_loss, Amount::ZERO);
    assert_eq!(e.agi, dollars(330_000));
    assert!(codes(&e).contains(&"rental_sale_1250"));
    assert!(!codes(&e).contains(&"rental_sale_1231_loss"));

    // The § 1250 slice (Schedule D Tax Worksheet), hand-computed:
    //   taxable = 330,000 − 32,200 std = 297,800; preferential 100,000 →
    //   ordinary 197,800. Ordinary tax: 10%×24,800 + 12%×76,000 + 22%×97,000
    //   = 2,480 + 9,120 + 21,340 = 32,940.
    //   The $60k slice stacks on ordinary income: 197,800 → 257,800, all of
    //   it below the $403,550 top of the 24% bracket (line 19), so it is
    //   taxed at ORDINARY rates, not 25%: 22% × (211,400 − 197,800 = 13,600)
    //   + 24% × 46,400 = 2,992 + 11,136 = 14,128 (flat 25% would be 15,000).
    //   The remaining $40k adjusted gain stacks ABOVE ordinary + 1250
    //   (base 257,800, above the $98,900 0% top, below the $613,700 15% top)
    //   → 15% × 40,000 = 6,000.
    //   Before credits: 32,940 + 14,128 + 6,000 = 53,068 (all-ordinary on
    //   297,800 would be 56,668, so the stacked figure stands).
    assert_eq!(e.tax.unrecaptured_1250, dollars(60_000));
    assert_eq!(e.tax.unrecaptured_1250_at_ordinary, dollars(60_000));
    assert_eq!(e.tax.unrecaptured_1250_at_25, Amount::ZERO);
    assert_eq!(e.tax.unrecaptured_1250_tax, dollars(14_128));
    assert_eq!(e.tax.preferential_tax, dollars(6_000));
    assert_eq!(e.tax.ordinary_tax, dollars(32_940));
    assert_eq!(e.tax.before_credits, dollars(53_068));
    assert!(!e.tax.worksheet_cap_applied);
    // Form 4797: the whole gain nets to long-term — no other § 1231 item,
    // no lookback.
    assert_eq!(e.section_1231.net, dollars(100_000));
    assert_eq!(e.section_1231.long_term, dollars(100_000));
    assert_eq!(e.section_1231.ordinary, Amount::ZERO);
    assert_eq!(e.section_1231.unrecaptured_1250, dollars(60_000));
    assert!(e.section_1231.losses_to_next_year.is_empty());
    // The disposition warning no longer instructs hand-entry of the gain, and
    // names the released amount (the $30k carried in; no current-year loss).
    let disposition = e
        .warnings
        .iter()
        .find(|w| w.code == "passive_loss_released_on_disposition")
        .unwrap();
    assert!(disposition.message.contains("computed from `rental_sale`"));
    assert_eq!(e.passive.released, dollars(30_000));
}

/// The converted-residence fixture the three-zone tests share: cost $360k,
/// FMV at conversion $330k, $40k depreciation taken, $20k selling costs.
/// Gain basis 320k; loss basis min(360k, 330k) − 40k = 290k.
fn dual_basis_sale(sale_price: &str, extra: &str) -> Scenario {
    scenario(&format!(
        r#"{{ "schema": "estimate-scenario/v1", "filing_status": "mfj",
              "wages": "260000", "rental_disposed": true,
              "rental_sale": {{ "sale_price": "{sale_price}", "selling_costs": "20000",
                               "cost_basis": "360000", "fmv_at_conversion": "330000",
                               "accumulated_depreciation": "40000"{extra} }} }}"#
    ))
}

#[test]
fn a_sale_above_the_gain_basis_is_a_gain_measured_from_cost() {
    // $400k − $20k costs = $380k realized > $320k gain basis → $60k gain, of
    // which the $40k depreciation is the § 1250 slice. AGI 260k + 60k.
    let e = compute(&params(), &dual_basis_sale("400000", ""), "2026-01-01");
    let sale = e.rental_sale.clone().unwrap();
    assert_eq!(sale.zone, SaleZone::Gain);
    assert_eq!(sale.amount_realized, dollars(380_000));
    assert_eq!(sale.gain_basis, dollars(320_000));
    assert_eq!(sale.loss_basis, dollars(290_000));
    assert!(sale.fmv_used);
    assert_eq!(sale.gain, dollars(60_000));
    assert_eq!(sale.unrecaptured_1250, dollars(40_000));
    assert_eq!(e.agi, dollars(320_000));
    assert!(codes(&e).contains(&"rental_sale_1250"));
    assert!(!codes(&e).contains(&"rental_sale_fmv_absent"));
}

#[test]
fn a_sale_below_the_loss_basis_is_an_ordinary_1231_loss() {
    // $300k − $20k = $280k realized < $290k loss basis → a $10k § 1231 loss:
    // ORDINARY, so AGI falls by it (260k → 250k) and it is NOT a capital loss
    // (the capital netting sees nothing). The § 1411 base falls by it too:
    // $30k interest − $10k = $20k NII.
    let mut s = dual_basis_sale("300000", "");
    s.figures.interest = dollars(30_000);
    let e = compute(&params(), &s, "2026-01-01");
    let sale = e.rental_sale.clone().unwrap();
    assert_eq!(sale.zone, SaleZone::Loss);
    assert_eq!(sale.amount_realized, dollars(280_000));
    assert_eq!(sale.loss_1231, dollars(10_000));
    assert_eq!(sale.gain, Amount::ZERO);
    assert_eq!(sale.unrecaptured_1250, Amount::ZERO);
    assert!(sale.included);
    assert_eq!(e.section_1231_loss, dollars(10_000));
    assert_eq!(e.capital.net_total, Amount::ZERO);
    assert_eq!(e.capital.deductible_loss, Amount::ZERO);
    assert_eq!(e.gross_income, dollars(280_000)); // 260k + 30k − 10k
    assert_eq!(e.agi, dollars(280_000));
    assert_eq!(e.niit.net_investment_income, dollars(20_000));
    assert_eq!(e.tax.unrecaptured_1250_tax, Amount::ZERO);
    assert!(codes(&e).contains(&"rental_sale_1231_loss"));
    assert!(!codes(&e).contains(&"rental_sale_1250"));
    let loss = e
        .warnings
        .iter()
        .find(|w| w.code == "rental_sale_1231_loss")
        .unwrap();
    assert!(loss.message.contains("ORDINARY"), "{}", loss.message);
    assert!(loss.message.contains("$10000.00"), "{}", loss.message);
}

#[test]
fn a_sale_between_the_two_bases_is_neither_gain_nor_loss() {
    // $320k − $20k = $300k realized: above the $290k loss basis, below the
    // $320k gain basis → nothing recognized, figures untouched, the note
    // names both bases.
    let e = compute(&params(), &dual_basis_sale("320000", ""), "2026-01-01");
    let sale = e.rental_sale.clone().unwrap();
    assert_eq!(sale.zone, SaleZone::Neither);
    assert!(!sale.included);
    assert_eq!(sale.gain, Amount::ZERO);
    assert_eq!(sale.loss_1231, Amount::ZERO);
    assert_eq!(e.section_1231_loss, Amount::ZERO);
    assert_eq!(e.capital.long_term_gains, Amount::ZERO);
    assert_eq!(e.agi, dollars(260_000));
    let note = e
        .warnings
        .iter()
        .find(|w| w.code == "rental_sale_no_gain_no_loss")
        .expect("neither-zone note");
    assert!(note.message.contains("$290000.00"), "{}", note.message);
    assert!(note.message.contains("$320000.00"), "{}", note.message);
    // Still a fully-taxable disposition: the release applies.
    assert!(sale.releases_passive_losses);
    assert!(e.passive.disposed);
}

#[test]
fn without_an_fmv_at_conversion_the_loss_basis_is_cost() {
    // No FMV → one basis: 360k − 40k = 320k for both. $280k realized is a
    // $40k loss (not $10k), and the engine says the dual basis is unmodeled.
    let s = scenario(
        r#"{ "schema": "estimate-scenario/v1", "filing_status": "mfj",
              "wages": "260000", "rental_disposed": true,
              "rental_sale": { "sale_price": "300000", "selling_costs": "20000",
                               "cost_basis": "360000",
                               "accumulated_depreciation": "40000" } }"#,
    );
    let e = compute(&params(), &s, "2026-01-01");
    let sale = e.rental_sale.clone().unwrap();
    assert!(!sale.fmv_used);
    assert_eq!(sale.loss_basis, dollars(320_000));
    assert_eq!(sale.gain_basis, dollars(320_000));
    assert_eq!(sale.zone, SaleZone::Loss);
    assert_eq!(sale.loss_1231, dollars(40_000));
    assert_eq!(e.agi, dollars(220_000));
    assert!(codes(&e).contains(&"rental_sale_fmv_absent"));
}

#[test]
fn a_fully_taxable_sale_releases_the_carryforward_and_the_sale_years_own_loss() {
    // § 469(g) alongside a loss-zone sale: the $30k carried in AND this year's
    // $5k operating loss go non-passive ($35k released), plus the $10k § 1231
    // loss: 260k − 35k − 10k = 215k AGI. Nothing carries.
    let mut s = dual_basis_sale("300000", "");
    s.figures.schedule_e_net = dollars(-5_000);
    s.figures.passive_loss_carryforward = dollars(30_000);
    let e = compute(&params(), &s, "2026-01-01");
    assert!(e.passive.disposed);
    assert_eq!(e.passive.released, dollars(35_000));
    assert_eq!(e.passive.allowed, dollars(-35_000));
    assert_eq!(e.passive.suspended_carryforward, Amount::ZERO);
    assert_eq!(e.section_1231_loss, dollars(10_000));
    assert_eq!(e.agi, dollars(215_000));
    assert!(codes(&e).contains(&"passive_loss_released_on_disposition"));
    assert!(!codes(&e).contains(&"passive_loss_suspended"));
    let released = e
        .warnings
        .iter()
        .find(|w| w.code == "passive_loss_released_on_disposition")
        .unwrap();
    assert!(
        released.message.contains("$35000.00"),
        "{}",
        released.message
    );
}

#[test]
fn a_related_party_loss_sale_releases_nothing_and_its_loss_is_disallowed() {
    // Same figures, buyer is a related party. § 469(g)(1)(B): the sale is
    // disposed of but the losses are NOT freed — at 260k MAGI the allowance
    // is $0, so the $5k current loss AND the $30k carried in stay suspended
    // ($35k carries). § 267(a)(1): the $10k loss on the sale itself is
    // disallowed — nothing deducted, nothing netted on Form 4797, no
    // lookback entry. AGI stays at the 260k wages.
    let mut s = dual_basis_sale("300000", r#", "related_party": true"#);
    s.figures.schedule_e_net = dollars(-5_000);
    s.figures.passive_loss_carryforward = dollars(30_000);
    let e = compute(&params(), &s, "2026-01-01");
    let sale = e.rental_sale.clone().unwrap();
    assert_eq!(sale.zone, SaleZone::Loss);
    assert!(!sale.releases_passive_losses);
    assert_eq!(sale.loss_1231, Amount::ZERO);
    assert_eq!(sale.disallowed_loss_267, dollars(10_000));
    assert!(!sale.included);
    assert!(!e.passive.disposed);
    assert_eq!(e.passive.released, Amount::ZERO);
    assert_eq!(e.passive.allowed, Amount::ZERO);
    assert_eq!(e.passive.suspended_carryforward, dollars(35_000));
    assert_eq!(e.section_1231_loss, Amount::ZERO);
    assert_eq!(e.section_1231.net, Amount::ZERO);
    assert!(e.section_1231.losses_to_next_year.is_empty());
    assert_eq!(e.agi, dollars(260_000));
    assert!(codes(&e).contains(&"rental_sale_related_party"));
    assert!(codes(&e).contains(&"rental_sale_267_disallowed"));
    assert!(!codes(&e).contains(&"rental_sale_1231_loss"));
    assert!(!codes(&e).contains(&"section_1231_loss_opens_lookback"));
    assert!(codes(&e).contains(&"passive_loss_suspended"));
    assert!(!codes(&e).contains(&"passive_loss_released_on_disposition"));
    let disallowed = e
        .warnings
        .iter()
        .find(|w| w.code == "rental_sale_267_disallowed")
        .unwrap();
    assert!(
        disallowed.message.contains("$10000.00"),
        "{}",
        disallowed.message
    );
}

#[test]
fn a_related_party_gain_sale_is_still_recognized() {
    // § 267(a)(1) disallows only a LOSS: the $60k gain on a sale to a
    // relative is taxed like any other (AGI 260k + 60k), while § 469(g)
    // still withholds the release.
    let e = compute(
        &params(),
        &dual_basis_sale("400000", r#", "related_party": true"#),
        "2026-01-01",
    );
    let sale = e.rental_sale.clone().unwrap();
    assert_eq!(sale.gain, dollars(60_000));
    assert_eq!(sale.disallowed_loss_267, Amount::ZERO);
    assert!(sale.included);
    assert_eq!(e.section_1231.long_term, dollars(60_000));
    assert_eq!(e.agi, dollars(320_000));
    assert!(!codes(&e).contains(&"rental_sale_267_disallowed"));
}

#[test]
fn another_1231_loss_nets_against_the_sale_gain_on_form_4797() {
    // Form 4797 Part I: the sale's $60k § 1231 gain and a $30k § 1231 loss
    // elsewhere net to a $30k gain — long-term capital, and the unrecaptured
    // § 1250 slice is capped by it (min(40k depreciation, 30k net) = 30k).
    // The $30k loss is never deducted as ordinary. AGI 260k + 30k.
    let mut s = dual_basis_sale("400000", "");
    s.figures.section_1231_other = dollars(-30_000);
    let e = compute(&params(), &s, "2026-01-01");
    let f = &e.section_1231;
    assert_eq!(f.sale_gain, dollars(60_000));
    assert_eq!(f.other, dollars(-30_000));
    assert_eq!(f.net, dollars(30_000));
    assert_eq!(f.long_term, dollars(30_000));
    assert_eq!(f.ordinary, Amount::ZERO);
    assert_eq!(f.unrecaptured_1250, dollars(30_000));
    // The sale's own slice is still reported whole.
    assert_eq!(
        e.rental_sale.as_ref().unwrap().unrecaptured_1250,
        dollars(40_000)
    );
    assert_eq!(e.capital.long_term_gains, dollars(30_000));
    assert_eq!(e.section_1231_loss, Amount::ZERO);
    assert_eq!(e.agi, dollars(290_000));
    assert_eq!(e.tax.unrecaptured_1250, dollars(30_000));
    assert!(codes(&e).contains(&"section_1231_netted"));
}

#[test]
fn another_1231_gain_nets_against_the_sale_loss_and_the_net_loss_opens_a_lookback() {
    // The sale's $10k § 1231 loss and a $4k § 1231 gain elsewhere net to a
    // $6k loss: ORDINARY in full (the $4k gain is never capital), AGI
    // 260k − 6k = 254k. The net loss becomes the 2026 lookback entry a net
    // § 1231 gain in 2027–2031 recaptures.
    let mut s = dual_basis_sale("300000", "");
    s.figures.section_1231_other = dollars(4_000);
    let e = compute(&params(), &s, "2026-01-01");
    let f = &e.section_1231;
    assert_eq!(f.sale_loss, dollars(10_000));
    assert_eq!(f.net, dollars(-6_000));
    assert_eq!(f.ordinary, dollars(-6_000));
    assert_eq!(f.long_term, Amount::ZERO);
    assert_eq!(f.losses_to_next_year, vec![(2026, dollars(6_000))]);
    assert_eq!(
        f.next_year_ledger().get("ty2026").copied(),
        Some(dollars(6_000))
    );
    assert_eq!(e.section_1231_loss, dollars(6_000));
    assert_eq!(e.capital.long_term_gains, Amount::ZERO);
    assert_eq!(e.agi, dollars(254_000));
    assert!(codes(&e).contains(&"section_1231_netted"));
    assert!(codes(&e).contains(&"section_1231_loss_opens_lookback"));
}

#[test]
fn the_lookback_makes_a_net_1231_gain_ordinary_oldest_loss_first() {
    // Tax year 2026 looks back over 2021–2025. The ledger: ty2019 $5k (aged
    // out — ignored), ty2021 $15k, ty2023 $10k, ty2026 $3k (not a prior year
    // — ignored). The $60k net gain recaptures ty2021 then ty2023: $25k is
    // ORDINARY, $35k stays long-term. The recapture comes out of the § 1250
    // slice first (Notice 97-59): 40k − 25k = 15k left at the 1250 rates.
    // AGI 260k + 25k + 35k = 320k either way; NII carries both parts (60k).
    let mut s = dual_basis_sale("400000", "");
    for (year, amount) in [
        ("ty2019", 5_000),
        ("ty2021", 15_000),
        ("ty2023", 10_000),
        ("ty2026", 3_000),
    ] {
        s.figures
            .section_1231_losses
            .insert(year.into(), dollars(amount));
    }
    let e = compute(&params(), &s, "2026-01-01");
    let f = &e.section_1231;
    assert_eq!(f.net, dollars(60_000));
    assert_eq!(
        f.lookback,
        vec![
            LookbackYear {
                year: 2021,
                available: dollars(15_000),
                recaptured: dollars(15_000),
            },
            LookbackYear {
                year: 2023,
                available: dollars(10_000),
                recaptured: dollars(10_000),
            },
        ]
    );
    assert_eq!(f.lookback_total(), dollars(25_000));
    assert_eq!(f.recaptured, dollars(25_000));
    assert_eq!(f.ordinary, dollars(25_000));
    assert_eq!(f.long_term, dollars(35_000));
    assert_eq!(f.unrecaptured_1250, dollars(15_000));
    assert!(f.losses_to_next_year.is_empty());
    assert_eq!(e.capital.long_term_gains, dollars(35_000));
    assert_eq!(e.section_1231_loss, Amount::ZERO);
    assert_eq!(e.gross_income, dollars(320_000));
    assert_eq!(e.niit.net_investment_income, dollars(60_000));
    assert_eq!(e.tax.unrecaptured_1250, dollars(15_000));
    for code in [
        "section_1231_lookback_recaptured",
        "section_1231_lookback_aged_out",
        "section_1231_lookback_not_prior",
    ] {
        assert!(codes(&e).contains(&code), "{code}: {:?}", codes(&e));
    }
    // Schedule 1 line 4 carries the recapture (Form 4797 line 18b).
    let recaptured = e
        .warnings
        .iter()
        .find(|w| w.code == "section_1231_lookback_recaptured")
        .unwrap();
    assert!(
        recaptured.message.contains("ty2021"),
        "{}",
        recaptured.message
    );
}

#[test]
fn an_unused_lookback_remainder_carries_only_while_it_is_in_the_window() {
    // ty2021 $70k absorbs the whole $60k net gain (oldest first), so ty2024's
    // $8k recaptures nothing. Into 2027 (window 2022–2026): ty2021's $10k
    // remainder has aged out; ty2024's $8k carries whole.
    let mut s = dual_basis_sale("400000", "");
    s.figures
        .section_1231_losses
        .insert("ty2021".into(), dollars(70_000));
    s.figures
        .section_1231_losses
        .insert("ty2024".into(), dollars(8_000));
    let e = compute(&params(), &s, "2026-01-01");
    let f = &e.section_1231;
    assert_eq!(f.recaptured, dollars(60_000));
    assert_eq!(f.long_term, Amount::ZERO);
    assert_eq!(f.unrecaptured_1250, Amount::ZERO);
    assert_eq!(f.losses_to_next_year, vec![(2024, dollars(8_000))]);
    assert_eq!(e.capital.long_term_gains, Amount::ZERO);
    assert_eq!(e.agi, dollars(320_000));
    assert_eq!(e.tax.unrecaptured_1250_tax, Amount::ZERO);
}

#[test]
fn the_1250_slice_is_taxed_at_25_only_above_the_24_percent_bracket() {
    // Single, 200k wages, a $100k gain of which $60k is unrecaptured § 1250.
    //   AGI 300,000; taxable 300,000 − 16,100 = 283,900; ordinary 183,900.
    //   Schedule D Tax Worksheet: line 14 = 283,900 − 40,000 = 243,900;
    //   line 19 = min(283,900, 201,775 top of 24%) = 201,775; line 21 =
    //   max(183,900, min(243,900, 201,775)) = 201,775. So 17,875 of the
    //   slice is taxed at 24% (4,290) and the other 42,125 at 25%
    //   (10,531.25): 14,821.25 — flat 25% would charge 15,000.
    //   The $40k rest: 0% band full (49,450 < 243,900); 15% room above line
    //   21 = 283,900 − 201,775 = 82,125 ≥ 40,000 → 15% × 40,000 = 6,000.
    //   Ordinary tax on 183,900: 1,240 + 4,560 + 12,166 + 18,768 = 36,734.
    //   Before credits 36,734 + 14,821.25 + 6,000 = 57,555.25 (all-ordinary
    //   on 283,900 is 68,134.25).
    let s = scenario(
        r#"{ "schema": "estimate-scenario/v1", "filing_status": "single",
              "wages": "200000", "rental_disposed": true,
              "rental_sale": { "sale_price": "400000", "adjusted_basis": "300000",
                               "accumulated_depreciation": "60000" } }"#,
    );
    let e = compute(&params(), &s, "2026-01-01");
    assert_eq!(e.tax.taxable_income, dollars(283_900));
    assert_eq!(e.tax.ordinary_income, dollars(183_900));
    assert_eq!(e.tax.ordinary_tax, dollars(36_734));
    assert_eq!(e.tax.unrecaptured_1250, dollars(60_000));
    assert_eq!(e.tax.unrecaptured_1250_at_ordinary, dollars(17_875));
    assert_eq!(e.tax.unrecaptured_1250_at_25, dollars(42_125));
    assert_eq!(e.tax.unrecaptured_1250_tax, money("14821.25"));
    assert_eq!(e.tax.preferential_tax, dollars(6_000));
    assert_eq!(e.tax.all_ordinary_tax, money("68134.25"));
    assert_eq!(e.tax.before_credits, money("57555.25"));
}

#[test]
fn the_1231_lookback_ledger_rejects_a_key_that_is_not_a_loss_year() {
    let mut s = dual_basis_sale("400000", "");
    s.figures
        .section_1231_losses
        .insert("2024".into(), dollars(1_000));
    let err = s.figures.validate("x").unwrap_err().to_string();
    assert!(err.contains("ty<YYYY>"), "{err}");
    let mut s = dual_basis_sale("400000", "");
    s.figures
        .section_1231_losses
        .insert("ty2024".into(), dollars(-1));
    let err = s.figures.validate("x").unwrap_err().to_string();
    assert!(err.contains("cannot be negative"), "{err}");
}

#[test]
fn the_sale_year_depreciation_stops_mid_month_at_the_close() {
    // The worksheet's $12,000 depreciation is the full-year line; an October
    // 15 close allows 9.5 months = 19 of 24 half-months → $9,500. The rental
    // net rises accordingly (24,000 − 9,500 = 14,500 instead of 12,000).
    let s = scenario(
        r#"{ "schema": "estimate-scenario/v1", "filing_status": "mfj",
              "wages": "260000", "rental_disposed": true,
              "schedule_e": [ { "property": "unit", "rents": "24000",
                                "depreciation": "12000" } ],
              "rental_sale": { "sale_price": "320000", "selling_costs": "20000",
                               "cost_basis": "360000", "fmv_at_conversion": "330000",
                               "accumulated_depreciation": "40000",
                               "close_date": "2026-10-15" } }"#,
    );
    let e = compute(&params(), &s, "2026-01-01");
    let d = e
        .rental_sale
        .clone()
        .unwrap()
        .depreciation
        .expect("prorated");
    assert_eq!(d.close_date, "2026-10-15");
    assert_eq!(d.full_year, dollars(12_000));
    assert_eq!(d.half_months, 19);
    assert_eq!(d.prorated, dollars(9_500));
    assert_eq!(e.schedule_e[0].depreciation, dollars(9_500));
    assert_eq!(e.passive.rental_net, dollars(14_500));
    assert_eq!(e.schedule_e_net, dollars(14_500));
    assert!(codes(&e).contains(&"rental_sale_depreciation_prorated"));
    assert!(!codes(&e).contains(&"rental_sale_depreciation_not_prorated"));

    // Without a close date the line is taken as a full year — and named.
    let mut undated = s.clone();
    undated.figures.rental_sale.as_mut().unwrap().close_date = None;
    let e = compute(&params(), &undated, "2026-01-01");
    assert!(e.rental_sale.clone().unwrap().depreciation.is_none());
    assert_eq!(e.passive.rental_net, dollars(12_000));
    assert!(codes(&e).contains(&"rental_sale_depreciation_not_prorated"));

    // A close date but no worksheet line (the rental is a bare
    // schedule_e_net): nothing to prorate, and the engine says so.
    let mut bare = s.clone();
    bare.figures.schedule_e.clear();
    bare.figures.schedule_e_net = dollars(12_000);
    let e = compute(&params(), &bare, "2026-01-01");
    assert!(e.rental_sale.clone().unwrap().depreciation.is_none());
    assert_eq!(e.passive.rental_net, dollars(12_000));
    assert!(codes(&e).contains(&"rental_sale_depreciation_no_line"));
    assert!(!codes(&e).contains(&"rental_sale_depreciation_prorated"));
}

/// A rental recording its assets instead of a depreciation figure: a
/// building ($250,000 basis, $50,000 of it land) placed in service June 2019
/// and a $27,500 roof placed in service April 2023 — a separate asset.
fn rental_with_assets(extra_sheet: &str, extra_top: &str) -> Scenario {
    scenario(&format!(
        r#"{{ "schema": "estimate-scenario/v1", "filing_status": "mfj",
              "wages": "100000"{extra_top},
              "schedule_e": [ {{ "property": "unit", "rents": "24000"{extra_sheet},
                "assets": [
                  {{ "label": "building", "basis": "250000", "land": "50000",
                     "placed_in_service": "2019-06" }},
                  {{ "label": "roof", "basis": "27500", "placed_in_service": "2023-04-10",
                     "recovery": "residential_27_5" }} ] }} ] }}"#
    ))
}

#[test]
fn depreciation_is_computed_from_the_recorded_assets() {
    // Pub 946 Table A-6, 2026:
    //   building: 200,000 depreciable, recovery year 8 → 3.636% = 7,272.00
    //   roof:      27,500,            recovery year 4 → 3.636% =   999.90
    //   line = 8,271.90; rental net = 24,000 − 8,271.90 = 15,728.10
    let e = compute(&params(), &rental_with_assets("", ""), "2026-06-01");
    assert_eq!(e.schedule_e[0].depreciation, money("8271.90"));
    assert_eq!(e.passive.rental_net, money("15728.10"));
    let ws = &e.depreciation.worksheets[0];
    assert_eq!(ws.assets.len(), 2);
    assert_eq!(ws.assets[0].recovery_year, 8);
    assert_eq!(ws.assets[1].recovery_year, 4);
    // Accumulated through 2026: building 1.970% + 7 × 3.636% of 200k =
    // 54,844.00; roof 2.576% (708.40) + 3 × 999.90 = 3,708.10.
    assert_eq!(e.depreciation.accumulated(), Some(money("58552.10")));
    assert!(codes(&e).contains(&"depreciation_computed"));
    assert!(!codes(&e).contains(&"depreciation_override_differs"));
    let note = &e
        .warnings
        .iter()
        .find(|w| w.code == "depreciation_computed")
        .unwrap()
        .message;
    assert!(note.contains("roof (placed 2023-04"), "{note}");
    assert!(note.contains("= $8271.90"), "{note}");
}

#[test]
fn a_hand_depreciation_line_overrides_and_is_named_when_it_differs() {
    let e = compute(
        &params(),
        &rental_with_assets(r#", "depreciation": "9000""#, ""),
        "2026-06-01",
    );
    assert_eq!(e.schedule_e[0].depreciation, dollars(9_000));
    assert!(codes(&e).contains(&"depreciation_override_differs"));
    // Within a dollar is rounding: the hand line stands, silently.
    let e = compute(
        &params(),
        &rental_with_assets(r#", "depreciation": "8272.50""#, ""),
        "2026-06-01",
    );
    assert_eq!(e.schedule_e[0].depreciation, money("8272.50"));
    assert!(!codes(&e).contains(&"depreciation_override_differs"));
    // A worksheet with no assets is untouched (the pre-assets shape).
    let plain = scenario(
        r#"{ "schema": "estimate-scenario/v1", "filing_status": "mfj",
              "schedule_e": [ { "property": "unit", "rents": "24000",
                                "depreciation": "12000" } ] }"#,
    );
    let e = compute(&params(), &plain, "2026-06-01");
    assert_eq!(e.schedule_e[0].depreciation, dollars(12_000));
    assert!(e.depreciation.worksheets.is_empty());
    assert!(!codes(&e).contains(&"depreciation_computed"));
}

#[test]
fn the_sale_reads_the_same_schedule_for_its_line_and_accumulated_depreciation() {
    // An October 15 close: 19 of 24 half-months of each asset's year.
    //   building 7,272.00 × 19/24 = 5,757.00
    //   roof       999.90 × 19/24 =   791.59 (791.5875, half-up)
    //   sale-year line = 6,548.59
    // Accumulated through the close:
    //   building 3,940 + 6 × 7,272 + 5,757         = 53,329.00
    //   roof     708.40 + 2 × 999.90 + 791.59       =  3,499.79
    //                                                = 56,828.79
    // Gain basis 277,500 − 56,828.79 = 220,671.21; gain 300,000 − that =
    // 79,328.79, of which the 56,828.79 depreciation is unrecaptured § 1250.
    let sale = r#", "rental_disposed": true,
        "rental_sale": { "sale_price": "300000", "cost_basis": "277500",
                         "close_date": "2026-10-15" }"#;
    let e = compute(&params(), &rental_with_assets("", sale), "2026-06-01");
    let outcome = e.rental_sale.clone().unwrap();
    let d = outcome.depreciation.clone().expect("prorated");
    assert_eq!(d.full_year, money("8271.90"));
    assert_eq!(d.prorated, money("6548.59"));
    assert_eq!(e.schedule_e[0].depreciation, money("6548.59"));
    assert_eq!(e.depreciation.accumulated(), Some(money("56828.79")));
    assert_eq!(outcome.gain_basis, money("220671.21"));
    assert_eq!(outcome.gain, money("79328.79"));
    assert_eq!(outcome.unrecaptured_1250, money("56828.79"));
    assert!(codes(&e).contains(&"rental_sale_accumulated_computed"));
    assert!(codes(&e).contains(&"rental_sale_depreciation_prorated"));

    // A hand accumulated figure stays — and is named when it differs.
    let hand = sale.replace(
        r#""close_date""#,
        r#""accumulated_depreciation": "50000", "close_date""#,
    );
    let e = compute(&params(), &rental_with_assets("", &hand), "2026-06-01");
    assert_eq!(e.rental_sale.clone().unwrap().gain_basis, dollars(227_500));
    assert!(codes(&e).contains(&"rental_sale_accumulated_differs"));
    assert!(!codes(&e).contains(&"rental_sale_accumulated_computed"));

    // The legacy `adjusted_basis` spelling reads back to cost with the SAME
    // computed accumulated figure, so the gain basis is the adjusted basis.
    let legacy = sale.replace(
        r#""cost_basis": "277500""#,
        r#""adjusted_basis": "220671.21""#,
    );
    let e = compute(&params(), &rental_with_assets("", &legacy), "2026-06-01");
    assert_eq!(
        e.rental_sale.clone().unwrap().gain_basis,
        money("220671.21")
    );

    // A hand depreciation line is prorated as before, beside the computed
    // accumulated figure.
    let e = compute(
        &params(),
        &rental_with_assets(r#", "depreciation": "12000""#, sale),
        "2026-06-01",
    );
    assert_eq!(e.schedule_e[0].depreciation, dollars(9_500));
}

#[test]
fn mid_month_proration_runs_through_the_middle_of_the_closing_month() {
    // January = half a month (1/24), December = 11.5 months (23/24); the
    // remainder rounds half-up to the cent.
    assert_eq!(prorate_mid_month(dollars(12_000), 1), dollars(500));
    assert_eq!(prorate_mid_month(dollars(12_000), 12), dollars(11_500));
    assert_eq!(prorate_mid_month(dollars(12_000), 6), dollars(5_500));
    // $1,000 × 1/24 = $41.6666… → $41.67
    assert_eq!(
        prorate_mid_month(dollars(1_000), 1),
        Amount::from_cents(4_167)
    );
    assert_eq!(prorate_mid_month(Amount::ZERO, 7), Amount::ZERO);
}

#[test]
fn additional_income_folds_into_every_base_figure() {
    // The spouse's hand-entered side joins the household everywhere at once:
    // wages 200k + 150k = 350k reach AGI; her 30k ST gain nets against the
    // base 10k ST loss (net +20k ordinary-taxed); her withholding credits.
    let s = scenario(
        r#"{ "schema": "estimate-scenario/v1", "filing_status": "mfj",
              "wages": "200000", "federal_withholding_ytd": "30000",
              "short_term_gains": "-10000",
              "unlinked_wages": "150000",
              "unlinked_federal_withholding_ytd": "25000",
              "unlinked_short_term_gains": "30000",
              "unlinked_ordinary_dividends": "4000",
              "unlinked_qualified_dividends": "3000",
              "unlinked_interest": "1000" }"#,
    );
    let e = compute(&params(), &s, "2026-01-01");
    assert_eq!(e.wages, dollars(350_000));
    assert_eq!(e.capital.short_term_net, dollars(20_000));
    assert_eq!(e.ordinary_dividends, dollars(4_000));
    assert_eq!(e.qualified_dividends, dollars(3_000));
    assert_eq!(e.interest, dollars(1_000));
    // 350k + 20k + 4k + 1k gross (qualified not double-counted).
    assert_eq!(e.gross_income, dollars(375_000));
    assert_eq!(e.payments.federal_withholding_ytd, dollars(55_000));
}

#[test]
fn passive_income_beyond_the_prior_loss_is_taxed_and_frees_the_carryforward() {
    // $40k rental income vs $30k prior suspended: all $30k releases, and the net
    // $10k passive income is taxed. Nothing remains suspended.
    let s = scenario(
        r#"{ "schema": "estimate-scenario/v1", "filing_status": "mfj",
              "wages": "260000", "schedule_e_net": "40000",
              "passive_loss_carryforward": "30000" }"#,
    );
    let e = compute(&params(), &s, "2026-01-01");
    assert_eq!(e.passive.allowed, dollars(10_000));
    assert_eq!(e.passive.suspended_carryforward, Amount::ZERO);
    assert_eq!(e.agi, dollars(270_000));
}

#[test]
fn a_rental_gain_is_unaffected_by_the_passive_limit() {
    // Regression: a straightforward rental gain (no carryforward) flows through
    // exactly as before — the limit only ever bites on a loss.
    let e = compute(&params(), &loss_scenario("260000", "40000"), "2026-01-01");
    assert_eq!(e.passive.allowed, dollars(40_000));
    assert_eq!(e.passive.suspended_carryforward, Amount::ZERO);
    assert_eq!(e.agi, dollars(300_000));
}

/// The structured withholding plan: `remaining_checks × (regular + extra)`
/// projects the rest-of-year withholding, the split lands in
/// `payments.withholding_plan`, and the plan SUPERSEDES the lump (warned when
/// both are set; the lump alone stays byte-identical to the old behavior).
///
/// ```text
/// plan: 8 checks × (1,250.25 regular + 2,000 extra)
///   remaining regular = 8 × 1,250.25 = 10,002.00
///   remaining extra   = 8 × 2,000.00 = 16,000.00
///   remaining total   =                26,002.00
/// withholding_total   = 40,000 + 26,002 = 66,002.00
/// ```
#[test]
fn a_withholding_plan_projects_the_split_and_supersedes_the_lump() {
    let p = params();
    let base = r#"{
      "schema": "estimate-scenario/v1",
      "filing_status": "mfj",
      "wages": "300000",
      "federal_withholding_ytd": "40000",
      "withholding_plan": { "remaining_checks": 8,
                            "per_check_regular": "1250.25",
                            "per_check_extra": "2000" }
    }"#;
    let e = compute(&p, &scenario(base), "2026-08-12");
    let plan = e
        .payments
        .withholding_plan
        .as_ref()
        .expect("the plan flows into payments");
    assert_eq!(plan.remaining_checks, 8);
    assert_eq!(plan.remaining_regular, money("10002.00"));
    assert_eq!(plan.remaining_extra, dollars(16_000));
    assert_eq!(plan.remaining_total, money("26002.00"));
    assert_eq!(plan.superseded_lump, Amount::ZERO);
    assert_eq!(e.payments.planned_additional_withholding, money("26002.00"));
    assert_eq!(e.payments.withholding_total, money("66002.00"));
    assert!(!codes(&e).contains(&"withholding_plan_overrides_lump"));

    // With BOTH the plan and a lump, the plan wins — nothing is added twice —
    // and the override warning names both figures.
    let both = scenario(&base.replace(
        "\"wages\": \"300000\",",
        "\"wages\": \"300000\", \"planned_additional_withholding\": \"5000\",",
    ));
    let e2 = compute(&p, &both, "2026-08-12");
    assert_eq!(
        e2.payments.planned_additional_withholding,
        money("26002.00")
    );
    assert_eq!(e2.payments.withholding_total, money("66002.00"));
    assert_eq!(
        e2.payments
            .withholding_plan
            .as_ref()
            .unwrap()
            .superseded_lump,
        dollars(5_000)
    );
    let w = e2
        .warnings
        .iter()
        .find(|w| w.code == "withholding_plan_overrides_lump")
        .expect("the override is named");
    assert!(w.message.contains("supersedes"), "{}", w.message);
    assert!(w.message.contains("26002.00"), "{}", w.message);
    assert!(w.message.contains("5000.00"), "{}", w.message);

    // The lump alone (no plan) keeps the pre-plan behavior unchanged.
    let lump_only = scenario(
        r#"{ "schema": "estimate-scenario/v1", "filing_status": "mfj",
              "wages": "300000", "federal_withholding_ytd": "40000",
              "planned_additional_withholding": "5000" }"#,
    );
    let e3 = compute(&p, &lump_only, "2026-08-12");
    assert_eq!(e3.payments.planned_additional_withholding, dollars(5_000));
    assert_eq!(e3.payments.withholding_total, dollars(45_000));
    assert!(e3.payments.withholding_plan.is_none());
    assert!(!codes(&e3).contains(&"withholding_plan_overrides_lump"));
}

/// The safe-harbor `explain`: the binding rule in prose-ready parts, the
/// year-end withholding outlook split, the withholding-only shortfall, and the
/// per-check equivalent when a plan supplies the check count.
///
/// Golden-b income figures (liability 82,722; the 110%-of-prior-year floor
/// 66,000 binds) with a plan of 8 × (1,250.25 regular + 500 extra):
///
/// ```text
/// remaining withholding = 8 × 1,750.25          = 14,002.00
/// withholding total     = 40,000 + 14,002       = 54,002.00
/// withholding credit    = 54,002 + 900 (AddMed) = 54,902.00
/// projected payments    = 54,902 + 5,000 (est.) = 59,902.00
/// shortfall             = 66,000 − 59,902       =   6,098.00
/// after withholding     = 66,000 − 54,902       = 11,098.00
/// per-check equivalent  = ceil(6,098 / 8) = 762.25 → 763 (whole-dollar, UP)
/// ```
#[test]
fn the_safe_harbor_explain_names_the_rule_the_outlook_and_the_per_check_close() {
    let p = params();
    let short = scenario(
        r#"{
          "schema": "estimate-scenario/v1",
          "filing_status": "mfj",
          "wages": "300000",
          "federal_withholding_ytd": "40000",
          "additional_medicare_withheld": "900",
          "short_term_gains": "120000",
          "long_term_gains": "30000",
          "capital_loss_carryforward": "20000",
          "ordinary_dividends": "6000",
          "qualified_dividends": "4000",
          "interest": "2000",
          "dependents_ctc": 2,
          "prior_year": { "total_tax": "60000", "agi": "280000" },
          "estimated_payments": [{ "date": "2026-04-15", "amount": "5000" }],
          "withholding_plan": { "remaining_checks": 8,
                                "per_check_regular": "1250.25",
                                "per_check_extra": "500" }
        }"#,
    );
    let e = compute(&p, &short, "2026-08-12");
    assert_eq!(e.total_liability, dollars(82_722));
    let sh = &e.safe_harbor;
    assert_eq!(sh.required, dollars(66_000));
    assert_eq!(sh.status, "short");
    assert_eq!(sh.shortfall, money("6098.00"));

    let ex = &sh.explain;
    assert_eq!(ex.rule_id, "prior_year_110");
    assert_eq!(ex.multiplier, Rate::parse("1.1").unwrap());
    assert_eq!(ex.prior_year_tax, Some(dollars(60_000)));
    assert_eq!(ex.prior_year_agi, Some(dollars(280_000)));
    assert_eq!(ex.floor, dollars(66_000));
    // The rule sentence carries the multiplier, the prior-year tax it
    // multiplies, and the resulting floor — quotable verbatim.
    assert!(ex.rule.contains("110%"), "{}", ex.rule);
    assert!(ex.rule.contains("$60000.00"), "{}", ex.rule);
    assert!(ex.rule.contains("$66000.00"), "{}", ex.rule);

    let w = &ex.projected_withholding;
    assert_eq!(w.ytd, dollars(40_000));
    assert_eq!(w.remaining_regular, money("10002.00"));
    assert_eq!(w.remaining_extra, dollars(4_000));
    assert_eq!(w.planned_lump, Amount::ZERO);
    assert_eq!(w.additional_medicare, dollars(900));
    assert_eq!(w.total, money("54902.00"));
    assert_eq!(ex.shortfall_after_withholding, money("11098.00"));
    assert_eq!(ex.per_check_equivalent, Some(dollars(763)));
    assert!(
        ex.withholding_timing_note.contains("§ 6654(g)"),
        "{}",
        ex.withholding_timing_note
    );

    // Raise the extra to $2,000/check and the plan covers the floor:
    //   withholding 40,000 + 26,002 = 66,002; credit 66,902; payments 71,902.
    let covered = compute(
        &p,
        &scenario(
            r#"{
          "schema": "estimate-scenario/v1",
          "filing_status": "mfj",
          "wages": "300000",
          "federal_withholding_ytd": "40000",
          "additional_medicare_withheld": "900",
          "short_term_gains": "120000",
          "long_term_gains": "30000",
          "capital_loss_carryforward": "20000",
          "ordinary_dividends": "6000",
          "qualified_dividends": "4000",
          "interest": "2000",
          "dependents_ctc": 2,
          "prior_year": { "total_tax": "60000", "agi": "280000" },
          "estimated_payments": [{ "date": "2026-04-15", "amount": "5000" }],
          "withholding_plan": { "remaining_checks": 8,
                                "per_check_regular": "1250.25",
                                "per_check_extra": "2000" }
        }"#,
        ),
        "2026-08-12",
    );
    assert_eq!(covered.safe_harbor.status, "covered");
    assert_eq!(covered.safe_harbor.shortfall, Amount::ZERO);
    assert_eq!(
        covered.safe_harbor.explain.projected_withholding.total,
        money("66902.00")
    );
    assert_eq!(
        covered.safe_harbor.explain.shortfall_after_withholding,
        Amount::ZERO
    );
    assert_eq!(covered.safe_harbor.explain.per_check_equivalent, None);
}

/// Without a prior year the explain names the only available rule —
/// 90% of current-year tax — with the current-year id and multiplier.
#[test]
fn the_explain_falls_back_to_the_current_year_rule_without_a_prior_year() {
    // Golden-a figures: liability 10,970; required 0.9 × 10,970 = 9,873.
    let e = compute(
        &params(),
        &scenario(
            r#"{ "schema": "estimate-scenario/v1", "filing_status": "mfs",
                  "wages": "90000", "federal_withholding_ytd": "9000" }"#,
        ),
        "2026-01-01",
    );
    let ex = &e.safe_harbor.explain;
    assert_eq!(ex.rule_id, "current_year_90");
    assert_eq!(ex.multiplier, Rate::parse("0.9").unwrap());
    assert_eq!(ex.prior_year_tax, None);
    assert_eq!(ex.prior_year_agi, None);
    assert_eq!(ex.floor, money("9873.00"));
    assert!(ex.rule.contains("90%"), "{}", ex.rule);
    assert!(ex.rule.contains("prior_year"), "{}", ex.rule);
    // No plan → the outlook is YTD-only and no per-check close is offered.
    let w = &ex.projected_withholding;
    assert_eq!(w.ytd, dollars(9_000));
    assert_eq!(w.remaining_regular, Amount::ZERO);
    assert_eq!(w.remaining_extra, Amount::ZERO);
    assert_eq!(w.planned_lump, Amount::ZERO);
    assert_eq!(w.total, dollars(9_000));
    assert_eq!(ex.shortfall_after_withholding, money("873.00"));
    assert_eq!(ex.per_check_equivalent, None);
}

/// A projected year names every pending table it computed with: TY2027 as it
/// read before Rev. Proc. 2026-35, its brackets, capital-gain bands, CTC,
/// standard deduction and AMT figures pending, while the transcribed TY2027
/// and TY2026 stay silent.
#[test]
fn a_projected_year_names_its_pending_tables() {
    let projected = Params::load_with_pending(
        2027,
        &[
            "ordinary_brackets",
            "capital_gain_breakpoints",
            "child_tax_credit",
            "standard_deduction",
            "amt",
        ],
    );
    let s = scenario(
        r#"{
          "schema": "estimate-scenario/v1",
          "filing_status": "mfj",
          "wages": "150000",
          "qualified_dividends": "4000",
          "dependents_ctc": 1
        }"#,
    );
    let pending = [
        "pending_param:ordinary_brackets",
        "pending_param:capital_gain_breakpoints",
        "pending_param:child_tax_credit",
        "pending_param:standard_deduction",
    ];
    let e = compute(&projected, &s, "2027-01-01");
    let found = codes(&e);
    for code in pending {
        assert!(found.contains(&code), "{code}: {found:?}");
    }
    // No AMT on this return, so the pending AMT figures moved nothing.
    assert!(!found.contains(&"pending_param:amt"), "{found:?}");

    // The binding-AMT shape (a large long-term gain phases the exemption out
    // while the gain keeps its preferential rate): the AMT is owed, so the
    // pending AMT figures moved it and are named.
    let binding = scenario(
        r#"{
          "schema": "estimate-scenario/v1",
          "filing_status": "mfj",
          "wages": "180000",
          "long_term_gains": "2000000"
        }"#,
    );
    let e = compute(&projected, &binding, "2027-01-01");
    assert!(e.amt.amt.is_positive());
    assert!(codes(&e).contains(&"pending_param:amt"), "{:?}", codes(&e));

    // The committed TY2027 carries those tables transcribed: none is named.
    let transcribed = Params::load(2027).unwrap();
    for e in [
        compute(&transcribed, &s, "2027-01-01"),
        compute(&transcribed, &binding, "2027-01-01"),
    ] {
        let found = codes(&e);
        for code in pending.iter().chain(&["pending_param:amt"]) {
            assert!(!found.contains(code), "{code}: {found:?}");
        }
    }

    let e = compute(&params(), &s, "2026-01-01");
    assert!(
        !codes(&e).iter().any(|c| c.starts_with("pending_param")),
        "{:?}",
        codes(&e)
    );
}

/// A loss year's negative AGI (Form 1040 line 11 below zero) is simply "not
/// over" the $150,000 line: the prior-year target is 100%, with no
/// status-band warning.
///   wages 90,000 MFS, liability 10,970 → current-year 0.9 × 10,970 = 9,873
///   prior year total tax 4,000, AGI −7,500 → 1.0 × 4,000 = 4,000 binds
#[test]
fn a_negative_prior_year_agi_takes_the_100_percent_prior_year_target() {
    let e = compute(
        &params(),
        &scenario(
            r#"{ "schema": "estimate-scenario/v1", "filing_status": "mfs",
                  "wages": "90000", "federal_withholding_ytd": "9000",
                  "prior_year": { "total_tax": "4000", "agi": "-7500" } }"#,
        ),
        "2026-01-01",
    );
    let sh = &e.safe_harbor;
    assert_eq!(sh.prior_year_multiplier, Some(Rate::parse("1").unwrap()));
    assert_eq!(sh.binding_id, "prior_year");
    assert_eq!(sh.required, dollars(4_000));
    assert_eq!(sh.explain.rule_id, "prior_year_100");
    assert_eq!(sh.explain.prior_year_agi, Some(dollars(-7_500)));
    assert!(
        sh.explain.rule.contains("did not exceed"),
        "{}",
        sh.explain.rule
    );
}

/// Two rental worksheets share ONE § 469(i) allowance (Form 8582 Part I),
/// and the household's unallowed loss spreads over the loss activities by
/// their losses (Worksheet 5). Wages 120,000: the 25,000 allowance phases
/// down by half of the 20,000 over 100,000 → 15,000. Losses 30,000 and
/// 10,000 (40,000) → 25,000 suspended: 25,000 × 30/40 = 18,750 on A and
/// 6,250 on B; allowed −11,250 and −3,750, summing to the −15,000 allowed.
#[test]
fn two_rentals_share_the_allowance_and_split_the_suspended_loss() {
    let p = params();
    let s = scenario(
        r#"{
          "schema": "estimate-scenario/v1",
          "filing_status": "mfj",
          "wages": "120000",
          "schedule_e": [
            { "property": "Sample St 100", "key": "1", "rents": "10000", "repairs": "40000" },
            { "property": "Example Ave 7", "key": "2", "rents": "5000", "repairs": "15000" }
          ]
        }"#,
    );
    let e = compute(&p, &s, "2026-01-01");
    assert_eq!(e.passive.special_allowance, dollars(15_000));
    assert_eq!(e.passive.allowed, dollars(-15_000));
    assert_eq!(e.passive.suspended_carryforward, dollars(25_000));
    let a = &e.passive.activities;
    assert_eq!(a.len(), 2);
    assert_eq!(a[0].label, "Sample St 100");
    assert_eq!(
        (a[0].allowed, a[0].unallowed),
        (dollars(-11_250), dollars(18_750))
    );
    assert_eq!(
        (a[1].allowed, a[1].unallowed),
        (dollars(-3_750), dollars(6_250))
    );
    assert!(codes(&e).contains(&"passive_activities"));
    let qbi = e
        .warnings
        .iter()
        .find(|w| w.code == "qbi_pal_1411")
        .unwrap();
    assert!(qbi
        .message
        .contains("2 active-participation rental activities"));
}

/// A gain activity is income in full and absorbs the others' losses through
/// the aggregate; the carried-in balance (one household figure) is its own
/// `unattributed` row. A −10,000, B +4,000, prior 2,000, no allowance
/// (wages 200,000): 8,000 suspends over the losses 10,000 and 2,000 —
/// 6,666.67 on A, the 1,333.33 remainder on the prior row — to the cent.
#[test]
fn a_gain_activity_absorbs_losses_and_the_carried_balance_is_its_own_row() {
    let p = params();
    let s = scenario(
        r#"{
          "schema": "estimate-scenario/v1",
          "filing_status": "mfj",
          "wages": "200000",
          "passive_loss_carryforward": "2000",
          "schedule_e": [
            { "property": "A", "rents": "1000", "repairs": "11000" },
            { "property": "B", "rents": "5000", "repairs": "1000" }
          ]
        }"#,
    );
    let e = compute(&p, &s, "2026-01-01");
    assert_eq!(e.passive.suspended_carryforward, dollars(8_000));
    let a = &e.passive.activities;
    assert_eq!(a.len(), 3, "{a:?}");
    assert_eq!(a[0].unallowed, money("6666.67"));
    assert_eq!(a[0].allowed, money("-3333.33"));
    assert_eq!(
        (a[1].allowed, a[1].unallowed),
        (dollars(4_000), Amount::ZERO)
    );
    assert_eq!(a[2].label, "unattributed");
    assert_eq!(a[2].prior, dollars(2_000));
    assert_eq!(a[2].unallowed, money("1333.33"));
    let allowed: Amount = a.iter().map(|x| x.allowed).sum();
    let unallowed: Amount = a.iter().map(|x| x.unallowed).sum();
    assert_eq!(allowed, e.passive.allowed);
    assert_eq!(unallowed, e.passive.suspended_carryforward);
}

/// One property — a worksheet with a carried-in balance, or a joint
/// property's two spouse parts combined — is ONE activity: no allocation,
/// and the single-activity caveat text, exactly as before.
#[test]
fn one_property_is_one_activity() {
    let p = params();
    let s = scenario(
        r#"{
          "schema": "estimate-scenario/v1",
          "filing_status": "mfj",
          "wages": "200000",
          "passive_loss_carryforward": "2000",
          "schedule_e": [
            { "property": "A", "rents": "1000", "repairs": "6000" },
            { "property": "A", "rents": "1000", "repairs": "6000" }
          ]
        }"#,
    );
    let e = compute(&p, &s, "2026-01-01");
    assert!(e.passive.activities.is_empty());
    assert!(!codes(&e).contains(&"passive_activities"));
    let qbi = e
        .warnings
        .iter()
        .find(|w| w.code == "qbi_pal_1411")
        .unwrap();
    assert!(qbi.message.starts_with("Schedule E is modeled as a single"));
}

/// A real-estate professional's activities are non-passive: each allowed in
/// full. A disposition with several activities releases them all — and
/// says the sale of one of several is not modeled.
#[test]
fn non_passive_and_disposed_households_allocate_in_full() {
    let p = params();
    let base = r#"{
          "schema": "estimate-scenario/v1",
          "filing_status": "mfj",
          "wages": "200000",
          "FLAG": true,
          "schedule_e": [
            { "property": "A", "rents": "1000", "repairs": "11000" },
            { "property": "B", "rents": "5000", "repairs": "1000" }
          ]
        }"#;
    let rep = compute(
        &p,
        &scenario(&base.replace("FLAG", "real_estate_professional")),
        "2026-01-01",
    );
    let a = &rep.passive.activities;
    assert_eq!(
        (a[0].allowed, a[1].allowed),
        (dollars(-10_000), dollars(4_000))
    );
    assert!(a.iter().all(|x| x.unallowed.is_zero()));
    let sold = compute(
        &p,
        &scenario(&base.replace("FLAG", "rental_disposed")),
        "2026-01-01",
    );
    assert_eq!(sold.passive.activities.len(), 2);
    assert!(codes(&sold).contains(&"passive_disposition_all_activities"));
}

/// Activities are told apart by what they are, not by display text: a
/// worksheet LABELLED `unattributed` is a property like any other, and a
/// keyed worksheet `oak` is not the hand worksheet labelled `Oak`.
#[test]
fn activities_are_identified_by_kind_and_key_not_label_text() {
    let p = params();
    let s = scenario(
        r#"{
          "schema": "estimate-scenario/v1",
          "filing_status": "mfj",
          "wages": "200000",
          "schedule_e": [
            { "property": "unattributed", "rents": "1000", "repairs": "3000" },
            { "property": "B", "rents": "1000", "repairs": "2000" }
          ]
        }"#,
    );
    let e = compute(&p, &s, "2026-01-01");
    assert_eq!(e.passive.activities.len(), 2);
    let s = scenario(
        r#"{
          "schema": "estimate-scenario/v1",
          "filing_status": "mfj",
          "wages": "200000",
          "schedule_e": [
            { "property": "12 Oak St", "key": "oak", "rents": "1000", "repairs": "3000" },
            { "property": "Oak", "rents": "1000", "repairs": "2000" }
          ]
        }"#,
    );
    let e = compute(&p, &s, "2026-01-01");
    assert_eq!(e.passive.activities.len(), 2);
}

/// A fund's long-term capital-gain distributions (1099-DIV box 2a) are
/// long-term capital gain (§ 852(b)(3)(B); Schedule D line 13): the same
/// dollars as a long-term sale reach the same AGI, preferential slice and
/// NIIT, and a long-term carryforward nets against them. Tax-exempt
/// interest (1040 line 2a) changes no figure but its own.
#[test]
fn capital_gain_distributions_are_long_term_gain_and_exempt_interest_is_untaxed() {
    let p = params();
    let base = r#""schema": "estimate-scenario/v1", "filing_status": "mfj",
                  "wages": "260000", "ordinary_dividends": "4000""#;
    let sale = compute(
        &p,
        &scenario(&format!(r#"{{ {base}, "long_term_gains": "30000" }}"#)),
        "2026-08-12",
    );
    let distributed = compute(
        &p,
        &scenario(&format!(
            r#"{{ {base}, "long_term_gains": "20000", "capital_gain_distributions": "10000",
                 "tax_exempt_interest": "50000" }}"#
        )),
        "2026-08-12",
    );
    assert_eq!(
        distributed.capital.capital_gain_distributions,
        dollars(10_000)
    );
    assert_eq!(distributed.capital.long_term_net, dollars(30_000));
    assert_eq!(distributed.capital.preferential_component, dollars(30_000));
    assert_eq!(distributed.agi, sale.agi, "line 2a is not in AGI");
    assert_eq!(distributed.tax, sale.tax);
    // NII = 4,000 dividends + 30,000 long-term; the exempt interest is not
    // net investment income.
    assert_eq!(distributed.niit.net_investment_income, dollars(34_000));
    assert_eq!(distributed.niit, sale.niit);
    assert_eq!(distributed.total_liability, sale.total_liability);
    assert_eq!(distributed.tax_exempt_interest, dollars(50_000));
    assert_eq!(
        distributed.ordinary_dividends,
        dollars(4_000),
        "box 2a is no dividend"
    );

    // A long-term carryforward absorbs the distributions like any
    // long-term gain.
    let netted = compute(
        &p,
        &scenario(&format!(
            r#"{{ {base}, "capital_gain_distributions": "10000",
                 "long_term_loss_carryforward": "4000" }}"#
        )),
        "2026-08-12",
    );
    assert_eq!(netted.capital.long_term_net, dollars(6_000));
    assert_eq!(
        netted.capital.long_term_carryforward_applied,
        dollars(4_000)
    );
}

/// The foreign tax credit (§ 904(j)) is the first nonrefundable credit, is
/// limited to the regular tax, and leaves the AMT as it is; above the limit
/// none is taken. Backup withholding is a payment.
///
/// ```text
/// MFJ, wages 100,000, foreign_tax_paid 450 (at most 600 joint)
///   credit 450: total liability 450 lower, AMT unchanged
/// single, the same 450 (over 300): path form_1116, credit 0,
///   liability unchanged
/// MFJ, wages 33,000: taxable 33,000 - 32,200 = 800, regular tax 80
///   credit 80 of 450; 370 not credited (lost, § 904(j)(1))
///   one child: the CTC's limit is 80 - 80 = 0 (Credit Limit Worksheet A
///   subtracts Schedule 3 line 1), so the nonrefundable CTC is 0
/// backup_withholding 1,000: withholding credit 1,000 higher
/// ```
#[test]
fn foreign_tax_is_credited_first_and_backup_withholding_is_paid() {
    use crate::estimate::foreign_tax::Path;
    let p = params();
    let run = |status: &str, wages: &str, extra: &str| {
        compute(
            &p,
            &scenario(&format!(
                r#"{{ "schema": "estimate-scenario/v1", "filing_status": "{status}",
                     "wages": "{wages}", "ordinary_dividends": "3000"{extra} }}"#
            )),
            "2026-08-12",
        )
    };
    let without = run("mfj", "100000", "");
    let with = run("mfj", "100000", r#", "foreign_tax_paid": "450""#);
    assert_eq!(with.foreign_tax.path, Path::Direct);
    assert_eq!(with.foreign_tax.limit, dollars(600));
    assert_eq!(with.foreign_tax_credit(), dollars(450));
    assert_eq!(with.total_liability, without.total_liability - dollars(450));
    assert_eq!(with.amt, without.amt, "the election leaves the AMT");
    assert_eq!(with.other_nonrefundable_credits(), dollars(450));
    assert!(codes(&with).contains(&"foreign_tax_credit"));
    assert!(!codes(&without).contains(&"foreign_tax_credit"));

    let single_without = run("single", "100000", "");
    let single = run("single", "100000", r#", "foreign_tax_paid": "450""#);
    assert_eq!(single.foreign_tax.path, Path::NeedsForm1116);
    assert_eq!(single.foreign_tax_credit(), Amount::ZERO);
    assert_eq!(single.foreign_tax.not_credited, dollars(450));
    assert_eq!(single.total_liability, single_without.total_liability);
    assert!(codes(&single).contains(&"foreign_tax_credit_needs_form_1116"));

    let low = |extra: &str| {
        compute(
            &p,
            &scenario(&format!(
                r#"{{ "schema": "estimate-scenario/v1", "filing_status": "mfj",
                     "wages": "33000", "dependents_ctc": 1{extra} }}"#
            )),
            "2026-08-12",
        )
    };
    let low_without = low("");
    assert_eq!(low_without.tax.before_credits, dollars(80));
    assert_eq!(low_without.ctc.allowed, dollars(80));
    let low_with = low(r#", "foreign_tax_paid": "450""#);
    assert_eq!(low_with.foreign_tax_credit(), dollars(80));
    assert_eq!(low_with.foreign_tax.not_credited, dollars(370));
    assert_eq!(low_with.ctc.tax_limit, Amount::ZERO);
    assert_eq!(low_with.ctc.allowed, Amount::ZERO);

    let backup = run("mfj", "100000", r#", "backup_withholding": "1000""#);
    assert_eq!(backup.payments.backup_withholding, dollars(1_000));
    assert_eq!(
        backup.payments.withholding_credit,
        without.payments.withholding_credit + dollars(1_000)
    );
    assert_eq!(backup.balance, without.balance - dollars(1_000));
    assert_eq!(backup.total_liability, without.total_liability);
}

/// A business's Schedule C line 31 is 1040 line 8 income: AGI moves by
/// exactly the net profit, and the start-up deduction reaches line 27a.
///
/// ```text
/// receipts                         30,000
/// supplies (2026-03-10)            -2,000
/// start-up pool (2026-01-20)        6,000 → 5,000 now + 1,000 / 180 × 10 = 55.56
/// net profit = 30,000 − 2,000 − 5,055.56 = 22,944.44
/// ```
#[test]
fn a_business_profit_is_line_8_income() {
    let p = params();
    let base = r#"{"schema":"estimate-scenario/v1","filing_status":"single","wages":"50000""#;
    let without = compute(&p, &scenario(&format!("{base}}}")), "2026-12-31");
    let with = compute(
        &p,
        &scenario(&format!(
            r#"{base},"businesses":[{{"name":"Example","began":"2026-03-01",
                "gross_receipts":"30000",
                "costs":[
                  {{"date":"2026-01-20","amount":"6000","category":"legal_professional"}},
                  {{"date":"2026-03-10","amount":"2000","category":"supplies"}}
                ]}}]}}"#
        )),
        "2026-12-31",
    );
    assert_eq!(with.schedule_c.net, money("22944.44"));
    assert_eq!(with.gross_income - without.gross_income, money("22944.44"));
    let s = with.schedule_c.businesses[0].startup.as_ref().unwrap();
    assert_eq!(s.deduction, money("5055.56"));
    // Schedule SE: 92.35% of 22,944.44 is 21,189.19; 12.4% and 2.9% of it
    // are 2,627.46 and 614.49. Half (1,620.98) is an adjustment.
    assert_eq!(with.schedule_se.tax, money("3241.95"));
    assert_eq!(with.adjustments.self_employment_tax, money("1620.98"));
    assert_eq!(with.agi - without.agi, money("21323.46"));
    assert_eq!(
        with.total_tax - without.total_tax - (with.tax.before_credits - without.tax.before_credits),
        money("3241.95")
    );
}

/// On a joint return the engine cannot tell whose box-1 wages are whose, so
/// Schedule SE assumes no Social Security wages (the most tax) and says so
/// when that could matter; a split scenario knows each spouse's.
#[test]
fn a_joint_return_assumes_no_social_security_wages_and_names_it() {
    let p = params();
    let e = compute(
        &p,
        &scenario(
            r#"{"schema":"estimate-scenario/v1","filing_status":"mfj","wages":"100000",
                "businesses":[{"began":"2025-01-01","gross_receipts":"150000"}]}"#,
        ),
        "2026-12-31",
    );
    let person = &e.schedule_se.people[0];
    assert!(person.wages_assumed);
    assert_eq!(person.social_security_wages, Amount::ZERO);
    // 12.4% and 2.9% of 138,525, the whole of it under the wage base.
    assert_eq!(e.schedule_se.tax, money("21194.33"));
    assert!(codes(&e).contains(&"social_security_wages_assumed"));

    let recorded = compute(
        &p,
        &scenario(
            r#"{"schema":"estimate-scenario/v1","filing_status":"mfj","wages":"100000",
                "social_security_wages":"100000",
                "businesses":[{"began":"2025-01-01","gross_receipts":"150000"}]}"#,
        ),
        "2026-12-31",
    );
    // 184,500 − 100,000 leaves 84,500 of the base: 12.4% of it, plus 2.9%
    // of 138,525.
    assert_eq!(
        recorded.schedule_se.people[0].wage_base_left,
        dollars(84_500)
    );
    assert_eq!(recorded.schedule_se.tax, money("14495.23"));
    assert!(!codes(&recorded).contains(&"social_security_wages_assumed"));
}

/// Half the self-employment tax comes off before the student-loan MAGI, as
/// § 221(b)(2)(C) builds it from AGI.
#[test]
fn half_the_self_employment_tax_lowers_the_modified_agis() {
    let p = params();
    let e = compute(
        &p,
        &scenario(
            r#"{"schema":"estimate-scenario/v1","filing_status":"single",
                "student_loan_interest_paid":"1000",
                "businesses":[{"began":"2025-01-01","gross_receipts":"50000"}]}"#,
        ),
        "2026-12-31",
    );
    let se_half = e.adjustments.self_employment_tax;
    assert!(se_half.is_positive());
    assert_eq!(
        e.adjustments.student_loan_interest.magi,
        dollars(50_000) - se_half
    );
}

/// A Schedule C loss is nonpassive: it offsets wages in full, and the
/// engine names the assumptions behind that.
#[test]
fn a_business_loss_offsets_wages_and_is_named() {
    let p = params();
    let e = compute(
        &p,
        &scenario(
            r#"{"schema":"estimate-scenario/v1","filing_status":"single","wages":"50000",
                "businesses":[{"began":"2025-06-01","costs":[
                  {"date":"2026-02-01","amount":"3000","category":"office"}]}]}"#,
        ),
        "2026-12-31",
    );
    assert_eq!(e.schedule_c.net, dollars(-3_000));
    assert_eq!(e.agi, dollars(47_000));
    assert!(
        codes(&e).contains(&"business_loss_assumed_deductible"),
        "{:?}",
        codes(&e)
    );
    assert!(e.schedule_c.rule_ids().contains(&"schedule_c.loss"));
}

/// A business not yet begun deducts nothing; its pool waits and is named.
#[test]
fn a_business_not_yet_begun_holds_its_start_up_costs() {
    let p = params();
    let e = compute(
        &p,
        &scenario(
            r#"{"schema":"estimate-scenario/v1","filing_status":"single","wages":"50000",
                "businesses":[{"costs":[
                  {"date":"2026-02-01","amount":"3000","category":"advertising"}]}]}"#,
        ),
        "2026-12-31",
    );
    assert_eq!(e.schedule_c.net, Amount::ZERO);
    assert_eq!(e.agi, dollars(50_000));
    assert!(codes(&e).contains(&"business_not_begun"), "{:?}", codes(&e));
}

/// Spouse B's business id that spouse A also uses takes the first free
/// suffix on the joint return, so every id stays unique.
#[test]
fn a_shared_business_id_stays_unique_on_the_joint_return() {
    let s = scenario(
        r#"{"schema":"estimate-scenario/v1","filing_status":"mfj",
            "filing_split":{
              "spouse_a":{"businesses":[{"id":"studio"},{"id":"studio-spouse_b"}]},
              "spouse_b":{"businesses":[{"id":"studio"},{"id":"shop"}]}}}"#,
    );
    let joint = s.filing_split.as_ref().unwrap().combined();
    let ids: Vec<&str> = joint
        .businesses
        .iter()
        .map(|b| b.id.as_deref().unwrap())
        .collect();
    assert_eq!(
        ids,
        ["studio", "studio-spouse_b", "studio-spouse_b2", "shop"]
    );
}

/// On a joint `filing_split`, spouse B's own business is the joint return's
/// spouse's.
#[test]
fn a_split_side_s_business_belongs_to_that_spouse_on_the_joint_return() {
    let s = scenario(
        r#"{"schema":"estimate-scenario/v1","filing_status":"mfj",
            "filing_split":{
              "spouse_a":{"wages":"40000"},
              "spouse_b":{"businesses":[{"began":"2026-01-01","gross_receipts":"1000"}]}}}"#,
    );
    let joint = s.filing_split.as_ref().unwrap().combined();
    assert_eq!(
        joint.businesses[0].owner,
        crate::estimate::business::BusinessOwner::Spouse
    );
    // The joint return counts the spouse's profit once, in line 8 and AGI.
    let p = params();
    let (mfj, _, b) = split_estimates(&p, s.filing_split.as_ref().unwrap(), "2026-12-31");
    assert_eq!(mfj.schedule_c.net, dollars(1_000));
    // 41,000 less half the spouse's self-employment tax: 92.35% of 1,000 is
    // 923.50; 12.4% and 2.9% of it are 114.51 and 26.78; half is 70.65.
    assert_eq!(mfj.agi, money("40929.35"));
    assert_eq!(b.schedule_c.net, dollars(1_000));
}

/// The warnings a business can raise, each from the case that earns it.
#[test]
fn business_warnings_name_each_gap() {
    let p = params();
    let e = compute(
        &p,
        &scenario(
            r#"{"schema":"estimate-scenario/v1","filing_status":"single",
                "businesses":[{"owner":"spouse","began":"2026-01-01","gross_receipts":"20000",
                  "costs":[
                    {"date":"2026-03-01","amount":"6000","category":"organizational"},
                    {"date":"2027-01-15","amount":"100","category":"office"},
                    {"date":"2026-04-01","amount":"900","category":"equipment"}]}]}"#,
        ),
        "2026-12-31",
    );
    let c = codes(&e);
    for code in [
        "business_formation_costs_over_de_minimis",
        "business_costs_after_year",
        "business_spouse_owner_not_joint",
        "business_equipment_not_in_service",
    ] {
        assert!(c.contains(&code), "{code} missing from {c:?}");
    }
    // A profit too small for SE tax owes none: 433.12 × 92.35% is 399.99
    // (433.13 rounds to 400.00, enough).
    let small = compute(
        &p,
        &scenario(
            r#"{"schema":"estimate-scenario/v1","filing_status":"single",
                "businesses":[{"began":"2026-01-01","gross_receipts":"433.12"}]}"#,
        ),
        "2026-12-31",
    );
    assert_eq!(small.schedule_se.tax, Amount::ZERO);
}
