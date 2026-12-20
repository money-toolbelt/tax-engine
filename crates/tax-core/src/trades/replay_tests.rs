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
        // The shared list's malformed row is another test's subject.
        pt.malformed_rows = 0;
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

/// A book whose feeds carry a warning, or whose rows were left out, may be
/// short: it reprices nothing, and the refusal names the provider.
#[test]
fn a_replay_refuses_a_book_that_may_be_short() {
    let book = || {
        let mut pt = provider_trades(&capture("schw", 2026, "2026-08-24")).unwrap();
        pt.missing_feeds.clear();
        pt.absent_feed = None;
        // The shared list's malformed row is another test's subject.
        pt.malformed_rows = 0;
        pt
    };
    let current = scenario(json!({ "schw": "2026-06-30" }));
    assert!(check_replay(&[book()], &current).is_ok());
    let mut warned = book();
    warned.feed_warnings.push(crate::feed_warning::FeedWarning {
        code: "short-read".into(),
        message: "the walk stopped early".into(),
    });
    let mut malformed = book();
    malformed.malformed_rows = 1;
    let mut stateless = book();
    stateless.unknown_state_rows = 2;
    let mut nameless = book();
    nameless.unidentified.rows = 1;
    for short in [warned, malformed, stateless, nameless] {
        let why = check_replay(&[short], &current).unwrap_err();
        assert!(why.to_string().contains("schw"), "{why}");
    }
}

/// Sales the replay found no lot for (an earlier year's capture missing)
/// refuse the repricing of a trade-stamped gain; with no such stamp there
/// is nothing to refuse.
#[test]
fn a_replay_with_unmatched_sales_reprices_nothing() {
    let mut r = crate::estimate::realized::compute(&[], "2026-08-24");
    let current = scenario(json!({ "schw": "2026-06-30" }));
    assert!(check_replayed(&r, &current).is_ok());
    r.unmatched_closes = 2;
    let why = check_replayed(&r, &current).unwrap_err();
    assert!(why.to_string().contains("2 sale(s)"), "{why}");
    let mut unstamped = current.clone();
    unstamped.pulled = None;
    assert!(check_replayed(&r, &unstamped).is_ok());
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
