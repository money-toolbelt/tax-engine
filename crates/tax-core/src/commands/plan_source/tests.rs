use super::*;

fn amt(s: &str) -> Amount {
    Amount::parse(s).unwrap()
}

/// A history on a mount that came back and is not UTF-8 is torn, as the
/// same bytes on a remote are: the store answered.
#[test]
fn a_paystub_history_that_is_not_utf8_is_not_a_failed_read() {
    let dir = tempfile::tempdir().unwrap();
    let store = Store::new(crate::drive::Backend::Mount(dir.path().to_path_buf()));
    let path = dir.path().join(paystubs::rel(2026, "insp"));
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(&path, [0xff, 0xfe, 0x00]).unwrap();
    let raw = json!({
        "federal_withholding_ytd": "100.00",
        "pulled": { "federal_withholding_ytd": { "provider": "insp", "as_of": "2026-10-07" } },
    });
    let anchor = find_anchor(&store, 2026, &raw, Amount::parse("100.00").unwrap());
    let Anchor::Unanchored { status, .. } = anchor else {
        panic!("no stub to anchor on");
    };
    assert_eq!(status, "no_paystub_history");
}

/// Only the paystub read that failed counts as one: a history that is
/// not there, or that holds no stub for the figure, is the store's content.
#[test]
fn only_a_paystub_history_that_did_not_read_is_a_failed_read() {
    let report =
        |status: &str| PlanSource(json!({ "status": status, "note": "why" })).failed_read();
    assert_eq!(report(UNREADABLE).as_deref(), Some("why"));
    for status in [
        "checked",
        "ytd_not_pulled",
        "no_paystub_history",
        "ytd_not_on_a_paystub",
    ] {
        assert_eq!(report(status), None, "{status}");
    }
    assert_eq!(PlanSource(Value::Null).failed_read(), None);
}

/// One bad history costs only itself, as on a remote: the provider beside
/// it still anchors on its stub.
#[test]
fn a_paystub_history_that_is_not_utf8_leaves_the_one_beside_it_readable() {
    let dir = tempfile::tempdir().unwrap();
    let store = Store::new(crate::drive::Backend::Mount(dir.path().to_path_buf()));
    let write = |provider: &str, bytes: &[u8]| {
        let path = dir.path().join(paystubs::rel(2026, provider));
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, bytes).unwrap();
    };
    write("bad", &[0xff, 0xfe, 0x00]);
    write(
        "insp",
        json!({ "schema": paystubs::PAYSTUBS_SCHEMA, "provider": "insp", "year": 2026,
                    "as_of": "2026-10-07", "stubs": [october_stub()] })
        .to_string()
        .as_bytes(),
    );
    let raw = json!({
        "federal_withholding_ytd": "10401.28",
        "pulled": { "federal_withholding_ytd": { "provider": "insp", "as_of": "2026-10-07" } },
    });
    let anchor = find_anchor(&store, 2026, &raw, amt("10401.28"));
    assert!(matches!(anchor, Anchor::Stub { .. }));
}

/// The synthetic semimonthly stub (tests/fixtures/README.md) moved to
/// Oct 5: a $650.08 federal line with a $50 W-4 Step 4(c) extra, its YTD
/// federal $10,401.28.
fn october_stub() -> Value {
    let mut dto: Value = serde_json::from_str(include_str!(
        "../../../tests/fixtures/paycheck/stub-2026.json"
    ))
    .unwrap();
    dto["pay_date"] = json!("2026-10-05");
    dto
}

fn history(stubs: &[Value]) -> Value {
    json!({ "schema": paystubs::PAYSTUBS_SCHEMA, "provider": "insp", "year": 2026,
                "as_of": "2026-10-07", "stubs": stubs })
}

fn anchored(ytd: &str, stubs: &[Value]) -> Anchor {
    anchor_in(
        &history(stubs),
        amt(ytd),
        "insp".into(),
        "2026-10-07".into(),
        "paystubs/2026/insp.json".into(),
    )
}

/// A scenario carrying a hand plan (7 checks × 1,100 + 50) recorded on
/// `recorded_on`, with the YTD pulled from insp.
fn scenario(recorded_on: &str) -> Value {
    let entry = |value: &str| {
        json!({ "value": value, "source": { "kind": "owner", "ref": "stated" },
                    "rationale": "the plan as of then", "recorded_on": recorded_on })
    };
    json!({
        "schema": "estimate-scenario/v1",
        "filing_status": "mfj",
        "federal_withholding_ytd": "10401.28",
        "withholding_plan": { "remaining_checks": 7, "per_check_regular": "1100.00",
                              "per_check_extra": "50" },
        "pulled": { "federal_withholding_ytd": { "provider": "insp", "as_of": "2026-10-07" } },
        "sources": {
            "withholding_plan.remaining_checks": entry("7"),
            "withholding_plan.per_check_regular": entry("1100.00"),
            "withholding_plan.per_check_extra": entry("50"),
        }
    })
}

fn plan_of(raw: &Value) -> WithholdingPlan {
    let s: Scenario = serde_json::from_value(raw.clone()).unwrap();
    s.figures.withholding_plan.unwrap()
}

fn run(raw: &Value, anchor: &Anchor) -> (WithholdingPlan, Value) {
    let params = Params::load(2026).unwrap();
    let read = ReadYear::new(2026, Some(&params));
    check(&plan_of(raw), raw, anchor, read)
}

#[test]
fn a_stale_hand_plan_older_than_the_stub_is_warned_and_replaced() {
    let raw = scenario("2026-09-05");
    let (plan, report) = run(&raw, &anchored("10401.28", &[october_stub()]));
    // The Oct 5 stub leaves 5 checks (Oct 20 … Dec 20), not the 7 the
    // September plan still says; regular = 650.08 − the W-4's 50.
    assert_eq!(plan.remaining_checks, 5);
    assert_eq!(plan.per_check_regular, amt("600.08"));
    assert_eq!(plan.per_check_extra, amt("50"));
    assert_eq!(report["status"], "checked");
    assert_eq!(report["stub"]["pay_date"], "2026-10-05");
    let checks = &report["fields"]["remaining_checks"];
    assert_eq!(checks["status"], "stale");
    assert_eq!(checks["origin"], "paystub");
    assert_eq!(checks["plan"], 7);
    assert_eq!(checks["derived"], 5);
    assert_eq!(report["fields"]["per_check_extra"]["status"], "agrees");
    let warnings = report["warnings"].as_array().unwrap();
    assert_eq!(warnings.len(), 2, "{warnings:?}");
    let w = &warnings[0];
    assert_eq!(w["code"], STALE);
    assert_eq!(w["path"], REMAINING);
    assert_eq!(w["commands"][0], REFRESH);
    assert!(w["commands"][1]
        .as_str()
        .unwrap()
        .starts_with("tax note figure withholding_plan.remaining_checks --value 7.00"));
    let msg = w["message"].as_str().unwrap();
    for part in [
        "is 7",
        "recorded by hand on 2026-09-05",
        "says 5",
        "2026-10-05",
    ] {
        assert!(msg.contains(part), "{part}: {msg}");
    }
    assert_eq!(warnings[1]["path"], REGULAR);
}

#[test]
fn a_hand_plan_newer_than_the_stub_is_kept() {
    // Recorded Oct 10, after the Oct 5 pay date: the owner knows
    // something the paycheck cannot show yet (a raise of the extra on
    // file). Regular still comes from the stub — it agrees on nothing
    // here, but the hand figure is the newer word.
    let mut raw = scenario("2026-10-10");
    raw["withholding_plan"]["per_check_extra"] = json!("400");
    raw["sources"]["withholding_plan.per_check_extra"]["value"] = json!("400");
    let (plan, report) = run(&raw, &anchored("10401.28", &[october_stub()]));
    assert_eq!(plan.remaining_checks, 7);
    assert_eq!(plan.per_check_regular, amt("1100.00"));
    assert_eq!(plan.per_check_extra, amt("400"));
    for name in ["remaining_checks", "per_check_regular", "per_check_extra"] {
        let f = &report["fields"][name];
        assert_eq!(f["status"], "plan_newer", "{name}: {f}");
        assert_eq!(f["origin"], "plan");
    }
    assert_eq!(
        report["fields"]["per_check_extra"]["derived"]["amount"],
        "50.00"
    );
    assert!(report["warnings"].as_array().unwrap().is_empty());
    // A record ON the pay date is not newer than the stub.
    let raw = scenario("2026-10-05");
    let (plan, _) = run(&raw, &anchored("10401.28", &[october_stub()]));
    assert_eq!(plan.remaining_checks, 5);
}

#[test]
fn untrailed_or_pulled_disagreeing_figures_are_stale_and_absent_ones_fill() {
    // No ledger at all: nothing shows the plan is newer than the stub.
    let mut raw = scenario("2026-09-05");
    raw.as_object_mut().unwrap().remove("sources");
    let (plan, report) = run(&raw, &anchored("10401.28", &[october_stub()]));
    assert_eq!(plan.remaining_checks, 5);
    assert_eq!(
        report["fields"]["remaining_checks"]["plan_from"],
        "with no recorded source"
    );
    // A plan carrying only the dial: the stub fills the rest, silently.
    let mut raw = scenario("2026-09-05");
    raw["withholding_plan"] = json!({ "per_check_extra": "50" });
    raw.as_object_mut().unwrap().remove("sources");
    let (plan, report) = run(&raw, &anchored("10401.28", &[october_stub()]));
    assert_eq!(plan.remaining_checks, 5);
    assert_eq!(plan.per_check_regular, amt("600.08"));
    assert_eq!(report["fields"]["remaining_checks"]["status"], "filled");
    assert!(report["fields"]["remaining_checks"]["plan"].is_null());
    assert!(report["warnings"].as_array().unwrap().is_empty());
}

#[test]
fn the_anchor_is_the_stub_whose_ytd_the_figure_is() {
    // The history holds a newer stub, but the YTD figure is the Oct 5
    // one's: the plan counts from Oct 5, not from the newer check.
    let mut newer = october_stub();
    newer["pay_date"] = json!("2026-10-20");
    newer["ytd"]["federal_income_tax"]["amount"] = json!("11051.36");
    let raw = scenario("2026-09-05");
    let (plan, report) = run(
        &raw,
        &anchored("10401.28", &[october_stub(), newer.clone()]),
    );
    assert_eq!(report["stub"]["pay_date"], "2026-10-05");
    assert_eq!(plan.remaining_checks, 5);
    // A YTD no stored stub shows: the plan stands as written.
    let (plan, report) = run(&raw, &anchored("9999.99", &[october_stub(), newer]));
    assert_eq!(report["status"], "ytd_not_on_a_paystub");
    assert_eq!(plan.remaining_checks, 7);
    assert_eq!(
        report["fields"]["remaining_checks"]["status"],
        "not_derived"
    );
    // The field's reason code is the anchor's status.
    assert_eq!(
        report["fields"]["remaining_checks"]["reason"],
        "ytd_not_on_a_paystub"
    );
    assert!(report["warnings"].as_array().unwrap().is_empty());
}

/// A lone stub on the 15th fits the 1st/15th cycle (4 checks left) and
/// the 15th/last-day cycle (5): it calls no hand count stale. The hand
/// 4 stands until a second stored stub settles the cycle — an Oct 1 stub
/// agrees with it, a Sep 30 stub does not.
#[test]
fn an_ambiguous_one_stub_cycle_never_calls_the_plan_stale() {
    let mut stub = october_stub();
    stub["pay_date"] = json!("2026-10-15");
    let mut raw = scenario("2026-09-05");
    raw["withholding_plan"]["remaining_checks"] = json!(4);
    raw["sources"]["withholding_plan.remaining_checks"]["value"] = json!("4");

    let (plan, report) = run(&raw, &anchored("10401.28", &[stub.clone()]));
    assert_eq!(plan.remaining_checks, 4);
    let checks = &report["fields"]["remaining_checks"];
    assert_eq!(checks["status"], "not_derived");
    assert_eq!(checks["origin"], "plan");
    assert_eq!(checks["reason"], "ambiguous_cycle");
    assert!(
        checks["basis"]
            .as_str()
            .unwrap()
            .contains("the next paystub settles it"),
        "{checks}"
    );
    assert!(!report["warnings"]
        .as_array()
        .unwrap()
        .iter()
        .any(|w| w["path"] == REMAINING));

    // An Oct 1 stub stored: the 1st/15th cycle — the hand 4 agrees.
    let mut first = october_stub();
    first["pay_date"] = json!("2026-10-01");
    first["ytd"]["federal_income_tax"]["amount"] = json!("9751.20");
    let (plan, report) = run(&raw, &anchored("10401.28", &[first, stub.clone()]));
    assert_eq!(plan.remaining_checks, 4);
    assert_eq!(report["fields"]["remaining_checks"]["status"], "agrees");
    assert!(report["fields"]["remaining_checks"]["reason"].is_null());

    // A Sep 30 stub stored: the 15th/last-day cycle — 5, the 4 is stale.
    let mut last = october_stub();
    last["pay_date"] = json!("2026-09-30");
    last["ytd"]["federal_income_tax"]["amount"] = json!("9751.20");
    let (plan, report) = run(&raw, &anchored("10401.28", &[last, stub]));
    assert_eq!(plan.remaining_checks, 5);
    assert_eq!(report["fields"]["remaining_checks"]["status"], "stale");
}

/// The front-loaded 401(k) stub on the 15th with no other stored stub:
/// the regular figure would be a step blend over a count the stub cannot
/// state, so a hand per_check_regular (here the blend over 8 checks)
/// stands — not stale — beside the hand count.
#[test]
fn an_ambiguous_count_leaves_a_hand_stepped_regular_standing() {
    let mut stub: Value = serde_json::from_str(include_str!(
        "../../../tests/fixtures/paycheck/front-loaded-401k.json"
    ))
    .unwrap();
    stub["pay_date"] = json!("2026-08-15");
    let mut raw = scenario("2026-07-01");
    raw["federal_withholding_ytd"] = json!("24000.00");
    raw["withholding_plan"] =
        json!({ "remaining_checks": 8, "per_check_regular": "1575.00", "per_check_extra": "0" });
    raw["sources"]["withholding_plan.remaining_checks"]["value"] = json!("8");
    raw["sources"]["withholding_plan.per_check_regular"]["value"] = json!("1575.00");
    raw["sources"]["withholding_plan.per_check_extra"]["value"] = json!("0");
    let (plan, report) = run(&raw, &anchored("24000.00", &[stub]));
    assert_eq!(plan.remaining_checks, 8);
    assert_eq!(plan.per_check_regular, amt("1575.00"));
    for name in ["remaining_checks", "per_check_regular"] {
        let f = &report["fields"][name];
        assert_eq!(f["status"], "not_derived", "{name}: {f}");
        assert_eq!(f["reason"], "ambiguous_cycle", "{name}: {f}");
    }
    assert!(
        report["warnings"].as_array().unwrap().is_empty(),
        "{report}"
    );
}

#[test]
fn a_stub_without_a_w4_extra_keeps_the_plans_extra() {
    let mut stub = october_stub();
    stub.as_object_mut().unwrap().remove("w4");
    let mut raw = scenario("2026-09-05");
    raw["withholding_plan"]["per_check_extra"] = json!("400");
    raw["sources"]["withholding_plan.per_check_extra"]["value"] = json!("400");
    let (plan, report) = run(&raw, &anchored("10401.28", &[stub]));
    // Regular is the federal line less the plan's own extra.
    assert_eq!(plan.per_check_extra, amt("400"));
    assert_eq!(plan.per_check_regular, amt("250.08"));
    assert_eq!(report["fields"]["per_check_extra"]["status"], "not_derived");
    assert_eq!(
        report["fields"]["per_check_extra"]["basis"],
        "the paystub carries no W-4 Step 4(c) line"
    );
}
