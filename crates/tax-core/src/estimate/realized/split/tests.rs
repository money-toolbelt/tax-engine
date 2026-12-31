use super::*;

#[test]
fn a_ratio_is_derived_from_the_legs_when_none_is_stated() {
    // 2,100 old shares into 52 whole new ones and cash: 1-for-40.
    assert_eq!(
        derive_ratio(2_100_000_000, 52_000_000, true),
        Ratio::of(1, 40)
    );
    // 100 into 300, no cash: 3-for-1.
    assert_eq!(
        derive_ratio(100_000_000, 300_000_000, false),
        Ratio::of(3, 1)
    );
    // 10 into 15: 3-for-2.
    assert_eq!(derive_ratio(10_000_000, 15_000_000, false), Ratio::of(3, 2));
    // Nothing small explains 7 into 1,000,003 exactly.
    assert_eq!(derive_ratio(7_000_000, 1_000_003_000_000, false), None);
}

#[test]
fn a_ratio_rounds_half_away_from_zero_and_composes() {
    let r = Ratio::of(1, 3).unwrap();
    assert_eq!(r.apply(1_000_000), 333_333);
    assert_eq!(r.apply(2_000_000), 666_667);
    assert_eq!(r.apply(-2_000_000), -666_667);
    let two = Ratio::of(2, 1).unwrap();
    assert_eq!(r.then(two), Ratio::of(2, 3));
    assert_eq!(Ratio::of(1, 40).unwrap().undo(52_500_000), 2_100_000_000);
}

use super::super::tests::{amt, of, trade, EOY};
use super::super::*;

fn leg(date: &str, symbol: &str, qty: &str, ratio: Option<(i64, i64)>) -> Trade {
    let mut t = trade(date, symbol, qty, "0", Effect::Split);
    t.split = Some(SplitLeg {
        action: Some("2026-06-01-ABC".into()),
        ratio: ratio.and_then(|(n, o)| Ratio::of(n, o)),
        ..SplitLeg::default()
    });
    t
}

fn cancelled(mut t: Trade) -> Trade {
    t.valid = false;
    t
}

/// A row that is not VALID moves no position through a split: a cancelled
/// buy before a 2-for-1 split neither raises a removed-shares problem nor
/// makes a fraction, and a cancelled split row is no split.
#[test]
fn a_cancelled_row_moves_no_position_through_a_split() {
    let book = vec![
        trade("2026-02-02", "ABC", "10", "-100.00", Effect::Opening),
        cancelled(trade("2026-03-02", "ABC", "7", "-70.00", Effect::Opening)),
        leg("2026-06-01", "ABC", "-10", Some((2, 1))),
        leg("2026-06-01", "ABC", "20", None),
        trade("2026-07-01", "ABC", "-20", "150.00", Effect::Closing),
    ];
    let r = compute(&[of(book.clone())], EOY);
    assert_eq!(r.short_term, amt("50.00"));
    assert!(r.open_lots.is_empty(), "{:?}", r.open_lots);
    let split = &r.splits[0];
    assert!(split.problems.is_empty(), "{:?}", split.problems);
    assert_eq!(split.fraction, 0);

    // A cancelled split posting: the shares are not restated, and the sale
    // of 10 closes the 10 bought.
    let book = vec![
        trade("2026-02-02", "ABC", "10", "-100.00", Effect::Opening),
        cancelled(leg("2026-06-01", "ABC", "-10", Some((2, 1)))),
        cancelled(leg("2026-06-01", "ABC", "20", None)),
        trade("2026-07-01", "ABC", "-10", "150.00", Effect::Closing),
    ];
    let r = compute(&[of(book)], EOY);
    assert!(r.splits.is_empty(), "{:?}", r.splits);
    assert_eq!(r.short_term, amt("50.00"));
}

/// A positions capture taken before a symbol-changing split keeps a
/// quantity it could not parse unverified under the new symbol.
#[test]
fn an_unparsed_holding_follows_a_symbol_change() {
    let mut held = HeldBook {
        as_of: "2026-05-01".into(),
        equities: Default::default(),
        options: Ok(Default::default()),
        unknown: Default::default(),
        accounts: Default::default(),
        tagged: false,
        default_accounts: Default::default(),
    };
    held.unknown.insert("OLD".into());
    let mut book = of(vec![]);
    book.history = Some(LotHistory {
        year: 2026,
        earlier: Vec::new(),
        gap: HistoryGap {
            year: 2025,
            cause: GapCause::Missing,
        },
        later: Vec::new(),
        next_year: NextYear::Missing,
        holdings: Holdings::Snapshot(held),
        feed_gaps: Vec::new(),
        earlier_wash_only: Vec::new(),
        later_wash_only: Vec::new(),
    });
    scale_holdings(
        &mut book,
        "OLD",
        "NEW",
        "2026-06-01",
        Ratio::of(2, 1).unwrap(),
    );
    let Some(Holdings::Snapshot(held)) = book.history.as_ref().map(|h| &h.holdings) else {
        panic!("a snapshot");
    };
    assert!(held.unknown.contains("NEW") && !held.unknown.contains("OLD"));
}

/// Two contracts whose quantities did not parse, where one's new key is
/// the other's old one: both stay unverified under their new keys, the
/// way the parsed ones are moved.
#[test]
fn unparsed_contracts_are_re_keyed_together() {
    let put = |strike: &str| format!("XYZ 2026-12-18 put {strike}");
    let mut book = ProviderTrades {
        provider: "aaa".into(),
        history: Some(LotHistory {
            year: 2026,
            earlier: vec![],
            gap: HistoryGap {
                year: 2024,
                cause: GapCause::Missing,
            },
            later: vec![],
            next_year: NextYear::Missing,
            holdings: Holdings::Snapshot(HeldBook {
                as_of: "2026-01-02".into(),
                equities: Default::default(),
                options: Ok(Default::default()),
                unknown: [put("40.00"), put("20.00")].into_iter().collect(),
                accounts: Default::default(),
                tagged: false,
                default_accounts: Default::default(),
            }),
            feed_gaps: Vec::new(),
            earlier_wash_only: Vec::new(),
            later_wash_only: Vec::new(),
        }),
        ..ProviderTrades::default()
    };
    let two = Ratio::of(2, 1).unwrap();
    let plans = [
        OptionAdjustment {
            from: put("40.00"),
            to: put("20.00"),
            ratio: two,
        },
        OptionAdjustment {
            from: put("20.00"),
            to: put("10.00"),
            ratio: two,
        },
    ];
    scale_held_options(&mut book, "2026-06-01", &plans);
    let Some(Holdings::Snapshot(held)) = book.history.map(|h| h.holdings) else {
        panic!("a snapshot");
    };
    let unknown: Vec<String> = held.unknown.into_iter().collect();
    assert_eq!(unknown, vec![put("10.00"), put("20.00")]);
}
