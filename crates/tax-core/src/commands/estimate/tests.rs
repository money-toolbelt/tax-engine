use super::*;
use crate::drive::{Backend, MemoryRoot};

/// A `not_ported` rental projection is a warning; any other status is not.
#[test]
fn a_not_ported_projection_is_a_warning() {
    let report = json!({ "status": "not_ported", "notes": ["the ledgers are stored"] });
    assert_eq!(
        not_ported_warning(&report),
        Some(json!({
            "code": "rental_projection_not_ported",
            "message": "the ledgers are stored",
        }))
    );
    assert_eq!(not_ported_warning(&json!({ "status": "projected" })), None);
}

/// A note the readers recorded reaches the estimate's warnings once, and
/// one another warning already carries is not repeated.
#[test]
fn a_left_out_capture_is_a_warning() {
    let store = Store::new(Backend::new(MemoryRoot::new(Vec::new())));
    let mut warnings = Vec::new();
    left_out_warnings(&store, &mut warnings);
    assert!(warnings.is_empty());

    store.note("positions/2026-06-01/vgd.json is of another login".to_string());
    store.note("trades/2026/vgd.json is of another login".to_string());
    let mut warnings = vec![json!({
        "code": "realized_unreadable",
        "message": "left out: vgd (trades/2026/vgd.json is of another login)",
    })];
    left_out_warnings(&store, &mut warnings);
    assert_eq!(warnings.len(), 2, "{warnings:?}");
    assert!(store.take_notes().is_empty(), "taken once");
    assert_eq!(warnings[1]["code"], "capture_left_out");
    assert_eq!(
        warnings[1]["message"],
        "positions/2026-06-01/vgd.json is of another login"
    );
}

/// An owner's figure is a recorded source, or a value at the top level or
/// in either spouse block that no pull stamp claims.
#[test]
fn a_figure_is_owned_unless_a_pull_stamps_it() {
    const F: &str = "private_activity_bond_interest";
    let cases = [
        (json!({}), false),
        (json!({ F: "10.00" }), true),
        (json!({ F: "10.00", "pulled": { F: {} } }), false),
        (json!({ "sources": { F: {} } }), true),
        (
            json!({ "filing_split": { "spouse_a": { F: "10.00" } } }),
            true,
        ),
        (
            json!({ "filing_split": { "spouse_b": { F: "10.00" } } }),
            true,
        ),
        (
            json!({ "filing_split": { "spouse_b": { F: "10.00" } },
                    "pulled": { "filing_split.spouse_b.private_activity_bond_interest": {} } }),
            false,
        ),
        (
            json!({ "filing_split": { "taxpayer": { F: "10.00" } } }),
            false,
        ),
    ];
    for (raw, owned) in cases {
        assert_eq!(figure_owned(&raw, F), owned, "{raw}");
    }
}

/// The added `realized` fields as JSON, value by value, on an invented
/// book with a sale replaced inside 30 days (ABC), a short sale (XYZ) and
/// a § 1256 index option (SPXW), so a swapped or misnamed column fails.
/// By hand:
/// - ABC: 800 − 1,000 is a 200 loss, disallowed and carried into the
///   June 10 shares (basis 850 + 200); they sell for 1,100, a 50 gain.
/// - XYZ: sold short for 1,200 and covered for 950, a 250 short gain.
/// - SPXW: bought for 400, sold for 900, a 500 gain, 40% short (200) and
///   60% long (300).
#[test]
fn the_added_realized_fields_carry_each_column() {
    let scenario = json!({
        "schema": "estimate-scenario/v1", "filing_status": "single", "wages": "90000"
    });
    let root = MemoryRoot::new(vec![
        (
            "estimates/2026-scenario.json".to_string(),
            scenario.to_string(),
        ),
        (
            "trades/2026/schw.json".to_string(),
            include_str!("../../../tests/fixtures/realized/schw-breakdown.json").to_string(),
        ),
    ]);
    let out = estimate(&Store::new(Backend::new(root)), 2026, "2026-10-31").unwrap();
    let realized = &out["realized"];
    let sales = |proceeds: &str, cost: &str, gain: &str, wash: &str, deferred: &str| {
        json!({ "proceeds": proceeds, "cost_basis": cost, "gain": gain,
                "wash_disallowed": wash, "loss_deferred": deferred })
    };
    let none = sales("0.00", "0.00", "0.00", "0.00", "0.00");
    let mut index = sales("900.00", "400.00", "500.00", "0.00", "0.00");
    index["short_term_gain"] = json!("200.00");
    index["long_term_gain"] = json!("300.00");

    let books = realized["breakdown"].as_array().unwrap();
    assert_eq!(books.len(), 1, "{}", realized["breakdown"]);
    let book = &books[0];
    assert_eq!(book["book"], "schw");
    assert_eq!(
        book["short_term"],
        sales("3100.00", "3000.00", "300.00", "200.00", "200.00")
    );
    assert_eq!(book["long_term"], none);
    assert_eq!(book["section_1256"], index);
    let symbols = book["symbols"].as_array().unwrap();
    assert_eq!(symbols.len(), 3, "{}", book["symbols"]);
    let abc = &symbols[0];
    assert_eq!(abc["symbol"], "ABC");
    assert_eq!(
        abc["short_term"],
        sales("1900.00", "2050.00", "50.00", "200.00", "200.00")
    );
    assert_eq!(abc["section_1256"], Value::Null);
    let spx = &symbols[1];
    assert!(spx["symbol"].as_str().unwrap().starts_with("SPXW"), "{spx}");
    assert_eq!(spx["short_term"], none);
    assert_eq!(spx["section_1256"], index);
    let xyz = &symbols[2];
    assert_eq!(xyz["symbol"], "XYZ");
    assert_eq!(
        xyz["short_term"],
        sales("1200.00", "950.00", "250.00", "0.00", "0.00")
    );

    let months = realized["by_month"].as_array().unwrap();
    assert_eq!(months.len(), 12);
    let month = |m: usize| {
        let v = &months[m - 1];
        (
            v["short_term"].as_str().unwrap(),
            v["long_term"].as_str().unwrap(),
            v["wash_disallowed"].as_str().unwrap(),
        )
    };
    assert_eq!(month(4), ("250.00", "0.00", "0.00"));
    assert_eq!(month(5), ("200.00", "300.00", "0.00"));
    assert_eq!(month(6), ("0.00", "0.00", "200.00"));
    assert_eq!(month(8), ("50.00", "0.00", "0.00"));
    for m in [1, 2, 3, 7, 9, 10, 11, 12] {
        assert_eq!(month(m), ("0.00", "0.00", "0.00"), "month {m}");
    }
    assert_eq!(realized["short_term"]["amount"], "500.00");
    assert_eq!(realized["long_term"]["amount"], "300.00");
}

fn registered(cli: &str, kind: &str, forms: &[&str]) -> crate::store::Entity {
    crate::store::Entity {
        id: cli.into(),
        name: format!("{cli} (sample)"),
        kind: kind.into(),
        expected_forms: forms.iter().map(|f| f.to_string()).collect(),
        aliases: vec![],
        exclude_tokens: vec![],
        status: "active".into(),
        years_seen: vec![],
        source_cli: Some(cli.into()),
        source_profile: None,
        former_source_profiles: Vec::new(),
        notes: None,
        ein: None,
        owner: None,
        taxpayer_share: None,
        property: None,
        account: None,
    }
}

/// Each kind of income is checked on its own: a feed that reads dividends
/// but no interest is short of interest only, and one that reads both is
/// short of nothing.
#[test]
fn investment_coverage_checks_each_kind_of_income_independently() {
    let entities: Vec<_> = ["m1f", "sfi", "rhd"]
        .into_iter()
        .map(|cli| registered(cli, "brokerage", &["1099-DIV", "1099-INT"]))
        .collect();
    let warnings = investment_coverage(&entities);
    let missing = |cli: &str| {
        warnings
            .iter()
            .find(|w| w["code"] == "investment_capture_gap" && w["provider"] == cli)
            .map(|w| w["missing"].clone())
    };
    assert_eq!(missing("sfi"), Some(json!(["dividends"])));
    assert_eq!(missing("m1f"), Some(json!(["interest"])));
    assert_eq!(missing("rhd"), None);
}

/// A provider with no trade or income feed (`brk`, registered nowhere) is
/// short of every figure its forms carry, and says harvested amounts alone
/// prove no loss. A property manager's 1099 is no brokerage's, and a
/// closed entity is not checked.
#[test]
fn a_provider_with_no_feed_is_short_of_its_tax_figures() {
    let mut closed = registered("schw", "brokerage", &["1099-B"]);
    closed.status = "closed".into();
    let entities = [
        registered("rpmfl", "property", &["1099"]),
        registered("brk", "brokerage", &["1099-B", "1099-INT", "1099-DIV"]),
        closed,
    ];
    let warnings = investment_coverage(&entities);
    assert_eq!(warnings.len(), 1, "{warnings:?}");
    let w = &warnings[0];
    assert_eq!(w["provider"], "brk");
    assert_eq!(
        w["missing"],
        json!([
            "realized gains and losses after wash sales",
            "dividends",
            "interest"
        ])
    );
    assert!(w["message"]
        .as_str()
        .unwrap()
        .ends_with("Harvest activity amounts alone do not establish losses."));
}

/// wfr's tax lots are its realized gains, so only its income is short, and
/// the harvest sentence is left out.
#[test]
fn wealthfronts_lots_are_its_gains() {
    let warnings = investment_coverage(&[registered(
        "wfr",
        "brokerage",
        &["1099-B", "1099-INT", "1099-DIV"],
    )]);
    assert_eq!(warnings.len(), 1, "{warnings:?}");
    assert_eq!(warnings[0]["missing"], json!(["dividends", "interest"]));
    assert!(!warnings[0]["message"].as_str().unwrap().contains("Harvest"));
}

/// The split names a rental ledger the reader left out in its caveats, as
/// the estimate names it in its warnings.
#[test]
fn the_split_names_a_left_out_capture() {
    let scenario = json!({
        "schema": "estimate-scenario/v1", "filing_status": "mfj", "wages": "90000",
        "schedule_e": [{ "property": "unit b", "rents": "1200" }],
        "filing_split": { "spouse_a": { "wages": "60000" }, "spouse_b": { "wages": "30000" } }
    });
    let root = MemoryRoot::new(vec![
        (
            "estimates/2026-scenario.json".to_string(),
            scenario.to_string(),
        ),
        (
            "rental/2026/sample.json".to_string(),
            json!({ "schema": "tax-rental/v2", "provider": "sample" }).to_string(),
        ),
    ]);
    let store = Store::new(Backend::new(root));
    store.note("a note from before the split".to_string());
    let out = split(&store, 2026, "2026-06-30").unwrap();
    let left: Vec<&str> = out["caveats"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|c| c["code"] == "capture_left_out")
        .map(|c| c["message"].as_str().unwrap())
        .collect();
    assert_eq!(left.len(), 1, "{out}");
    assert!(
        left[0].starts_with("rental/2026/sample.json"),
        "{}",
        left[0]
    );
}

/// With tax-exempt interest, no private-activity figure and no trades, an
/// income capture that does not read is named: the private-activity check
/// could not read it, and the AMT is not read as having no preference there.
#[test]
fn an_unread_income_capture_leaves_the_private_activity_unchecked() {
    let scenario = json!({
        "schema": "estimate-scenario/v1", "filing_status": "single", "wages": "90000",
        "tax_exempt_interest": "500"
    });
    let root = MemoryRoot::new(vec![
        (
            "estimates/2026-scenario.json".to_string(),
            scenario.to_string(),
        ),
        ("income/2026/rhd.json".to_string(), "{ torn".to_string()),
    ]);
    let out = estimate(&Store::new(Backend::new(root)), 2026, "2026-06-30").unwrap();
    let w: Vec<&Value> = out["warnings"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|w| w["code"] == "amt_private_activity_not_checked")
        .collect();
    assert_eq!(w.len(), 1, "{}", out["warnings"]);
    let message = w[0]["message"].as_str().unwrap();
    assert!(message.contains("income/2026/rhd.json"), "{message}");
    assert!(
        message.contains("tax pull --year 2026 --only income --provider rhd --force"),
        "{message}"
    );
}

/// An income capture that reads but does not add up (rhd's without its
/// dividend feed) is named with the problem, never read as no
/// private-activity interest.
#[test]
fn income_that_does_not_add_up_leaves_the_private_activity_unchecked() {
    let scenario = json!({
        "schema": "estimate-scenario/v1", "filing_status": "single", "wages": "90000",
        "tax_exempt_interest": "500"
    });
    let interest_only = json!({
        "schema": crate::income::INCOME_SCHEMA, "provider": "rhd", "year": 2026,
        "as_of": "2026-09-10",
        "sources": { "interest-list/v1": { "schema": "interest-list/v1", "items": [] } }
    });
    let root = MemoryRoot::new(vec![
        (
            "estimates/2026-scenario.json".to_string(),
            scenario.to_string(),
        ),
        (
            "income/2026/rhd.json".to_string(),
            interest_only.to_string(),
        ),
    ]);
    let out = estimate(&Store::new(Backend::new(root)), 2026, "2026-10-31").unwrap();
    let w: Vec<&Value> = out["warnings"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|w| w["code"] == "amt_private_activity_not_checked")
        .collect();
    assert_eq!(w.len(), 1, "{}", out["warnings"]);
    let message = w[0]["message"].as_str().unwrap();
    assert!(message.contains("dividend-list/v1"), "{message}");
}

/// Another login's income capture is named with its own reason, not as a
/// file that does not read: the pull that would overwrite it is not
/// offered.
#[test]
fn another_logins_income_leaves_the_private_activity_unchecked_with_why() {
    let tmp = tempfile::tempdir().unwrap();
    let store = Store::new(Backend::Mount(tmp.path().to_path_buf()));
    let entity = json!({ "id": "e0", "name": "Sample", "kind": "brokerage",
                         "source_cli": "rhd", "source_profile": "home" });
    store
        .save_entities(vec![serde_json::from_value(entity).unwrap()])
        .unwrap();
    let scenario = json!({
        "schema": "estimate-scenario/v1", "filing_status": "single", "wages": "90000",
        "tax_exempt_interest": "500"
    });
    let capture = json!({
        "schema": crate::income::INCOME_SCHEMA, "provider": "rhd", "year": 2026,
        "as_of": "2026-09-10", "profile": "gone",
        "sources": {
            "interest-list/v1": { "schema": "interest-list/v1", "items": [] },
            "dividend-list/v1": { "schema": "dividend-list/v1", "items": [] }
        }
    });
    store
        .backend()
        .write_file("estimates/2026-scenario.json", &scenario.to_string())
        .unwrap();
    store
        .backend()
        .write_file("income/2026/rhd.json", &capture.to_string())
        .unwrap();
    let out = estimate(&store, 2026, "2026-10-31").unwrap();
    let w: Vec<&Value> = out["warnings"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|w| w["code"] == "amt_private_activity_not_checked")
        .collect();
    assert_eq!(w.len(), 1, "{}", out["warnings"]);
    let message = w[0]["message"].as_str().unwrap();
    assert!(message.contains("gone"), "{message}");
    assert!(!message.contains("--force"), "{message}");
    assert!(!message.contains("does not parse"), "{message}");
}

/// A household whose saved short-term gain the trades fill stamped, and
/// one schw capture newer than the stamp: `stamped` stamps the gain,
/// `warned` puts a feed warning on the capture's list, `orphan` adds a
/// sale of shares no capture shows bought (an earlier year's capture
/// missing).
fn replay_household(stamped: bool, warned: bool, orphan: bool) -> Value {
    let tmp = tempfile::tempdir().unwrap();
    let store = Store::new(Backend::Mount(tmp.path().to_path_buf()));
    let mut scenario = json!({
        "schema": "estimate-scenario/v1", "filing_status": "single", "wages": "90000",
        "short_term_gains": "930.00"
    });
    if stamped {
        scenario["pulled"] = json!({ "short_term_gains": {
            "provider": "trades", "as_of": "2026-06-30",
            "captures": { "schw": "2026-06-30" } } });
    }
    store
        .backend()
        .write_file("estimates/2026-scenario.json", &scenario.to_string())
        .unwrap();
    let row = |date: &str, qty: &str, net: &str, effect: &str| {
        json!({ "id": format!("{date}-XYZ"), "date": date, "type": "TRADE",
                "symbol": "XYZ", "quantity": qty,
                "net_amount": { "amount": net, "currency": "USD" },
                "position_effect": effect, "status": "VALID" })
    };
    let mut list = json!({
        "schema": "brokerage-transaction-list/v1",
        "items": [
            row("2026-02-03", "10", "-1000.00", "OPENING"),
            row("2026-05-04", "-10", "1412.35", "CLOSING"),
        ]
    });
    if orphan {
        list["items"].as_array_mut().unwrap().push(
            json!({ "id": "2026-05-11-ABC", "date": "2026-05-11", "type": "TRADE",
                          "symbol": "ABC", "quantity": "-5",
                          "net_amount": { "amount": "612.45", "currency": "USD" },
                          "position_effect": "CLOSING", "status": "VALID" }),
        );
    }
    if warned {
        list["warnings"] = json!([{ "code": "short-read", "message": "the walk stopped early" }]);
    }
    let capture = crate::trades::assemble(
        "schw",
        2026,
        "2026-08-24",
        &[("brokerage-transaction-list/v1", list)],
        &[],
    );
    crate::trades::write(&store, &crate::trades::rel(2026, "schw"), &capture).unwrap();
    estimate(&store, 2026, "2026-10-31").unwrap()
}

/// The command publishes the recalculation from a whole capture (less gain
/// than saved, so less tax), refuses it with a warning from a short one,
/// and says nothing of a replay when no gain is trade-stamped.
#[test]
fn the_estimate_reprices_a_stamped_gain_only_from_a_whole_capture() {
    let unavailable = |out: &Value| {
        out["warnings"]
            .as_array()
            .unwrap()
            .iter()
            .any(|w| w["code"] == "trade_replay_unavailable")
    };
    let whole = replay_household(true, false, false);
    assert_eq!(whole["realized"]["short_term"]["amount"], "412.35");
    let change = &whole["realized"]["recalculation"]["balance_change"]["amount"];
    assert!(
        change.as_str().unwrap().starts_with('-'),
        "{}",
        whole["realized"]
    );
    assert!(!unavailable(&whole), "{}", whole["warnings"]);

    let short = replay_household(true, true, false);
    assert!(short["realized"]["recalculation"].is_null());
    assert!(unavailable(&short), "{}", short["warnings"]);

    let unstamped = replay_household(false, true, false);
    assert!(unstamped["realized"]["recalculation"].is_null());
    assert!(!unavailable(&unstamped), "{}", unstamped["warnings"]);

    // A whole capture whose replay leaves a sale without a lot: refused
    // after the replay.
    let orphan = replay_household(true, false, true);
    assert_eq!(orphan["realized"]["unmatched_closes"], 1);
    assert!(orphan["realized"]["recalculation"].is_null());
    assert!(unavailable(&orphan), "{}", orphan["warnings"]);
}

/// A brokerage's plain 1099 counts as all three forms: realized gains,
/// dividends and interest.
#[test]
fn a_brokerages_plain_1099_expects_every_figure() {
    let warnings = investment_coverage(&[registered("brk", "brokerage", &["1099"])]);
    assert_eq!(warnings.len(), 1, "{warnings:?}");
    assert_eq!(
        warnings[0]["missing"],
        json!([
            "realized gains and losses after wash sales",
            "dividends",
            "interest"
        ])
    );
}

/// Each `realized.history` entry says why its lot history stops:
/// `missing_stale` for an earlier Wealthfront capture taken on or before
/// its year's last day, `missing_unreadable` for one that does not read,
/// neither for a year with no capture. The three causes print apart.
#[test]
fn the_history_entry_prints_its_gap_cause() {
    const CLOSED: &str = "closed-tax-lot-list/v1";
    const OPEN: &str = "open-tax-lot-list/v1";
    let lot = json!({ "account_id": "ACCT-XXXX-0001", "account_type": "JOINT",
        "symbol": "ZZZZ", "acquired": "2025-03-03", "quantity": "1", "cost_basis": "100.00" });
    let mut sold = lot.clone();
    sold["closed"] = json!("2026-02-02");
    sold["proceeds"] = json!("120.00");
    let capture = |year: u16, as_of: &str, closed: Vec<Value>, open: Vec<Value>| {
        crate::trades::assemble(
            "wfr",
            year,
            as_of,
            &[
                (CLOSED, json!({ "schema": CLOSED, "items": closed })),
                (OPEN, json!({ "schema": OPEN, "items": open })),
            ],
            &[],
        )
        .to_string()
    };
    let history = |earlier: Option<String>| {
        let mut files = vec![
            (
                "estimates/2026-scenario.json".to_string(),
                json!({ "schema": "estimate-scenario/v1", "tax_year": 2026,
                    "filing_status": "single" })
                .to_string(),
            ),
            (
                "trades/2026/wfr.json".to_string(),
                capture(2026, "2026-12-31", vec![sold.clone()], vec![]),
            ),
        ];
        if let Some(text) = earlier {
            files.push(("trades/2025/wfr.json".to_string(), text));
        }
        let store = Store::new(Backend::new(MemoryRoot::new(files)));
        let v = estimate(&store, 2026, "2026-12-31").unwrap();
        let entry = v["realized"]["history"]
            .as_array()
            .and_then(|h| h.iter().find(|e| e["provider"] == "wfr"))
            .cloned()
            .unwrap_or_else(|| panic!("a wfr history entry: {}", v["realized"]));
        (
            entry["missing_year"].clone(),
            entry["missing_stale"].clone(),
            entry["missing_unreadable"].clone(),
        )
    };
    let early = capture(2025, "2025-06-30", vec![], vec![lot.clone()]);
    assert_eq!(
        history(Some(early)),
        (json!(2025), json!(true), json!(false))
    );
    assert_eq!(
        history(Some("{ torn".to_string())),
        (json!(2025), json!(false), json!(true))
    );
    let after = capture(2025, "2026-01-05", vec![], vec![lot]);
    assert_eq!(
        history(Some(after)),
        (json!(2024), json!(false), json!(false))
    );
}
