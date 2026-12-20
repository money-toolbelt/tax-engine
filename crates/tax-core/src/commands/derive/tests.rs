use super::*;
use serde_json::json;

fn paycheck(gross_annual: &str, ytd_gross: &str, ytd_pretax: Option<&str>) -> Value {
    let mut ytd = json!({ "gross_pay": { "amount": ytd_gross, "currency": "USD" } });
    if let Some(p) = ytd_pretax {
        ytd["pretax_deductions"] = json!({ "amount": p, "currency": "USD" });
    }
    json!({
        "schema": "paycheck/v1",
        "ytd": ytd,
        "salary": { "annual": { "amount": gross_annual, "currency": "USD" } }
    })
}

/// `insp_box1_wages` for `year`, with that year's params when this build
/// carries them.
fn box1(dto: &Value, year: u16) -> Option<String> {
    let params = Params::load(year).ok();
    insp_box1_wages(dto, ReadYear::new(year, params.as_ref()))
}

#[test]
fn nets_out_the_pretax_share_of_ytd_pay() {
    // 15,000 pretax of 120,000 YTD gross → 12.5% pretax share; 235,000 gross
    // salary scales to 235,000 × (120,000 − 15,000) / 120,000 = 205,625.
    let dto = paycheck("235000.00", "120000.00", Some("15000.00"));
    assert_eq!(box1(&dto, 2026).as_deref(), Some("205625.00"));
}

#[test]
fn falls_back_to_gross_before_any_ytd_pay() {
    // First pull of a new year: no YTD gross to scale from → the gross salary,
    // exactly the old verbatim lift's behavior.
    let dto = paycheck("235000.00", "0.00", None);
    assert_eq!(box1(&dto, 2026).as_deref(), Some("235000.00"));
}

#[test]
fn absent_pretax_reads_as_no_deferrals_so_box_1_is_gross() {
    // A genuinely deferral-free paycheck (no pretax node) nets to gross.
    let dto = paycheck("235000.00", "120000.00", None);
    assert_eq!(box1(&dto, 2026).as_deref(), Some("235000.00"));
}

#[test]
fn a_negative_pretax_figure_cannot_push_box_1_above_gross() {
    // Defensive: a malformed negative pretax would make YTD taxable exceed
    // gross; the cap holds box-1 at the salary rather than inflating it.
    let dto = paycheck("235000.00", "120000.00", Some("-5000.00"));
    assert_eq!(box1(&dto, 2026).as_deref(), Some("235000.00"));
}

/// The synthetic front-loaded stub (tests/fixtures/README.md): semimonthly
/// $10,000 checks deferring $1,000 to a 401(k) + $500 FSA, $19,000 of the
/// 2026 $24,500 limit deferred by the Aug 20 check (8 checks left).
fn front_loaded() -> Value {
    serde_json::from_str(include_str!(
        "../../../tests/fixtures/paycheck/front-loaded-401k.json"
    ))
    .unwrap()
}

#[test]
fn box_1_stops_the_401k_at_the_annual_limit() {
    // YTD taxable 160,000 − 27,000 = 133,000; 8 checks × (10,000 − 500
    // FSA) = 76,000; minus the 5,500 of 401(k) room left (not the flat
    // 8,000 the per-check rate would project) = 203,500.
    assert_eq!(box1(&front_loaded(), 2026).as_deref(), Some("203500.00"));
    // A year with no params has no limit, and the cap-aware path needs
    // one — it falls back to the YTD ratio: 240,000 × 133,000 / 160,000.
    assert_eq!(
        cap_aware_box1(&front_loaded(), ReadYear::new(2026, None)),
        None,
        "no limit → no cap-aware projection"
    );
    assert_eq!(
        insp_box1_wages(&front_loaded(), ReadYear::new(2026, None)).as_deref(),
        Some("199500.00")
    );
}

#[test]
fn a_prior_year_stub_projects_the_full_year_from_a_zero_deferral_start() {
    // A Dec 20 2025 check read for 2026: none of its YTD belongs to 2026;
    // 24 semimonthly checks × 9,500 − 24 × 1,000 (24,000 fits the limit).
    let mut dto = front_loaded();
    dto["pay_date"] = json!("2025-12-20");
    assert_eq!(box1(&dto, 2026).as_deref(), Some("204000.00"));
    // Without the pay calendar there is only the YTD ratio, which is the old
    // year's: nothing.
    let mut no_calendar = dto.clone();
    no_calendar["salary"]["pay_frequency"] = json!("Quarterly");
    assert_eq!(box1(&no_calendar, 2026), None);
    // A stub from AFTER the tax year describes another year's pay.
    dto["pay_date"] = json!("2027-01-05");
    assert_eq!(box1(&dto, 2026), None);
}

/// What a pull may take of the year before's last check.
#[test]
fn the_year_before_projects_without_its_year_to_date_block() {
    let read = ReadYear::new(2027, None);
    let dated = |date: &str, ytd: &str, current: &str| {
        let mut dto = front_loaded();
        dto["pay_date"] = json!(date);
        for (block, amount) in [("ytd", ytd), ("current", current)] {
            dto[block]["retirement_401k"] = json!({ "amount": amount, "currency": "USD" });
        }
        dto
    };
    let check = dated("2026-12-20", "12000.00", "500.00");
    let projects = |check: &Value| match last_years(check, read) {
        Some(LastYears::Projects { check, dated }) => Some((check, dated)),
        _ => None,
    };
    let (left, date) = projects(&check).unwrap();
    assert_eq!(date, "2026-12-20");
    assert!(left.get("ytd").is_none());
    assert_eq!(left["current"], check["current"]);
    assert!(projects(&dated("2026-12-20", "0.00", "0.00")).is_some());
    // Stopped at the 2026 limit of 24,500, cut short at it, or gone over.
    for (ytd, current) in [
        ("24500.00", "0.00"),
        ("24500.00", "300.00"),
        ("9000.00", "0.00"),
    ] {
        let check = dated("2026-12-20", ytd, current);
        let Some(LastYears::Not(why)) = last_years(&check, read) else {
            panic!("{ytd} {current} projects");
        };
        assert!(why.contains("the 2026 limit of $24500.00"), "{why}");
    }
    for date in ["2027-01-05", "2025-12-20", "2028-01-05", "soon"] {
        assert!(last_years(&dated(date, "0.00", "0.00"), read).is_none());
    }
    assert_eq!(
        of_another_year(&dated("2027-01-05", "0.00", "0.00"), 2027),
        None
    );
    for date in ["2026-12-31", "2028-01-01", "soon"] {
        assert!(of_another_year(&dated(date, "0.00", "0.00"), 2027).is_some());
    }
}

#[test]
fn box_1_falls_back_to_the_ytd_ratio_without_the_current_pretax_line() {
    let mut dto = front_loaded();
    dto["current"]
        .as_object_mut()
        .unwrap()
        .remove("pretax_deductions");
    assert_eq!(box1(&dto, 2026).as_deref(), Some("199500.00"));
}

#[test]
fn w4_status_maps_step_1c_onto_the_withholding_table() {
    let p = W4Status::parse;
    assert_eq!(p("Married filing jointly"), Some(W4Status::Mfj));
    assert_eq!(p("MARRIED"), Some(W4Status::Mfj));
    assert_eq!(
        p("Single or Married filing separately"),
        Some(W4Status::Single)
    );
    assert_eq!(p("Head of household"), Some(W4Status::Hoh));
    assert_eq!(
        p("Married filing jointly or Qualifying surviving spouse"),
        Some(W4Status::Mfj)
    );
    assert_eq!(p("Qualifying surviving spouse"), Some(W4Status::Mfj));
    assert_eq!(p("Widow(er)"), Some(W4Status::Mfj));
    assert_eq!(p("Exempt-ish"), None);
}

#[test]
fn plan_step_prices_the_front_loaded_stub() {
    let p = Params::load(2026).unwrap();
    // Withholding wages 10,000 − 1,500 = 8,500/check (22% band, MFJ):
    // a stopped 1,000 → +220, the 500 partial → +110. 5 × 1,500 +
    // 1,610 + 2 × 1,720 = 12,550 → 1,568.75 a check.
    let read = ReadYear::new(2026, Some(&p));
    match plan_step(&front_loaded(), Amount::from_dollars(1500), read) {
        PlanStep::Stepped { projection, step } => {
            assert_eq!(projection.limit, Amount::from_dollars(24500));
            assert_eq!(projection.ytd_401k, Amount::from_dollars(19000));
            let path = projection.path;
            assert_eq!(
                (path.full_checks, path.capped_checks),
                (5, 2),
                "5 full, 1 partial, 2 capped"
            );
            assert_eq!(step.after, Amount::from_dollars(1720));
            assert_eq!(step.partial_check, Some(Amount::from_dollars(1610)));
            assert_eq!(step.blended, Amount::from_cents(156875));
        }
        _ => panic!("expected a priced step"),
    }
}

#[test]
fn plan_step_says_why_it_cannot_price_or_does_not_step() {
    let p = Params::load(2026).unwrap();
    let read = ReadYear::new(2026, Some(&p));
    let base = Amount::from_dollars(1500);
    // No W-4 block → the step binds but is unpriced, with the reason.
    let mut no_w4 = front_loaded();
    no_w4.as_object_mut().unwrap().remove("w4");
    let unpriced = |dto: &Value| match plan_step(dto, base, read) {
        PlanStep::Unpriced { projection, reason } => {
            assert_eq!(projection.path.capped_checks, 2);
            reason
        }
        _ => panic!("expected unpriced"),
    };
    assert_eq!(unpriced(&no_w4), Unpriced::NoW4);
    assert_eq!(unpriced(&no_w4).code(), "no_w4");
    // Each reason carries its own code: a pre-2020 allowance W-4, an
    // exempt one, and an unmapped status.
    let mut legacy = front_loaded();
    legacy["w4"]["allowances"] = json!(2);
    assert_eq!(unpriced(&legacy).code(), "pre_2020_w4");
    let mut exempt = front_loaded();
    exempt["w4"]["exempt"] = json!(true);
    assert_eq!(unpriced(&exempt).code(), "exempt_w4");
    let mut odd = front_loaded();
    odd["w4"]["filing_status"] = json!("Nonresident alien");
    let reason = unpriced(&odd);
    assert_eq!(reason.code(), "unmapped_w4_filing_status");
    assert!(reason.to_string().contains("Nonresident alien"));
    // Past the limit and still deferring: no ceiling to step at.
    let mut past = front_loaded();
    past["ytd"]["retirement_401k"] = json!({ "amount": "25000.00", "currency": "USD" });
    assert!(matches!(
        plan_step(&past, base, read),
        PlanStep::PastLimit { .. }
    ));
    // Deferral already stopped (no current 401(k) row): flat.
    let mut stopped = front_loaded();
    stopped["current"]
        .as_object_mut()
        .unwrap()
        .remove("retirement_401k");
    assert!(matches!(plan_step(&stopped, base, read), PlanStep::Flat));
    // A limit that does not bind before Dec 31: flat.
    let mut modest = front_loaded();
    modest["ytd"]["retirement_401k"] = json!({ "amount": "10000.00", "currency": "USD" });
    assert!(matches!(plan_step(&modest, base, read), PlanStep::Flat));
}

#[test]
fn no_salary_node_yields_nothing_to_map() {
    let dto = json!({ "schema": "paycheck/v1", "ytd": { "gross_pay": { "amount": "1.00", "currency": "USD" } } });
    assert_eq!(box1(&dto, 2026), None);
}

/// The trades-capture reader end to end through the pure engine: a
/// synthetic capture with one full round trip (buy $1,000 out, sell
/// $1,250 in — newest first, as the provider emits) derives "250.00".
#[test]
fn trades_short_term_gains_computes_realized_from_a_capture() {
    // A synthetic round trip on one provider: buy $1,000 out, sell $1,250
    // in — newest first, as the provider emits — derives 250.00.
    let round_trip = |provider: &str, symbol: &str, open: &str, close: &str| {
        trades::assemble(
            provider,
            2026,
            "2026-08-24",
            &[(
                "brokerage-transaction-list/v1",
                json!({
                    "schema": "brokerage-transaction-list/v1",
                    "items": [
                        { "id": "2", "date": "2026-03-09", "type": "TRADE", "symbol": symbol,
                          "quantity": "-10", "net_amount": { "amount": close, "currency": "USD" },
                          "position_effect": "CLOSING", "status": "VALID" },
                        { "id": "1", "date": "2026-03-02", "type": "TRADE", "symbol": symbol,
                          "quantity": "10", "net_amount": { "amount": open, "currency": "USD" },
                          "position_effect": "OPENING", "status": "VALID" }
                    ]
                }),
            )],
            &[],
        )
    };
    let schw = round_trip("schw", "XYZ", "-1000.00", "1250.00");
    assert_eq!(
        trades_short_term_gains(&[&schw], "2026-08-24").as_deref(),
        Some("250.00")
    );

    // The figure is a HOUSEHOLD aggregate: two providers' captures derive
    // one summed figure in one computation (250 schw + 100 rhd), never a
    // first-provider-wins fill. (The second capture is rhd-shaped — the
    // dispatch is provider-qualified.)
    let other = trades::assemble(
        "rhd",
        2026,
        "2026-08-24",
        &[(
            "transaction-list/v1",
            json!({ "schema": "transaction-list/v1", "items": [
                    { "id": "r2", "date": "2026-04-09", "symbol": "ABCD", "side": "sell",
                      "cumulative_quantity": "5.00000000",
                      "executed_notional": { "amount": "601.00", "currency": "USD" },
                      "fees": { "amount": "0.50", "currency": "USD" }, "state": "filled" },
                    { "id": "r1", "date": "2026-04-02", "symbol": "ABCD", "side": "buy",
                      "cumulative_quantity": "5.00000000",
                      "executed_notional": { "amount": "500.00", "currency": "USD" },
                      "fees": { "amount": "0.50", "currency": "USD" }, "state": "filled" }
                ] }),
        )],
        &[],
    );
    assert_eq!(
        trades_short_term_gains(&[&schw, &other], "2026-08-24").as_deref(),
        Some("350.00")
    );

    // No readable capture → nothing to derive (an impostor entry alone,
    // or an empty set).
    let impostor = json!({ "schema": "other/v1" });
    assert_eq!(trades_short_term_gains(&[&impostor], "2026-08-24"), None);
    assert_eq!(trades_short_term_gains(&[], "2026-08-24"), None);
    assert_eq!(trades_long_term_gains(&[], "2026-08-24"), None);
}

/// A lot held more than a year inside the capture fills
/// `long_term_gains`, not `short_term_gains`: the engine's term splits
/// the one computation between the two readers.
#[test]
fn a_pair_held_more_than_a_year_derives_long_term() {
    let capture = trades::assemble(
        "schw",
        2026,
        "2026-08-24",
        &[(
            "brokerage-transaction-list/v1",
            json!({
                "schema": "brokerage-transaction-list/v1",
                "items": [
                    { "id": "4", "date": "2026-03-09", "type": "TRADE", "symbol": "LNG",
                      "quantity": "-10", "net_amount": { "amount": "1250.00", "currency": "USD" },
                      "position_effect": "CLOSING", "status": "VALID" },
                    { "id": "3", "date": "2026-03-09", "type": "TRADE", "symbol": "SHT",
                      "quantity": "-10", "net_amount": { "amount": "1100.00", "currency": "USD" },
                      "position_effect": "CLOSING", "status": "VALID" },
                    { "id": "2", "date": "2026-03-02", "type": "TRADE", "symbol": "SHT",
                      "quantity": "10", "net_amount": { "amount": "-1000.00", "currency": "USD" },
                      "position_effect": "OPENING", "status": "VALID" },
                    { "id": "1", "date": "2025-03-02", "type": "TRADE", "symbol": "LNG",
                      "quantity": "10", "net_amount": { "amount": "-1000.00", "currency": "USD" },
                      "position_effect": "OPENING", "status": "VALID" }
                ]
            }),
        )],
        &[],
    );
    assert_eq!(
        trades_long_term_gains(&[&capture], "2026-08-24").as_deref(),
        Some("250.00")
    );
    assert_eq!(
        trades_short_term_gains(&[&capture], "2026-08-24").as_deref(),
        Some("100.00")
    );
}

#[test]
fn per_check_regular_subtracts_the_dial_and_floors_at_zero() {
    let dto = json!({
        "schema": "paycheck/v1",
        "current": { "federal_income_tax": { "amount": "1500.00", "currency": "USD" } }
    });
    // total 1,500 − extra 400 = 1,100 regular.
    let feed = per_check_regular(&dto, Amount::from_dollars(400)).unwrap();
    assert_eq!(feed.amount, Amount::from_dollars(1100));
    assert!(!feed.floored);
    assert_eq!(feed.check_total, Amount::from_dollars(1500));
    // A dial claiming more extra than the whole check floors at zero and
    // says so — the plan needs a human look, not a negative figure.
    let feed = per_check_regular(&dto, Amount::from_dollars(1600)).unwrap();
    assert_eq!(feed.amount, Amount::ZERO);
    assert!(feed.floored);
    // No current-check line → nothing to derive.
    assert!(per_check_regular(&json!({ "schema": "paycheck/v1" }), Amount::ZERO).is_none());
}

/// The synthetic semimonthly stub (tests/fixtures/README.md): a $650.08
/// federal line carrying a $50 W-4 Step 4(c) extra.
fn stub_2026() -> Value {
    serde_json::from_str(include_str!(
        "../../../tests/fixtures/paycheck/stub-2026.json"
    ))
    .unwrap()
}

fn y2026() -> (Params, u16) {
    (Params::load(2026).unwrap(), 2026)
}

#[test]
fn the_stub_plan_splits_the_federal_line_on_the_w4_extra() {
    let (params, year) = y2026();
    let read = ReadYear::new(year, Some(&params));
    let mut dto = stub_2026();
    dto["pay_date"] = json!("2026-10-05");
    // The plan's own extra (400) is NOT subtracted: the stub's W-4 says
    // what the check withheld as extra.
    let plan = stub_plan(&dto, read, Amount::from_dollars(400));
    let checks = plan.remaining_checks.as_ref().unwrap();
    assert_eq!(checks.count, 5);
    assert_eq!(checks.cycle, "semimonthly, paydays the 5th and the 20th");
    assert_eq!(plan.w4_extra, Some(Amount::from_dollars(50)));
    let regular = plan.regular.as_ref().unwrap();
    assert!(regular.extra_from_w4);
    assert_eq!(regular.feed.check_total, Amount::parse("650.08").unwrap());
    assert_eq!(regular.per_check(), Amount::parse("600.08").unwrap());

    // A stub without the Step 4(c) line falls back to the plan's extra.
    dto["w4"]
        .as_object_mut()
        .unwrap()
        .remove("additional_federal_withholding");
    let plan = stub_plan(&dto, read, Amount::from_dollars(400));
    assert_eq!(plan.w4_extra, None);
    let regular = plan.regular.unwrap();
    assert!(!regular.extra_from_w4);
    assert_eq!(regular.per_check(), Amount::parse("250.08").unwrap());
}

#[test]
fn the_stub_plan_says_why_it_has_no_count() {
    let (params, year) = y2026();
    let read = ReadYear::new(year, Some(&params));
    let mut dto = stub_2026();
    dto["salary"]["pay_frequency"] = json!("Quarterly");
    let no_count = |dto: &Value, read: ReadYear| {
        stub_plan(dto, read, Amount::ZERO)
            .remaining_checks
            .err()
            .unwrap()
    };
    let why = no_count(&dto, read);
    assert_eq!(why.code(), "unmodeled_frequency");
    assert!(why.to_string().contains("`Quarterly`"), "{why}");
    dto.as_object_mut().unwrap().remove("pay_date");
    let why = no_count(&dto, read);
    assert_eq!(why, NoCount::NoPayDate);
    assert_eq!(why.code(), "no_pay_date");
    assert_eq!(why.to_string(), "no pay_date on the paystub");
    let mut old = stub_2026();
    old["pay_date"] = json!("2024-12-20");
    let why = no_count(&old, read);
    assert_eq!(why.code(), "predates_year");
    assert!(why.to_string().contains("predates tax year 2026"), "{why}");
}

/// One semimonthly stub on the 15th fits the 1st/15th cycle (4 checks
/// after Oct 15) and the 15th/last-day cycle (5): the plan's count
/// refuses it. A stored stub on the other payday settles either way.
#[test]
fn a_one_stub_semimonthly_15th_is_ambiguous_until_the_history_settles_it() {
    let (params, year) = y2026();
    let mut dto = stub_2026();
    dto["pay_date"] = json!("2026-10-15");
    let why = stub_plan(&dto, ReadYear::new(year, Some(&params)), Amount::ZERO)
        .remaining_checks
        .err()
        .unwrap();
    assert_eq!(why.code(), "ambiguous_cycle");
    let text = why.to_string();
    for part in [
        "2026-10-15",
        "paydays the 15th and the last day leaves 5 checks",
        "paydays the 1st and the 15th leaves 4",
    ] {
        assert!(text.contains(part), "{part}: {text}");
    }

    let with = |dates: &[Civil]| {
        let read = ReadYear {
            pay_dates: dates,
            ..ReadYear::new(year, Some(&params))
        };
        stub_plan(&dto, read, Amount::ZERO)
            .remaining_checks
            .ok()
            .unwrap()
    };
    // An Oct 1 stub stored: the 1st/15th cycle, 4 checks left.
    let left = with(&[(2026, 10, 1)]);
    assert_eq!(left.count, 4);
    assert_eq!(
        left.cycle,
        "semimonthly, paydays the 1st and the 15th (read from 2 stored paystubs)"
    );
    // A Sep 30 stub stored: the 15th/last-day cycle, 5 left.
    let left = with(&[(2026, 9, 30)]);
    assert_eq!(left.count, 5);
    assert_eq!(
        left.cycle,
        "semimonthly, paydays the 15th and the last day (read from 2 stored paystubs)"
    );
    // The box-1 projection reads the same count from the same history.
    let read = ReadYear {
        pay_dates: &[(2026, 10, 1)],
        ..ReadYear::new(year, Some(&params))
    };
    assert_eq!(deferral_projection(&dto, read).unwrap().remaining, 4);
    // No 401(k) step on this stub: the regular line does not depend on
    // the count, so it stands even while the count is ambiguous.
    let plan = stub_plan(&dto, ReadYear::new(year, Some(&params)), Amount::ZERO);
    assert_eq!(
        plan.regular.unwrap().per_check(),
        Amount::parse("600.08").unwrap()
    );
}

/// The front-loaded 401(k) stub on Aug 15 with no history: the limit
/// binds, so per_check_regular would blend the step over the remaining
/// checks — 9 on the 15th/last-day reading, 8 on the 1st/15th. The plan
/// states neither the count nor the blend; box 1 still projects on the
/// first reading. A stored Jul 31 stub settles it and the blend returns.
#[test]
fn a_stepped_blend_over_an_ambiguous_count_is_not_derived() {
    let (params, year) = y2026();
    let mut dto = front_loaded();
    dto["pay_date"] = json!("2026-08-15");
    let read = ReadYear::new(year, Some(&params));
    let plan = stub_plan(&dto, read, Amount::ZERO);
    assert_eq!(
        plan.remaining_checks.as_ref().err().unwrap().code(),
        "ambiguous_cycle"
    );
    let why = plan.regular.err().unwrap();
    assert_eq!(why.code(), "ambiguous_cycle");
    assert!(matches!(why, NoRegular::AmbiguousStep(_)));
    let text = why.to_string();
    assert!(text.contains("blends the step-up"), "{text}");
    assert!(text.contains("the next paystub settles it"), "{text}");
    assert_eq!(deferral_projection(&dto, read).unwrap().remaining, 9);

    let settled = ReadYear {
        pay_dates: &[(2026, 7, 31)],
        ..read
    };
    let plan = stub_plan(&dto, settled, Amount::ZERO);
    assert_eq!(plan.remaining_checks.as_ref().unwrap().count, 9);
    let regular = plan.regular.unwrap();
    assert!(matches!(regular.step, PlanStep::Stepped { .. }));
}

/// The 401(k)-limit step rides in the same derivation the pull fill and
/// the estimate's plan check share.
#[test]
fn the_stub_plan_carries_the_401k_limit_step() {
    let (params, year) = y2026();
    let read = ReadYear::new(year, Some(&params));
    let plan = stub_plan(&front_loaded(), read, Amount::ZERO);
    assert_eq!(plan.remaining_checks.as_ref().unwrap().count, 8);
    let regular = plan.regular.unwrap();
    assert!(matches!(regular.step, PlanStep::Stepped { .. }));
    assert_eq!(regular.feed.amount, Amount::from_dollars(1500));
    assert_eq!(regular.per_check(), Amount::parse("1568.75").unwrap());
}

/// The months before the oldest stored stub read as `at` reads any date
/// before it: the stub's YTD less the regular checks paid since.
#[test]
fn month_ends_before_the_oldest_stub_are_back_projected() {
    let stub = |frequency: Option<&str>| {
        let mut s = json!({
            "schema": "paycheck/v1",
            "pay_date": "2026-03-30",
            "gross_pay": { "amount": "5000.00", "currency": "USD" },
            "current": { "pretax_deductions": { "amount": "0.00", "currency": "USD" } },
            "ytd": {
                "gross_pay": { "amount": "30000.00", "currency": "USD" },
                "pretax_deductions": { "amount": "0.00", "currency": "USD" }
            },
            "salary": {
                "annual": { "amount": "120000.00", "currency": "USD" },
                "per_check": { "amount": "5000.00", "currency": "USD" }
            }
        });
        if let Some(f) = frequency {
            s["salary"]["pay_frequency"] = json!(f);
        }
        s
    };
    let read = ReadYear::new(2026, None);
    let a = |s: &str| Amount::parse(s).unwrap();
    // Semimonthly on the 15th and 30th: Feb 15, Feb 28, Mar 15 and Mar 30
    // come after January 31; Mar 15 and Mar 30 after February 28.
    let known = stub(Some("SemiMonthly"));
    let curve = PayCurve::new(&[&known], read).unwrap();
    assert_eq!(
        curve.month_ends_before_oldest(PayLine::Wages),
        Ok(vec![a("10000.00"), a("20000.00")])
    );
    let (jan, basis) = curve.at((2026, 1, 31), PayLine::Wages).unwrap();
    assert_eq!((jan, basis), (a("10000.00"), PayBasis::BackProjected));
    // No cadence: the calendar cannot count the checks, and says so.
    let unknown = stub(None);
    let err = PayCurve::new(&[&unknown], read)
        .unwrap()
        .month_ends_before_oldest(PayLine::Wages)
        .unwrap_err();
    assert!(err.contains("pay frequency"), "{err}");
}

// ------------------------------------------- Additional Medicare Tax

/// A synthetic stub: YTD gross, 401(k), FSA (their sum is the pretax
/// total) and Medicare tax, paid on `pay_date`.
fn medicare_stub(pay_date: &str, gross: &str, k401: &str, fsa: &str, medicare: &str) -> Value {
    let money = |a: &str| json!({ "amount": a, "currency": "USD" });
    let pretax = (Amount::parse(k401).unwrap() + Amount::parse(fsa).unwrap())
        .money()
        .amount;
    json!({
        "schema": "paycheck/v1",
        "pay_date": pay_date,
        "ytd": {
            "gross_pay": money(gross),
            "retirement_401k": money(k401),
            "fsa_contributions": money(fsa),
            "pretax_deductions": money(&pretax),
            "medicare_tax": money(medicare)
        }
    })
}

fn medicare_read(dto: &Value) -> Option<AdditionalMedicareRead> {
    let params = Params::load(2026).ok();
    additional_medicare_read(dto, ReadYear::new(2026, params.as_ref()))
}

fn medicare_fill(dto: &Value) -> Option<String> {
    let params = Params::load(2026).ok();
    paycheck_additional_medicare(dto, ReadYear::new(2026, params.as_ref()))
}

#[test]
fn under_200k_of_medicare_wages_withholds_nothing() {
    // 150,000 gross, 2,000 FSA: 148,000 Medicare wages × 1.45% = 2,146.
    let dto = medicare_stub("2026-07-15", "150000.00", "15000.00", "2000.00", "2146.00");
    let r = medicare_read(&dto).unwrap();
    assert_eq!(r.medicare_wages, Amount::parse("148000").unwrap());
    assert_eq!(r.expected, Amount::ZERO);
    assert_eq!(medicare_fill(&dto).as_deref(), Some("0.00"));
}

#[test]
fn crossing_200k_mid_year_withholds_exactly_0_9_percent_of_the_excess() {
    // Gross past the threshold; the 401(k) stays in Medicare wages and the
    // FSA does not. Withheld: 1.45% of those wages plus 0.9% of the excess.
    let dto = medicare_stub("2026-11-15", "231000.00", "23000.00", "5000.00", "3511.00");
    let r = medicare_read(&dto).unwrap();
    assert_eq!(r.medicare_wages, Amount::parse("226000").unwrap());
    assert_eq!(r.expected, Amount::parse("234").unwrap());
    assert_eq!(medicare_fill(&dto).as_deref(), Some("234.00"));
}

#[test]
fn a_section_125_deduction_reduces_the_base_but_a_401k_does_not() {
    // 210,000 gross with a 6,000 FSA: Medicare wages 204,000, so the
    // excess is 4,000 → 36.00 — not the 90.00 gross alone would give.
    // The 20,000 401(k) stays in the base.
    let dto = medicare_stub("2026-12-15", "210000.00", "20000.00", "6000.00", "2994.00");
    let r = medicare_read(&dto).unwrap();
    assert_eq!(r.medicare_wages, Amount::parse("204000").unwrap());
    assert_eq!(medicare_fill(&dto).as_deref(), Some("36.00"));
}

#[test]
fn a_rounding_residual_under_the_line_reads_as_zero() {
    // 148,000 Medicare wages: 2,146.00 exactly; the checks' per-check
    // rounding left the stub 0.37 over it.
    let dto = medicare_stub("2026-07-15", "150000.00", "15000.00", "2000.00", "2146.37");
    assert_eq!(
        medicare_read(&dto).unwrap().residual,
        Amount::from_cents(37)
    );
    assert_eq!(medicare_fill(&dto).as_deref(), Some("0.00"));
}

#[test]
fn past_the_line_with_nothing_above_1_45_percent_is_not_found() {
    // 225,000 Medicare wages taxed at 1.45% only: the employer did not
    // withhold, or the surtax sits on another row — no figure.
    let dto = medicare_stub("2026-11-15", "230000.00", "23000.00", "5000.00", "3262.50");
    assert_eq!(
        medicare_read(&dto).unwrap().outcome,
        AdditionalMedicareOutcome::NotFound
    );
    assert_eq!(medicare_fill(&dto), None);
    let params = Params::load(2026).ok();
    let read = ReadYear::new(2026, params.as_ref());
    assert_eq!(
        additional_medicare_warning(&dto, read).map(|(c, _)| c),
        Some("additional_medicare_not_found")
    );
}

#[test]
fn a_base_the_stub_does_not_reconcile_with_fills_nothing() {
    // 148,000 derived wages, but Medicare tax is 1.45% of 150,000: the
    // pretax row is not a § 125 item, so the base is wrong.
    let dto = medicare_stub("2026-07-15", "150000.00", "15000.00", "2000.00", "2175.00");
    assert_eq!(
        medicare_read(&dto).unwrap().outcome,
        AdditionalMedicareOutcome::Unreconciled
    );
    assert_eq!(medicare_fill(&dto), None);
}

#[test]
fn a_stub_from_another_year_reads_nothing() {
    let dto = medicare_stub("2025-12-31", "250000.00", "20000.00", "0.00", "4000.00");
    assert_eq!(medicare_read(&dto), None);
}
