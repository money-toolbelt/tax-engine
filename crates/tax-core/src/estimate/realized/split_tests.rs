//! Splits and reverse splits through the replay (the `split` submodule):
//! the lots keep their basis and acquisition dates at the scaled quantity,
//! the fraction paid in cash is its own sale, and § 1091 and the holding
//! period run through the split. Synthetic trades only.

use super::tests::{amt, of, trade, EOY};
use super::*;

/// One split leg: `qty` shares of `symbol` (empty for a leg naming the old
/// shares by CUSIP only), in action `id`, at `ratio` when stated.
fn leg(date: &str, symbol: &str, qty: &str, id: &str, ratio: Option<(i64, i64)>) -> Trade {
    let mut t = trade(date, symbol, qty, "0", Effect::Split);
    t.split = Some(SplitLeg {
        action: Some(id.into()),
        ratio: ratio.and_then(|(n, o)| Ratio::of(n, o)),
        cusip: symbol.is_empty().then(|| "000000AA3".to_string()),
        cash_in_lieu: false,
    });
    t
}

fn cash_in_lieu(date: &str, symbol: &str, cash: &str, id: &str) -> Trade {
    let mut t = trade(date, symbol, "0", cash, Effect::Split);
    t.split = Some(SplitLeg {
        action: Some(id.into()),
        cash_in_lieu: true,
        ..SplitLeg::default()
    });
    t
}

fn warning<'a>(r: &'a RealizedYtd, code: &str) -> Option<&'a str> {
    r.warnings
        .iter()
        .find(|w| w.code == code)
        .map(|w| w.message.as_str())
}

/// An invented 1-for-40 reverse split: 4,020 old shares in two lots become
/// 100 new whole shares and cash for the half share left over, then all 100
/// are sold. No other ratio of the legs leaves under a share over. The whole basis is recovered against the sale and the cash; no
/// old share stays open.
fn reverse_split_book() -> Vec<Trade> {
    vec![
        trade("2026-02-02", "RVSPL", "2010", "-20100.00", Effect::Opening),
        trade("2026-02-03", "RVSPL", "2010", "-20100.00", Effect::Opening),
        leg("2026-04-01", "", "-4020", "rev-sample", Some((1, 40))),
        leg("2026-04-01", "RVSPL", "100", "rev-sample", None),
        cash_in_lieu("2026-04-01", "RVSPL", "200.00", "rev-sample"),
        trade("2026-05-01", "RVSPL", "-100", "39500.00", Effect::Closing),
    ]
}

#[test]
fn a_reverse_split_rescales_the_lots_and_sells_the_fraction_for_its_cash() {
    let r = compute(&[of(reverse_split_book())], EOY);
    // 39,500.00 + 200.00 − 40,200.00: the loss the cash says, not a gain on
    // 100 old shares with 3,920 left open.
    assert_eq!(r.short_term, amt("-500.00"));
    assert!(r.open_lots.is_empty(), "{:?}", r.open_lots);
    assert_eq!(r.open_cost_basis, Amount::ZERO);
    assert_eq!(r.unmatched_closes, 0);
    // The half share: its pro-rata basis, 40,200 × 0.5 / 100.5.
    let half: Vec<&Pair> = r
        .pairs
        .iter()
        .filter(|p| p.closed == "2026-04-01")
        .collect();
    assert_eq!(half.iter().map(|p| p.quantity).sum::<i64>(), 500_000);
    assert_eq!(
        half.iter().map(|p| p.close_cash).sum::<Amount>(),
        amt("200.00")
    );
    // Pro rata over both lots: 0.25 of each, their basis 100.00 + 100.00 =
    // 200.00 (40,200 × 0.5 / 100.5).
    let basis: Vec<Amount> = half.iter().map(|p| p.open_cash).collect();
    assert_eq!(basis, vec![amt("-100.00"), amt("-100.00")]);
    // Each lot keeps its acquisition date.
    let opened: BTreeSet<&str> = r.pairs.iter().map(|p| p.opened.as_str()).collect();
    assert_eq!(opened, BTreeSet::from(["2026-02-02", "2026-02-03"]));
    assert!(warning(&r, "realized_splits").is_none(), "{:?}", r.warnings);
    assert!(
        warning(&r, "realized_flat_open_lots").is_none(),
        "{:?}",
        r.warnings
    );
    let s = &r.splits[0];
    assert_eq!(
        (s.symbol.as_str(), s.ratio, s.fraction),
        ("RVSPL", Ratio::of(1, 40), 500_000)
    );
    assert_eq!(s.held_before, 4_020_000_000);
}

/// A sale before a forward split reports the shares it sold, while the
/// replay counts every row in the new shares.
#[test]
fn a_sale_before_a_split_keeps_the_shares_it_traded() {
    let r = compute(
        &[of(vec![
            trade("2026-01-05", "SMPL", "300", "-3000.00", Effect::Opening),
            trade("2026-02-05", "SMPL", "-100", "1200.00", Effect::Closing),
            leg("2026-04-01", "SMPL", "-200", "fwd", Some((3, 1))),
            leg("2026-04-01", "SMPL", "600", "fwd", None),
            trade("2026-05-01", "SMPL", "-600", "2400.00", Effect::Closing),
        ])],
        EOY,
    );
    assert_eq!(r.short_term, amt("600.00"));
    let early = r.pairs.iter().find(|p| p.closed == "2026-02-05").unwrap();
    assert_eq!(early.quantity, 300_000_000, "restated in the new shares");
    assert_eq!(early.traded_quantity(), 100_000_000, "what the sale traded");
    let late = r.pairs.iter().find(|p| p.closed == "2026-05-01").unwrap();
    assert_eq!(
        (late.quantity, late.traded_quantity()),
        (600_000_000, 600_000_000)
    );
    assert!(r.open_lots.is_empty());
}

/// A forward split some brokers post as one leg adding only the extra
/// shares: the ratio stated on it scales the book.
#[test]
fn a_forward_split_posted_as_its_increase_scales_the_book() {
    let r = compute(
        &[of(vec![
            trade("2026-01-05", "SMPL", "10", "-1000.00", Effect::Opening),
            leg("2026-04-01", "SMPL", "20", "fwd", Some((3, 1))),
            trade("2026-05-01", "SMPL", "-15", "900.00", Effect::Closing),
        ])],
        EOY,
    );
    assert_eq!(r.short_term, amt("400.00"));
    assert_eq!(r.open_lots.len(), 1);
    assert_eq!(r.open_lots[0].quantity, 15_000_000);
    assert_eq!(r.open_lots[0].cost, amt("500.00"));
    assert_eq!(r.open_lots[0].opened, "2026-01-05");
    assert!(warning(&r, "realized_splits").is_none(), "{:?}", r.warnings);
}

/// With no ratio on any row, the legs give it: 4,020 into 100 and cash is
/// 1-for-40, the only ratio that leaves under a share over.
#[test]
fn an_unstated_ratio_is_derived_from_the_legs() {
    let mut book = reverse_split_book();
    book[2].split.as_mut().unwrap().ratio = None;
    let r = compute(&[of(book)], EOY);
    assert_eq!(r.short_term, amt("-500.00"));
    let s = &r.splits[0];
    assert!(s.derived);
    assert_eq!((s.ratio, s.fraction), (Ratio::of(1, 40), 500_000));
}

/// A loss washed into shares that a reverse split then consolidates: the
/// deferral rides the replacement lot through the split, into the shares
/// open at the year end, and the holding period tacks on as before.
#[test]
fn a_wash_deferral_rides_its_replacement_through_a_reverse_split() {
    let r = compute(
        &[of(vec![
            trade("2026-01-05", "SMPL", "100", "-1000.00", Effect::Opening),
            trade("2026-02-01", "SMPL", "-100", "800.00", Effect::Closing),
            trade("2026-02-10", "SMPL", "100", "-800.00", Effect::Opening),
            leg("2026-03-02", "SMPL", "-100", "rev", Some((1, 10))),
            leg("2026-03-02", "SMPL", "10", "rev", None),
        ])],
        EOY,
    );
    assert_eq!(r.wash_sales.disallowed_total, amt("200.00"));
    assert_eq!(r.wash_sales.deferred_into_open_basis, amt("200.00"));
    assert_eq!(
        r.short_term,
        Amount::ZERO,
        "the loss is deferred out of the year"
    );
    let lot = &r.open_lots[0];
    assert_eq!(lot.quantity, 10_000_000);
    assert_eq!((lot.cost, lot.wash_basis), (amt("800.00"), amt("200.00")));
    assert_eq!(lot.opened, "2026-02-10");
    assert!(lot.wash_tacked_days > 0);
}

/// Shares bought in an earlier year and sold after a split this year are
/// long-term: the split moves neither the acquisition date nor the basis.
#[test]
fn a_split_keeps_the_holding_period_of_shares_from_an_earlier_year() {
    let mut book = of(vec![
        leg("2026-03-02", "SMPL", "-100", "fwd", Some((2, 1))),
        leg("2026-03-02", "SMPL", "200", "fwd", None),
        trade("2026-06-01", "SMPL", "-200", "3000.00", Effect::Closing),
    ]);
    book.history = Some(LotHistory {
        year: 2026,
        earlier: vec![trade(
            "2025-01-10",
            "SMPL",
            "100",
            "-2000.00",
            Effect::Opening,
        )],
        gap: HistoryGap {
            year: 2024,
            unreadable: false,
        },
        later: Vec::new(),
        next_year: NextYear::Missing,
        holdings: Holdings::Unverified(UnverifiedReason::NoCapture),
        feed_gaps: Vec::new(),
        earlier_wash_only: Vec::new(),
        later_wash_only: Vec::new(),
    });
    let r = compute(&[book], EOY);
    assert_eq!(r.long_term, amt("1000.00"));
    assert_eq!(r.short_term, Amount::ZERO);
    assert_eq!(r.pairs[0].opened, "2025-01-10");
}

/// A positions capture taken before the split counts the old shares: the
/// carried book is checked in the new ones, so no lot reads as phantom.
#[test]
fn holdings_from_before_the_split_are_read_in_the_new_shares() {
    let mut book = of(vec![
        leg("2026-03-02", "SMPL", "-100", "fwd", Some((2, 1))),
        leg("2026-03-02", "SMPL", "200", "fwd", None),
    ]);
    book.history = Some(LotHistory {
        year: 2026,
        earlier: vec![trade(
            "2025-01-10",
            "SMPL",
            "100",
            "-2000.00",
            Effect::Opening,
        )],
        gap: HistoryGap {
            year: 2024,
            unreadable: false,
        },
        later: Vec::new(),
        next_year: NextYear::Missing,
        holdings: Holdings::Snapshot(HeldBook {
            as_of: "2026-01-02".into(),
            equities: BTreeMap::from([("SMPL".to_string(), 100_000_000)]),
            options: Ok(BTreeMap::new()),
            unknown: BTreeSet::new(),
            accounts: BTreeMap::new(),
            tagged: false,
            default_accounts: BTreeSet::new(),
        }),
        feed_gaps: Vec::new(),
        earlier_wash_only: Vec::new(),
        later_wash_only: Vec::new(),
    });
    let r = compute(&[book], EOY);
    assert!(r.phantom_lots.is_empty(), "{:?}", r.phantom_lots);
    assert_eq!(r.open_lots[0].quantity, 200_000_000);
    assert_eq!(r.open_lots[0].cost, amt("2000.00"));
}

/// Old shares named only by CUSIP, in a book holding nothing under the new
/// symbol: the split cannot say which lots it applies to, and says so.
#[test]
fn a_split_the_book_cannot_place_is_named() {
    let r = compute(
        &[of(vec![
            trade("2026-02-02", "OLDSYM", "4020", "-40200.00", Effect::Opening),
            leg("2026-04-01", "", "-4020", "x", Some((1, 40))),
            leg("2026-04-01", "RVSPL", "100", "x", None),
            cash_in_lieu("2026-04-01", "RVSPL", "200.00", "x"),
        ])],
        EOY,
    );
    let w = warning(&r, "realized_splits").expect("named");
    assert!(w.contains("000000AA3"), "{w}");
    assert!(
        w.contains("removed 4020 old shares and the book held 0"),
        "{w}"
    );
}

/// Cumulative rounding: rows that net to zero before an odd split still
/// net to zero after it, so no sliver of a lot is left open.
#[test]
fn rows_that_net_to_zero_before_an_odd_split_stay_flat() {
    let r = compute(
        &[of(vec![
            trade("2026-01-05", "SMPL", "1", "-10.00", Effect::Opening),
            trade("2026-01-06", "SMPL", "1", "-10.00", Effect::Opening),
            trade("2026-01-07", "SMPL", "-2", "22.00", Effect::Closing),
            trade("2026-01-08", "SMPL", "3", "-30.00", Effect::Opening),
            leg("2026-03-02", "SMPL", "-3", "rev", Some((1, 3))),
            leg("2026-03-02", "SMPL", "1", "rev", None),
            trade("2026-04-01", "SMPL", "-1", "33.00", Effect::Closing),
        ])],
        EOY,
    );
    assert_eq!(r.unmatched_closes, 0);
    assert!(r.open_lots.is_empty(), "{:?}", r.open_lots);
    assert_eq!(r.short_term, amt("5.00"));
}

/// Two splits of one instrument, the first paying cash in lieu: the
/// fraction sold at the first is restated by the second, so the second
/// finds the book holding exactly the shares its broker removed, and every
/// row reports the shares it traded.
#[test]
fn a_second_split_restates_the_first_ones_fraction_sale() {
    let r = compute(
        &[of(vec![
            trade("2026-01-05", "SMPL", "1000", "-1000.00", Effect::Opening),
            leg("2026-03-02", "SMPL", "-1000", "rev", Some((1, 3))),
            leg("2026-03-02", "SMPL", "333", "rev", None),
            cash_in_lieu("2026-03-02", "SMPL", "1.00", "rev"),
            leg("2026-06-01", "SMPL", "-333", "fwd", Some((2, 1))),
            leg("2026-06-01", "SMPL", "666", "fwd", None),
            trade("2026-07-01", "SMPL", "-666", "999.00", Effect::Closing),
        ])],
        EOY,
    );
    assert!(warning(&r, "realized_splits").is_none(), "{:?}", r.splits);
    assert_eq!(r.splits[1].held_before, 333_000_000);
    // 1.00 + 999.00 against the 1,000.00 paid.
    assert_eq!(r.short_term, Amount::ZERO);
    assert!(r.open_lots.is_empty(), "{:?}", r.open_lots);
    let fraction = r.pairs.iter().find(|p| p.closed == "2026-03-02").unwrap();
    assert_eq!(fraction.quantity, 666_666, "in the newest shares");
    assert_eq!(
        fraction.traded_quantity(),
        333_333,
        "the third of a share sold"
    );
}

/// The fraction sale takes from every lot pro rata, and the millionths the
/// rounding leaves go to lots with room: none gives more than it holds,
/// even when the fraction is nearly the whole holding.
#[test]
fn a_fraction_near_the_whole_holding_takes_no_lot_past_its_shares() {
    let mut sale = trade("2026-05-01", "SMPL", "-0.999999", "3.00", Effect::Closing);
    sale.split = Some(SplitLeg {
        cash_in_lieu: true,
        ..SplitLeg::default()
    });
    let r = compute(
        &[of(vec![
            trade("2026-01-05", "SMPL", "0.333333", "-1.00", Effect::Opening),
            trade("2026-01-06", "SMPL", "0.333333", "-1.00", Effect::Opening),
            trade("2026-01-07", "SMPL", "0.333334", "-1.00", Effect::Opening),
            sale,
        ])],
        EOY,
    );
    let taken: Vec<i64> = r.pairs.iter().map(|p| p.quantity).collect();
    assert_eq!(taken, vec![333_333, 333_333, 333_333]);
    assert_eq!(r.open_lots.len(), 1);
    assert_eq!(r.open_lots[0].quantity, 1);
    assert_eq!(r.unmatched_closes, 0);
}

/// The ways a split's legs can fail to add up, each named in
/// `realized_splits` with what the replay did instead.
#[test]
fn a_split_that_does_not_add_up_says_what_did_not() {
    let case = |rows: Vec<Trade>| {
        let mut all = vec![trade(
            "2026-01-05",
            "SMPL",
            "100",
            "-1000.00",
            Effect::Opening,
        )];
        all.extend(rows);
        compute(&[of(all)], EOY)
    };
    // Cash for a fraction the legs do not leave.
    let r = case(vec![
        leg("2026-03-02", "SMPL", "-100", "a", Some((1, 2))),
        leg("2026-03-02", "SMPL", "50", "a", None),
        cash_in_lieu("2026-03-02", "SMPL", "3.00", "a"),
    ]);
    let w = warning(&r, "realized_splits").expect("named");
    assert!(
        w.contains("$3.00 was paid in lieu of no fractional share"),
        "{w}"
    );
    // More new shares delivered than the ratio gives.
    let r = case(vec![
        leg("2026-03-02", "SMPL", "-100", "a", Some((1, 2))),
        leg("2026-03-02", "SMPL", "51", "a", None),
    ]);
    let w = warning(&r, "realized_splits").expect("named");
    assert!(w.contains("delivered 1 more new shares"), "{w}");
    // A fraction left over with no cash read: sold for nothing.
    let r = case(vec![
        leg("2026-03-02", "SMPL", "-100", "a", Some((2, 3))),
        leg("2026-03-02", "SMPL", "66", "a", None),
    ]);
    let w = warning(&r, "realized_splits").expect("named");
    assert!(w.contains("no cash in lieu of it was read"), "{w}");
    assert_eq!(r.splits[0].fraction, 666_667);
    // The broker removed more than the book held: the fraction is larger
    // than the lots, which close in full and leave the rest unmatched.
    let r = case(vec![
        leg("2026-03-02", "SMPL", "-200", "a", Some((1, 400))),
        cash_in_lieu("2026-03-02", "SMPL", "5.00", "a"),
    ]);
    let w = warning(&r, "realized_splits").expect("named");
    assert!(
        w.contains("the broker removed 200 old shares and the book held 100"),
        "{w}"
    );
    assert!(r.open_lots.is_empty());
    assert_eq!(r.unmatched_closes, 1);
}

/// A replacement bought before the split in an account kept off the
/// taxable books (an IRA) is restated with the taxable rows, so § 1091
/// matches it against the loss sale in the same shares: 10 old shares
/// replace half of the 20 sold, so half the loss is disallowed.
#[test]
fn a_replacement_kept_off_the_books_is_restated_with_them() {
    let mut ira = trade("2026-03-15", "SMPL", "10", "-600.00", Effect::Opening);
    ira.account = Some("SAMPLE09".into());
    let mut pt = of(vec![
        trade("2026-01-05", "SMPL", "30", "-3000.00", Effect::Opening),
        trade("2026-03-10", "SMPL", "-20", "1200.00", Effect::Closing),
        leg("2026-04-01", "SMPL", "-10", "fwd", Some((2, 1))),
        leg("2026-04-01", "SMPL", "20", "fwd", None),
    ]);
    pt.wash_only = vec![WashOnlyTrade {
        trade: ira,
        retirement: true,
        owner: WashOwner::Household,
    }];
    *pt.sheltered_rows.entry("ira_roth".into()).or_default() += 1;
    let r = compute(&[pt], EOY);
    assert_eq!(r.wash_sales.disallowed_total, amt("400.00"));
    assert!(warning(&r, "realized_splits").is_none(), "{:?}", r.splits);
}
