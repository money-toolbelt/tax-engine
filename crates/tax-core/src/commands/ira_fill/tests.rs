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
