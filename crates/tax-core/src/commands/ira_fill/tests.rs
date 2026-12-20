use super::*;
use crate::drive::Backend;

/// A store holding `files` (path, text) under a temporary mount.
fn store_with(files: &[(&str, String)]) -> (tempfile::TempDir, Store) {
    let tmp = tempfile::tempdir().unwrap();
    let store = Store::new(Backend::Mount(tmp.path().to_path_buf()));
    for (rel, text) in files {
        store.backend().write_file(rel, text).unwrap();
    }
    (tmp, store)
}

/// An invented etrd capture pulled on `dir` whose account list is as of
/// `data` (an offline import's own date).
fn etrd_at(dir: &str, data: &str) -> String {
    let mut accounts: Value = serde_json::from_str(include_str!(
        "../../../tests/fixtures/brokerage/etrd-accounts.json"
    ))
    .unwrap();
    accounts["as_of"] = json!(data);
    positions::assemble(
        "etrd",
        dir,
        PositionKind::Asset,
        &[("brokerage-account-list/v1", accounts)],
    )
    .to_string()
}

/// Two pulls after December 31: the first serves an October import, the
/// second the December 31 one. The second is read, by its figures' date.
#[test]
fn the_year_end_capture_is_chosen_by_its_figures_date() {
    let (_tmp, store) = store_with(&[
        (
            "positions/2027-01-03/etrd.json",
            etrd_at("2027-01-03", "2026-10-01"),
        ),
        (
            "positions/2027-01-20/etrd.json",
            etrd_at("2027-01-20", "2026-12-31"),
        ),
    ]);
    let dated = positions::dated(&store, None).unwrap();
    let caps = year_end_snapshots(&store, &dated, &[], 2026).unwrap();
    assert!(caps.unreadable.is_empty(), "{:?}", caps.unreadable);
    assert_eq!(caps.snapshots.len(), 1);
    assert_eq!(positions::data_as_of(&caps.snapshots[0]), "2026-12-31");
    store.take_notes();
}

/// A torn capture in the year-end window is chosen over a readable one from
/// before December 31, and is left out with why, never read from the older
/// one in its place.
#[test]
fn a_torn_year_end_capture_is_left_out_with_why() {
    let (_tmp, store) = store_with(&[
        (
            "positions/2026-12-20/etrd.json",
            etrd_at("2026-12-20", "2026-12-20"),
        ),
        ("positions/2027-01-02/etrd.json", "{ torn".to_string()),
    ]);
    let dated = positions::dated(&store, None).unwrap();
    let caps = year_end_snapshots(&store, &dated, &[], 2026).unwrap();
    assert!(caps.snapshots.is_empty());
    assert_eq!(caps.unreadable.len(), 1);
    let l = &caps.unreadable[0];
    assert_eq!(
        (l.provider.as_str(), l.as_of.as_str()),
        ("etrd", "2027-01-02")
    );
    assert!(
        matches!(l.why, positions::LeftOutWhy::Unparsed),
        "{:?}",
        l.why
    );
    store.take_notes();
}

/// A newer capture the reader cannot read is passed over for an older one
/// that reads, and handed on to be named.
#[test]
fn a_newer_unreadable_capture_is_handed_on_as_passed_over() {
    let (_tmp, store) = store_with(&[
        (
            "positions/2026-06-01/etrd.json",
            etrd_at("2026-06-01", "2026-06-01"),
        ),
        (
            "positions/2026-11-02/etrd.json",
            json!({ "schema": "tax-position/v2", "provider": "etrd" }).to_string(),
        ),
    ]);
    let dated = positions::dated(&store, None).unwrap();
    let caps = year_end_snapshots(&store, &dated, &[], 2026).unwrap();
    assert_eq!(caps.snapshots.len(), 1);
    assert_eq!(caps.passed_over.len(), 1);
    let l = &caps.passed_over[0];
    assert_eq!(l.as_of, "2026-11-02");
    assert!(
        matches!(l.why, positions::LeftOutWhy::OtherVersion(_)),
        "{:?}",
        l.why
    );
    store.take_notes();
}

/// The estimate's warnings for `owners` over `files`, as codes and
/// messages.
fn warned(files: &[(&str, String)], scenario: Value, owners: &[IraOwner]) -> Vec<(String, String)> {
    let (_tmp, store) = store_with(files);
    let out = estimate_warning(&store, &scenario, 2026, "2027-02-01", owners);
    store.take_notes();
    out.iter()
        .map(|w| {
            (
                w["code"].as_str().unwrap().to_string(),
                w["message"].as_str().unwrap().to_string(),
            )
        })
        .collect()
}

#[test]
fn no_owner_asks_for_no_check() {
    let files = [("positions/2027-01-02/etrd.json", "{ torn".to_string())];
    assert!(warned(&files, json!({}), &[]).is_empty());
}

#[test]
fn designations_that_do_not_read_leave_the_accounts_unchecked() {
    let w = warned(
        &[],
        json!({ "ira": { "accounts": "every one" } }),
        &[IraOwner::Taxpayer],
    );
    assert_eq!(w.len(), 1, "{w:?}");
    assert_eq!(w[0].0, "ira_accounts_unchecked");
    assert!(w[0].1.contains("ira.accounts is not a list"), "{}", w[0].1);
}

/// A torn year-end capture is named with the remedy for a lost dated
/// file: restore it, or state the value by hand. The next pull does not
/// replace it.
#[test]
fn a_torn_year_end_capture_names_its_own_remedy() {
    let files = [
        (
            "positions/2026-12-20/etrd.json",
            etrd_at("2026-12-20", "2026-12-20"),
        ),
        ("positions/2027-01-02/etrd.json", "{ torn".to_string()),
    ];
    let w = warned(&files, json!({}), &[IraOwner::Taxpayer]);
    assert_eq!(w.len(), 1, "{w:?}");
    assert_eq!(w[0].0, "ira_accounts_unchecked");
    assert!(
        w[0].1.contains("positions/2027-01-02/etrd.json"),
        "{}",
        w[0].1
    );
    assert!(
        w[0].1.contains("restore the file from a copy"),
        "{}",
        w[0].1
    );
    assert!(w[0].1.contains("ira.<owner>.year_end_value"), "{}", w[0].1);
}

/// A newer capture passed over for an older one that reads leaves the
/// accounts only it holds unchecked, and is named so.
#[test]
fn a_passed_over_capture_leaves_the_accounts_unchecked() {
    let files = [
        (
            "positions/2026-06-01/etrd.json",
            etrd_at("2026-06-01", "2026-06-01"),
        ),
        (
            "positions/2026-11-02/etrd.json",
            json!({ "schema": "tax-position/v2", "provider": "etrd" }).to_string(),
        ),
    ];
    let w = warned(&files, json!({}), &[IraOwner::Spouse]);
    let unchecked: Vec<&(String, String)> = w
        .iter()
        .filter(|(c, _)| c == "ira_accounts_unchecked")
        .collect();
    assert_eq!(unchecked.len(), 1, "{w:?}");
    assert!(
        unchecked[0]
            .1
            .contains("nearer December 31 than the one read"),
        "{}",
        unchecked[0].1
    );
    assert!(
        unchecked[0].1.contains("positions/2026-11-02/etrd.json"),
        "{}",
        unchecked[0].1
    );
}

/// A retirement account whose registration names no IRA type the reader
/// knows is named, since it may be a traditional IRA line 6 needs.
#[test]
fn an_account_of_unknown_type_is_named() {
    let mut accounts: Value = serde_json::from_str(include_str!(
        "../../../tests/fixtures/brokerage/etrd-accounts.json"
    ))
    .unwrap();
    accounts["as_of"] = json!("2026-12-31");
    accounts["items"][1]["registration"] = json!("SAMPLEPLAN");
    accounts["items"][1]["type"] = json!("SAMPLEPLAN");
    let capture = positions::assemble(
        "etrd",
        "2027-01-02",
        PositionKind::Asset,
        &[("brokerage-account-list/v1", accounts)],
    )
    .to_string();
    let w = warned(
        &[("positions/2027-01-02/etrd.json", capture)],
        json!({}),
        &[IraOwner::Taxpayer],
    );
    assert!(
        w.iter()
            .any(|(c, m)| c == "ira_account_type_unknown" && m.contains("SAMPLEPLAN")),
        "{w:?}"
    );
}
