use super::*;
use serde_json::json;

/// A synthetic `net-worth/v1` asset snapshot — obvious dummy values;
/// each account is `(number, type, total)`.
pub(crate) fn snapshot(provider: &str, as_of: &str, accounts: &[(&str, &str, &str)]) -> Value {
    let rows: Vec<Value> = accounts
        .iter()
        .map(|(n, t, total)| {
            json!({
                "account_number": n,
                "type": t,
                "total": { "amount": total, "currency": "USD" },
            })
        })
        .collect();
    json!({
        "schema": positions::POSITION_SCHEMA,
        "provider": provider,
        "as_of": as_of,
        "kind": "asset",
        "sources": { "net-worth/v1": { "accounts": rows } },
    })
}

pub(crate) fn designate(provider: &str, account: &str, role: AccountRole) -> AccountDesignation {
    AccountDesignation {
        provider: provider.into(),
        account: account.into(),
        role,
        label: None,
        overflow_to_emergency: false,
    }
}

/// A bank with checking + savings, a robo with two cash accounts and
/// two investment accounts, a brokerage.
pub(crate) fn household() -> Vec<Value> {
    vec![
        snapshot(
            "sfi",
            "2026-10-10",
            &[
                ("TEST-1", "checking", "1000.00"),
                ("TEST-2", "savings", "2000.00"),
            ],
        ),
        snapshot(
            "wfr",
            "2026-10-11",
            &[
                ("TEST-3", "PERSONAL_CASH", "300.00"),
                ("TEST-4", "JOINT_CASH", "700.00"),
                ("TEST-5", "JOINT", "9000.00"),
                ("TEST-6", "INDIVIDUAL", "4000.00"),
            ],
        ),
        snapshot("rhd", "2026-10-11", &[("TEST-7", "individual", "5000.00")]),
    ]
}

#[test]
fn without_designations_every_cash_account_is_emergency_cash() {
    let d = derive(&household(), &[], &[], "2026-10-12", &[]);
    assert_eq!(d.cash, Amount::from_dollars(4000));
    assert_eq!(d.reserve, Amount::ZERO);
    assert!(d.unclassified.is_empty());
    let (as_of, captures) = dates(d.cash_components());
    assert_eq!(as_of.as_deref(), Some("2026-10-10"));
    // rhd is read (none of it is cash) but dates nothing.
    assert_eq!(
        captures.keys().cloned().collect::<Vec<_>>(),
        vec!["sfi", "wfr"]
    );
}

#[test]
fn roles_split_the_accounts_between_the_figures_and_never_share_one() {
    let designations = [
        designate("wfr", "JOINT_CASH", AccountRole::TaxReserve),
        designate("wfr", "TEST-6", AccountRole::Goal),
    ];
    let d = derive(&household(), &[], &[], "2026-10-12", &designations);
    // Bank 3,000 + the other robo cash 300; the reserve is out of it.
    assert_eq!(d.cash, Amount::from_dollars(3300));
    assert_eq!(d.reserve, Amount::from_dollars(700));
    assert!(d.unresolved().is_empty());
    let wfr = d.components.iter().find(|c| c.provider == "wfr").unwrap();
    let placed: Vec<&str> = wfr.accounts.iter().map(|a| a.placement.as_str()).collect();
    assert_eq!(
        placed,
        [
            "emergency (undesignated cash)",
            "tax_reserve",
            "not cash",
            "goal"
        ]
    );
    // A designation can make an invested account emergency money.
    let d = derive(
        &household(),
        &[],
        &[],
        "2026-10-12",
        &[designate("wfr", "JOINT", AccountRole::Emergency)],
    );
    assert_eq!(d.cash, Amount::from_dollars(13000));
}

/// m1-cli 0.2.0 splits M1's Invest line into its accounts: each is
/// invested (never cash), the Earn line stays cash, and an account can
/// be designated by the name it carries, in any case.
#[test]
fn m1fs_split_net_worth_is_classified_and_designated_by_name() {
    let snap: Value = serde_json::from_str(include_str!(
        "../../tests/fixtures/positions/m1f-ira-snapshot-by-account.json"
    ))
    .unwrap();
    let d = derive(std::slice::from_ref(&snap), &[], &[], "2026-10-28", &[]);
    assert!(d.unclassified.is_empty(), "{:?}", d.unclassified);
    assert_eq!(d.cash, Amount::from_dollars(1000));
    let d = derive(
        &[snap],
        &[],
        &[],
        "2026-10-28",
        &[designate("m1f", "taxable (sample)", AccountRole::Emergency)],
    );
    assert!(d.unresolved().is_empty());
    assert_eq!(d.cash, Amount::from_dollars(8950));
}

/// M1 could not price two open accounts (an IRA and a joint account),
/// and the capture's Invest remainder, 0.01, is all they hold together:
/// a designated one reads as $0.00, and a larger remainder still leaves
/// its designation unresolved.
#[test]
fn a_designated_m1f_account_its_capture_proves_empty_reads_zero() {
    use crate::ira_positions::tests::{m1f_unpriced, m1f_unpriced_remainder};
    let snap = m1f_unpriced("2026-10-10");
    let designations = [designate("m1f", "Sample Joint", AccountRole::TaxReserve)];
    let d = derive(
        std::slice::from_ref(&snap),
        &[],
        &[],
        "2026-10-12",
        &designations,
    );
    assert!(d.unresolved().is_empty() && d.unclassified.is_empty());
    assert_eq!(
        (d.cash, d.reserve),
        (Amount::from_dollars(1000), Amount::ZERO)
    );
    assert_eq!(
        d.designations[0].result,
        Ok(("2026-10-10".into(), Amount::ZERO))
    );
    let zeroed: Vec<&Account> = d.components[0]
        .accounts
        .iter()
        .filter(|a| a.unpriced_bound.is_some())
        .collect();
    assert_eq!(zeroed.len(), 1);
    assert_eq!(zeroed[0].account_number.as_deref(), Some("acct-5555"));
    assert_eq!(zeroed[0].placement, Placement::TaxReserve);
    assert_eq!(zeroed[0].unpriced_bound, Some(Amount::from_cents(1)));
    // Undesignated, the unpriced accounts are invested: in neither
    // figure, with nothing to prove.
    let d = derive(std::slice::from_ref(&snap), &[], &[], "2026-10-12", &[]);
    assert!(d.unclassified.is_empty());
    assert!(d.components[0]
        .accounts
        .iter()
        .all(|a| a.unpriced_bound.is_none()));
    assert_eq!(d.cash, Amount::from_dollars(1000));
    // Over the tolerance the designation does not resolve.
    let over = m1f_unpriced_remainder(Some("50.00"));
    let d = derive(&[over], &[], &[], "2026-10-31", &designations);
    let why = d.unresolved()[0].result.clone().unwrap_err();
    assert!(
        why.contains("`m1f` `Sample Joint` has no readable balance"),
        "{why}"
    );
}

#[test]
fn an_unknown_undesignated_type_is_named_never_counted() {
    let snaps = [snapshot(
        "sfi",
        "2026-10-10",
        &[
            ("TEST-1", "checking", "1000.00"),
            ("TEST-2", "certificate", "500.00"),
        ],
    )];
    let d = derive(&snaps, &[], &[], "2026-10-12", &[]);
    assert_eq!(d.cash, Amount::from_dollars(1000));
    assert_eq!(d.unclassified.len(), 1);
    assert_eq!(
        d.unclassified[0].account_type.as_deref(),
        Some("certificate")
    );
    assert_eq!(d.unclassified[0].total.as_deref(), Some("500.00"));
    // Designating it places it.
    let d = derive(
        &snaps,
        &[],
        &[],
        "2026-10-12",
        &[designate("sfi", "certificate", AccountRole::Goal)],
    );
    assert!(d.unclassified.is_empty());
}

#[test]
fn a_classifying_provider_without_accounts_is_named() {
    let mut snap = snapshot("m1f", "2026-10-10", &[]);
    snap["sources"]["net-worth/v1"] = json!({ "total": { "amount": "1.00", "currency": "USD" } });
    let d = derive(&[snap], &[], &[], "2026-10-12", &[]);
    assert_eq!(d.unclassified.len(), 1);
    assert!(d.unclassified[0].reason.contains("no accounts"));
}

#[test]
fn a_designation_that_names_no_single_account_is_reported() {
    let missing = derive(
        &household(),
        &[],
        &[],
        "2026-10-12",
        &[designate("wfr", "TRUST", AccountRole::Goal)],
    );
    let why = missing.unresolved()[0].result.clone().unwrap_err();
    assert!(why.contains("no `wfr` account `TRUST`"), "{why}");
    let uncaptured = derive(
        &household(),
        &[],
        &[],
        "2026-10-12",
        &[designate("m1f", "Invest", AccountRole::Goal)],
    );
    assert!(uncaptured.unresolved()[0]
        .result
        .clone()
        .unwrap_err()
        .contains("no captured position"));
    let snaps = [snapshot(
        "wfr",
        "2026-10-11",
        &[
            ("TEST-3", "JOINT_CASH", "1.00"),
            ("TEST-4", "JOINT_CASH", "2.00"),
        ],
    )];
    let ambiguous = derive(
        &snaps,
        &[],
        &[],
        "2026-10-12",
        &[designate("wfr", "JOINT_CASH", AccountRole::TaxReserve)],
    );
    assert!(ambiguous.unresolved()[0]
        .result
        .clone()
        .unwrap_err()
        .contains("account number"));
    // By number it resolves.
    let numbered = derive(
        &snaps,
        &[],
        &[],
        "2026-10-12",
        &[designate("wfr", "TEST-4", AccountRole::TaxReserve)],
    );
    assert_eq!(numbered.reserve, Amount::from_dollars(2));
    assert_eq!(numbered.cash, Amount::from_dollars(1));
    // Two designations of one account: both fail.
    let twice = derive(
        &snaps,
        &[],
        &[],
        "2026-10-12",
        &[
            designate("wfr", "TEST-4", AccountRole::TaxReserve),
            designate("wfr", "TEST-4", AccountRole::Goal),
        ],
    );
    assert_eq!(twice.unresolved().len(), 2);
}

#[test]
fn a_capture_past_its_cadence_is_stale_with_its_age() {
    let snaps = [
        snapshot("sfi", "2026-09-01", &[("TEST-1", "savings", "1000.00")]),
        snapshot("wfr", "2026-10-11", &[("TEST-3", "JOINT_CASH", "10.00")]),
    ];
    let d = derive(&snaps, &[], &[], "2026-10-12", &[]);
    let stale: Vec<&Component> = d.cash_components().filter(|c| c.stale()).collect();
    assert_eq!(stale.len(), 1);
    assert_eq!(stale[0].provider, "sfi");
    assert_eq!(stale[0].age_days, Some(41));
    assert_eq!(stale[0].threshold_days, 14);
}

#[test]
fn the_provider_vocabularies_classify_their_known_types() {
    assert_eq!(sfi_class("checking"), Some(AccountClass::Cash));
    assert_eq!(sfi_class("brokerage"), None);
    assert_eq!(wfr_class("JOINT_CASH"), Some(AccountClass::Cash));
    assert_eq!(wfr_class("ROTH_IRA"), Some(AccountClass::NotCash));
    assert_eq!(wfr_class("PERSONAL_STOCK"), Some(AccountClass::NotCash));
    assert_eq!(wfr_class("JOINT_STOCK"), Some(AccountClass::NotCash));
    assert_eq!(wfr_class("SOMETHING_NEW"), None);
    assert_eq!(m1f_class("Earn"), Some(AccountClass::Cash));
    assert_eq!(m1f_class("Borrow"), Some(AccountClass::NotCash));
    assert_eq!(m1f_class("Crypto"), None);
    // m1-cli 0.2.0 splits the Invest line into its accounts, each typed
    // in the family spelling: invested, none of them cash.
    for t in [
        "ira_traditional",
        "ira_roth",
        "ira_sep",
        "individual",
        "joint",
    ] {
        assert_eq!(m1f_class(t), Some(AccountClass::NotCash), "{t}");
    }
}

#[test]
fn a_fully_designated_snapshot_from_an_unregistered_provider_is_named() {
    // Every row is claimed by a designation; the provider has no cash rule.
    let snap = snapshot(
        "zzsample",
        "2026-10-10",
        &[("SAMPLE-1", "savings", "500.00")],
    );
    let d = derive(
        &[snap],
        &[],
        &[],
        "2026-10-12",
        &[designate("zzsample", "SAMPLE-1", AccountRole::Emergency)],
    );
    assert_eq!(d.cash, Amount::ZERO);
    assert_eq!(d.unclassified.len(), 1, "{:?}", d.unclassified);
    assert_eq!(d.unclassified[0].provider, "zzsample");
    let why = d.unresolved()[0].result.clone().unwrap_err();
    assert!(
        why.contains("not a provider the position registry carries"),
        "{why}"
    );
}

#[test]
fn an_unknown_types_reason_names_what_the_household_can_do() {
    let snap = snapshot("sfi", "2026-10-10", &[("SAMPLE-1", "brokerage", "500.00")]);
    let d = derive(&[snap], &[], &[], "2026-10-12", &[]);
    let reason = &d.unclassified[0].reason;
    assert!(reason.contains("not supported yet"), "{reason}");
    assert!(reason.contains("`savings.accounts`"), "{reason}");
    assert!(!reason.contains("crate::"), "{reason}");
}

#[test]
fn a_left_out_capture_makes_the_figures_incomplete() {
    let left_out = [positions::LeftOut {
        provider: "sfi".into(),
        as_of: "2026-10-10".into(),
        why: positions::LeftOutWhy::Unparsed,
    }];
    let snaps = [snapshot(
        "wfr",
        "2026-10-11",
        &[("TEST-3", "PERSONAL_CASH", "300.00")],
    )];
    let d = derive(
        &snaps,
        &left_out,
        &[],
        "2026-10-12",
        &[designate("sfi", "TEST-2", AccountRole::TaxReserve)],
    );
    // wfr still counts; sfi is named, and its designation does not resolve.
    assert_eq!(d.cash, Amount::from_dollars(300));
    assert_eq!(d.unclassified.len(), 1);
    assert_eq!(d.unclassified[0].provider, "sfi");
    assert!(d.unclassified[0].reason.contains("left out"));
    let why = d.unresolved()[0].result.clone().unwrap_err();
    assert!(why.contains("does not parse"), "{why}");
    // A loan servicer holds no cash: its left-out capture is not named here.
    let debt = [positions::LeftOut {
        provider: "nlnt".into(),
        ..left_out[0].clone()
    }];
    assert!(derive(&snaps, &debt, &[], "2026-10-12", &[])
        .unclassified
        .is_empty());
    // A closed provider's money has left: excluded, not incomplete.
    let closed = [crate::ira_positions::tests::entity("sfi", None, "closed")];
    let d = derive(
        &snaps,
        &left_out,
        &closed,
        "2026-10-12",
        &[designate("sfi", "TEST-2", AccountRole::TaxReserve)],
    );
    assert!(d.unclassified.is_empty(), "{:?}", d.unclassified);
    assert_eq!(d.excluded[0].0, "sfi");
    let why = d.unresolved()[0].result.clone().unwrap_err();
    assert!(why.contains("entity is closed"), "{why}");
}

#[test]
fn a_warned_feed_is_carried_on_its_component() {
    let mut snap = snapshot("sfi", "2026-10-10", &[("SAMPLE-1", "savings", "500.00")]);
    snap["sources"]["net-worth/v1"]["warnings"] = json!([
        { "code": "short-read", "message": "one account could not be read" }
    ]);
    let d = derive(&[snap], &[], &[], "2026-10-12", &[]);
    let warned: Vec<_> = d.warned().collect();
    assert_eq!(warned.len(), 1);
    assert_eq!(warned[0].provider, "sfi");
    assert_eq!(
        d.components[0].warned,
        warned.into_iter().cloned().collect::<Vec<_>>()
    );
}

#[test]
fn an_offline_feeds_own_date_dates_its_component() {
    // Pulled on 2026-10-10, but the feed serves an import of 2026-08-01.
    let mut snap = snapshot("sfi", "2026-10-10", &[("SAMPLE-1", "savings", "500.00")]);
    snap["sources"]["net-worth/v1"]["as_of"] = json!("2026-08-01");
    let d = derive(
        &[snap],
        &[],
        &[],
        "2026-10-12",
        &[designate("sfi", "SAMPLE-1", AccountRole::Emergency)],
    );
    let c = &d.components[0];
    assert_eq!((c.as_of.as_str(), c.age_days), ("2026-08-01", Some(72)));
    assert!(c.stale());
    assert_eq!(
        d.designations[0].result,
        Ok(("2026-08-01".to_string(), Amount::from_dollars(500)))
    );
}
