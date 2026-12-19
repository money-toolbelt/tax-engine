//! A stored trades capture checked before it reprices saved gains
//! ([`check_replay`]), and a capture whose envelope is not its path's.

use super::tests::{store_at, txn_list};
use super::*;

fn capture(provider: &str, year: u16, as_of: &str) -> Value {
    assemble(
        provider,
        year,
        as_of,
        &[("brokerage-transaction-list/v1", txn_list())],
        &[],
    )
}

fn scenario(captures: Value) -> crate::estimate::scenario::Scenario {
    serde_json::from_value(json!({
        "schema": "estimate-scenario/v1",
        "tax_year": 2026,
        "filing_status": "single",
        "short_term_gains": "930.00",
        "pulled": { "short_term_gains": {
            "provider": "trades", "as_of": "2026-06-30", "captures": captures } },
    }))
    .unwrap()
}

/// A capture filed under another year or provider, or with no sources, is
/// torn: it is never read as another book.
#[test]
fn a_capture_not_of_its_path_reads_as_torn() {
    let tmp = tempfile::tempdir().unwrap();
    let store = store_at(tmp.path());
    write(
        &store,
        &rel(2026, "schw"),
        &capture("schw", 2025, "2026-08-24"),
    )
    .unwrap();
    write(
        &store,
        &rel(2026, "etrd"),
        &capture("schw", 2026, "2026-08-24"),
    )
    .unwrap();
    let mut empty = capture("fid", 2026, "2026-08-24");
    empty["sources"] = json!({});
    write(&store, &rel(2026, "fid"), &empty).unwrap();
    let (raw, torn) = read_captures(&store, 2026).unwrap();
    assert!(raw.is_empty(), "{raw:?}");
    assert_eq!(torn.len(), 3, "{torn:?}");
    assert!(valid_envelope(
        &capture("schw", 2026, "2026-08-24"),
        Some(2026),
        "schw"
    ));
}

/// The stored trades reprice saved gains only when every provider the
/// saved figure came from has a capture at least as new, and every book
/// and its history read whole.
#[test]
fn a_replay_needs_every_contributor_whole_and_current() {
    let book = |as_of: &str| {
        let mut pt = provider_trades(&capture("schw", 2026, as_of)).unwrap();
        pt.missing_feeds.clear();
        pt.absent_feed = None;
        pt
    };
    let current = scenario(json!({ "schw": "2026-06-30" }));
    assert!(check_replay(&[book("2026-08-24")], &current).is_ok());
    assert!(check_replay(&[book("2026-06-30")], &current).is_ok());
    let older = check_replay(&[book("2026-05-31")], &current).unwrap_err();
    assert!(older.to_string().contains("schw"), "{older}");
    let gone = scenario(json!({ "schw": "2026-06-30", "rhd": "2026-06-30" }));
    let missing = check_replay(&[book("2026-08-24")], &gone).unwrap_err();
    assert!(missing.to_string().contains("rhd"), "{missing}");
    assert!(check_replay(&[book("2026-08-24")], &scenario(json!({}))).is_err());

    let mut absent = book("2026-08-24");
    absent.absent_feed = Some("option-order-list/v1");
    let why = check_replay(&[absent], &current).unwrap_err();
    assert!(why.to_string().contains("option-order-list/v1"), "{why}");
    let mut torn = book("2026-08-24");
    torn.unreadable_sources = 1;
    assert!(check_replay(&[torn], &current).is_err());
}

/// A provider whose registry names a feed its capture lacks names the
/// first such feed as absent.
#[test]
fn a_capture_missing_a_registered_feed_names_it_absent() {
    let empty = |schema: &str| json!({ "schema": schema, "items": [] });
    let rhd = assemble(
        "rhd",
        2026,
        "2026-08-24",
        &[("transaction-list/v1", empty("transaction-list/v1"))],
        &[],
    );
    let pt = provider_trades(&rhd).unwrap();
    assert_eq!(pt.absent_feed, Some("option-order-list/v1"));
}
