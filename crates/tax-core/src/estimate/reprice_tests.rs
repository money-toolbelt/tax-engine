//! [`reprice_stamped_gains`]: the estimate with only the trade-stamped
//! gains replaced by the stored trades' figures.

use super::*;
use crate::estimate::amount::Amount;
use serde_json::json;

fn scenario(pulled: serde_json::Value) -> scenario::Scenario {
    serde_json::from_value(json!({
        "schema": "estimate-scenario/v1",
        "tax_year": 2026,
        "filing_status": "single",
        "wages": "90000",
        "short_term_gains": "930.00",
        "long_term_gains": "120.00",
        "pulled": pulled,
    }))
    .unwrap()
}

fn stamp(provider: &str) -> serde_json::Value {
    json!({ "provider": provider, "as_of": "2026-06-30",
            "captures": { "schw": "2026-06-30" } })
}

fn realized(short: &str) -> realized::RealizedYtd {
    let mut r = realized::compute(&[], "2026-06-30");
    r.short_term = Amount::parse(short).unwrap();
    r
}

/// A trade-stamped short-term figure takes the trades' value; the
/// long-term figure, entered by hand, stays.
#[test]
fn a_trade_stamped_figure_is_repriced_and_a_hand_entry_kept() {
    let params = params::Params::load(2026).unwrap();
    let s = scenario(json!({ "short_term_gains": stamp("trades") }));
    let base = analyses(&params, &s, "2026-06-30", 2026, &[], None).estimate;
    let repriced = reprice_stamped_gains(&params, &s, &base, &realized("330.00")).unwrap();
    let mut figures = s.figures.clone();
    figures.short_term_gains = Amount::parse("330.00").unwrap();
    let want = compute_as(&params, &figures, base.filing_status, &base.as_of);
    assert_eq!(repriced.balance, want.balance);
    assert!(repriced.balance < base.balance, "less gain, less tax");
}

/// Nothing to price: no stamps, a stamp of another source, or trades that
/// give the figure the scenario already holds.
#[test]
fn an_unchanged_or_unstamped_figure_prices_nothing() {
    let params = params::Params::load(2026).unwrap();
    let r = realized("330.00");
    for s in [
        scenario(serde_json::Value::Null),
        scenario(json!({ "short_term_gains": stamp("document") })),
    ] {
        let base = analyses(&params, &s, "2026-06-30", 2026, &[], None).estimate;
        assert!(reprice_stamped_gains(&params, &s, &base, &r).is_none());
    }
    let s = scenario(json!({ "short_term_gains": stamp("trades") }));
    let base = analyses(&params, &s, "2026-06-30", 2026, &[], None).estimate;
    assert!(reprice_stamped_gains(&params, &s, &base, &realized("930.00")).is_none());
}

/// A trade-stamped figure reconciled since, with a `sources` entry that
/// still describes it, is the owner's: it is kept. An entry that no longer
/// describes the live figure leaves the stamp in charge.
#[test]
fn a_reconciled_figure_is_kept_despite_its_trades_stamp() {
    let params = params::Params::load(2026).unwrap();
    let with_entry = |value: &str| {
        let mut s = scenario(json!({ "short_term_gains": stamp("trades") }));
        s.sources = Some(
            [(
                "short_term_gains".to_string(),
                serde_json::from_value(json!({
                    "value": value,
                    "source": { "kind": "document", "ref": "broker statement" },
                    "rationale": "reconciled",
                    "recorded_on": "2026-07-01"
                }))
                .unwrap(),
            )]
            .into_iter()
            .collect(),
        );
        s
    };
    let r = realized("330.00");
    let kept = with_entry("930.00");
    let base = analyses(&params, &kept, "2026-06-30", 2026, &[], None).estimate;
    assert!(reprice_stamped_gains(&params, &kept, &base, &r).is_none());
    let stale = with_entry("870.00");
    let base = analyses(&params, &stale, "2026-06-30", 2026, &[], None).estimate;
    assert!(reprice_stamped_gains(&params, &stale, &base, &r).is_some());
}
