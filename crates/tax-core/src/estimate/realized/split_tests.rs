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

/// `t`, as a row the broker cancelled (not VALID).
fn cancelled(mut t: Trade) -> Trade {
    t.valid = false;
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
            cause: GapCause::Missing,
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
            cause: GapCause::Missing,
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

// ------------------------------------------------- options through a split

const OLD_CALL: &str = "XYZ 2026-09-18 call 5.00";
const ADJ_CALL: &str = "XYZ1 2026-09-18 call 5.00";

/// 1,000 XYZ bought, two calls written on them, and a 1-for-10 reverse
/// split: 100 new shares. The OCC leaves the calls' count and strike and
/// adjusts their deliverable to 10 new shares each, under the root XYZ1.
fn covered_calls_through_a_reverse_split(then: Vec<Trade>) -> Vec<Trade> {
    let mut rows = vec![
        trade("2026-03-01", "XYZ", "1000", "-4000.00", Effect::Opening),
        super::tests::option_trade(
            "2026-03-02",
            OLD_CALL,
            "-2",
            "300.00",
            Effect::Opening,
            "2026-09-18",
        ),
        leg("2026-06-01", "XYZ", "-1000", "rs", Some((1, 10))),
        leg("2026-06-01", "XYZ", "100", "rs", None),
    ];
    rows.extend(then);
    rows
}

fn adjusted(date: &str, contracts: &str, cash: &str, effect: Effect) -> Trade {
    super::tests::option_trade(date, ADJ_CALL, contracts, cash, effect, "2026-09-18")
}

/// The adjusted calls expire: the premium written is a gain, and the 100
/// new shares stay open at the whole basis.
#[test]
fn a_short_call_through_a_reverse_split_expires_under_its_adjusted_contract() {
    let r = compute(
        &[of(covered_calls_through_a_reverse_split(vec![adjusted(
            "2026-09-18",
            "2",
            "0",
            Effect::Expiration,
        )]))],
        EOY,
    );
    assert_eq!(r.short_term, amt("300.00"));
    assert_eq!(r.unresolved_option_lots, 0);
    assert_eq!(r.unmatched_closes, 0);
    assert_eq!(r.open_lots.len(), 1, "{:?}", r.open_lots);
    assert_eq!(r.open_cost_basis, amt("4000.00"));
    let s = &r.splits[0];
    assert_eq!(
        s.options,
        vec![super::split::OptionAdjustment {
            from: OLD_CALL.into(),
            to: ADJ_CALL.into(),
            ratio: Ratio::of(1, 1).unwrap(),
        }]
    );
    assert!(warning(&r, "realized_splits").is_none(), "{:?}", r.warnings);
}

/// The adjusted calls are assigned: each delivers its 10 new shares for
/// the strike times 100 (500.00), so 20 shares go for 1,000.00. The
/// premium adds to the proceeds (Pub 550): 1,300.00 against the 20 shares'
/// basis, 800.00 (4,000 × 20 / 100).
#[test]
fn a_short_call_through_a_reverse_split_assigned_delivers_its_adjusted_shares() {
    let mut assigned = adjusted("2026-09-18", "2", "0", Effect::Closing);
    assigned.delivery = Some(Delivery {
        symbol: "XYZ".into(),
        quantity: -20_000_000,
        net_amount: amt("1000.00"),
    });
    let r = compute(
        &[of(covered_calls_through_a_reverse_split(vec![assigned]))],
        EOY,
    );
    assert_eq!(r.short_term, amt("500.00"));
    assert_eq!(r.unresolved_option_lots, 0);
    assert_eq!(r.unmatched_closes, 0);
    assert_eq!(r.open_cost_basis, amt("3200.00"));
    assert!(warning(&r, "realized_splits").is_none(), "{:?}", r.warnings);
}

/// The adjusted calls are bought back for 100.00: 200.00 kept.
#[test]
fn a_short_call_through_a_reverse_split_closes_under_its_adjusted_contract() {
    let r = compute(
        &[of(covered_calls_through_a_reverse_split(vec![adjusted(
            "2026-07-01",
            "2",
            "-100.00",
            Effect::Closing,
        )]))],
        EOY,
    );
    assert_eq!(r.short_term, amt("200.00"));
    assert_eq!(r.unmatched_closes, 0);
    assert_eq!(r.open_lots.len(), 1, "only the shares: {:?}", r.open_lots);
}

/// Two adjusted contracts that could each be the call: neither is guessed.
#[test]
fn an_option_with_two_adjusted_candidates_keeps_its_contract_and_says_so() {
    let other = super::tests::option_trade(
        "2026-07-01",
        "XYZ2 2026-09-18 call 5.00",
        "1",
        "-10.00",
        Effect::Opening,
        "2026-09-18",
    );
    let r = compute(
        &[of(covered_calls_through_a_reverse_split(vec![
            adjusted("2026-07-01", "1", "-10.00", Effect::Opening),
            other,
        ]))],
        EOY,
    );
    assert!(r.splits[0].options.is_empty());
    let w = warning(&r, "realized_splits").expect("named");
    assert!(w.contains("2 adjusted contracts"), "{w}");
}

const OLD_PUT: &str = "XYZ 2026-12-18 put 40.00";
const NEW_PUT: &str = "XYZ 2026-12-18 put 20.00";

/// 100 XYZ and a protective put, then a 2-for-1 split: 200 shares, and the
/// put becomes two puts at half the strike on the standard deliverable.
fn protective_put_through_a_forward_split(then: Vec<Trade>) -> Vec<Trade> {
    let mut rows = vec![
        trade("2026-03-01", "XYZ", "100", "-5000.00", Effect::Opening),
        super::tests::option_trade(
            "2026-03-02",
            OLD_PUT,
            "1",
            "-200.00",
            Effect::Opening,
            "2026-12-18",
        ),
        leg("2026-06-01", "XYZ", "-100", "fwd", Some((2, 1))),
        leg("2026-06-01", "XYZ", "200", "fwd", None),
    ];
    rows.extend(then);
    rows
}

/// The two new puts are sold for 300.00: 100.00 over the one put's cost.
#[test]
fn a_long_put_through_a_forward_split_closes_as_two_at_half_the_strike() {
    let r = compute(
        &[of(protective_put_through_a_forward_split(vec![
            super::tests::option_trade(
                "2026-07-01",
                NEW_PUT,
                "-2",
                "300.00",
                Effect::Closing,
                "2026-12-18",
            ),
        ]))],
        EOY,
    );
    assert_eq!(r.short_term, amt("100.00"));
    assert_eq!(r.unmatched_closes, 0);
    assert_eq!(r.open_lots.len(), 1, "only the shares: {:?}", r.open_lots);
    assert_eq!(
        r.splits[0].options,
        vec![super::split::OptionAdjustment {
            from: OLD_PUT.into(),
            to: NEW_PUT.into(),
            ratio: Ratio::of(2, 1).unwrap(),
        }]
    );
}

/// The two new puts are exercised: 200 shares sold at 20 (4,000.00), less
/// the premium paid (Pub 550: it reduces the amount realized), against the
/// shares' 5,000.00: −1,200.00.
#[test]
fn a_long_put_through_a_forward_split_exercised_sells_the_split_shares() {
    let mut exercised = super::tests::option_trade(
        "2026-08-03",
        NEW_PUT,
        "-2",
        "0",
        Effect::Closing,
        "2026-12-18",
    );
    exercised.delivery = Some(Delivery {
        symbol: "XYZ".into(),
        quantity: -200_000_000,
        net_amount: amt("4000.00"),
    });
    let r = compute(
        &[of(protective_put_through_a_forward_split(vec![exercised]))],
        EOY,
    );
    assert_eq!(r.short_term, amt("-1200.00"));
    assert_eq!(r.unmatched_closes, 0);
    assert!(r.open_lots.is_empty(), "{:?}", r.open_lots);
    assert_eq!(r.unresolved_option_lots, 0);
}

/// The branches around the two main ones: a reverse split with no later
/// option row leaves the call alone and says nothing; a split that renames
/// the ticker finds the call under the new one; a forward split whose
/// later rows name an adjusted contract takes it over the computed one;
/// and a strike finer than a thousandth cannot be divided, which is named.
#[test]
fn an_option_follows_the_contract_its_later_rows_name_or_is_named() {
    let option = |date: &str, contract: &str, qty: &str, cash: &str, effect: Effect| {
        super::tests::option_trade(date, contract, qty, cash, effect, "2026-09-18")
    };
    let shares = |ratio: (i64, i64), old: &str, new: &str, before: &str, after: &str| {
        vec![
            trade("2026-03-01", "XYZ", before, "-4000.00", Effect::Opening),
            leg("2026-06-01", old, &format!("-{before}"), "s", Some(ratio)),
            leg("2026-06-01", new, after, "s", None),
        ]
    };

    // No later row: the call keeps its contract, open, and nothing is said.
    let mut rows = shares((1, 10), "XYZ", "XYZ", "1000", "100");
    rows.push(option(
        "2026-03-02",
        OLD_CALL,
        "-2",
        "300.00",
        Effect::Opening,
    ));
    let r = compute(&[of(rows)], EOY);
    assert!(r.splits[0].options.is_empty());
    assert!(warning(&r, "realized_splits").is_none(), "{:?}", r.warnings);

    // The ticker changes with the split: the call expires under the new one.
    let mut rows = shares((1, 10), "XYZ", "XYZN", "1000", "100");
    rows.push(option(
        "2026-03-02",
        OLD_CALL,
        "-2",
        "300.00",
        Effect::Opening,
    ));
    rows.push(option(
        "2026-09-18",
        "XYZN 2026-09-18 call 5.00",
        "2",
        "0",
        Effect::Expiration,
    ));
    let r = compute(&[of(rows)], EOY);
    assert_eq!(r.short_term, amt("300.00"));
    assert_eq!(r.unmatched_closes, 0);
    assert_eq!(r.splits[0].options[0].to, "XYZN 2026-09-18 call 5.00");

    // A forward split whose later row names an adjusted contract: that one,
    // one for one, not two at half the strike.
    let mut rows = shares((2, 1), "XYZ", "XYZ", "100", "200");
    rows.push(option(
        "2026-03-02",
        OLD_CALL,
        "-1",
        "150.00",
        Effect::Opening,
    ));
    rows.push(option(
        "2026-07-01",
        ADJ_CALL,
        "1",
        "-50.00",
        Effect::Closing,
    ));
    let r = compute(&[of(rows)], EOY);
    assert_eq!(r.short_term, amt("100.00"));
    assert_eq!(r.unmatched_closes, 0);
    assert_eq!(
        (
            r.splits[0].options[0].to.as_str(),
            r.splits[0].options[0].ratio
        ),
        (ADJ_CALL, Ratio::of(1, 1).unwrap())
    );

    // A strike finer than a thousandth: not divided, kept, and named.
    let fine = "XYZ 2026-09-18 call 1.2345";
    let mut rows = shares((3, 1), "XYZ", "XYZ", "100", "300");
    rows.push(option("2026-03-02", fine, "-1", "20.00", Effect::Opening));
    let r = compute(&[of(rows)], EOY);
    assert!(r.splits[0].options.is_empty());
    let w = warning(&r, "realized_splits").expect("named");
    assert!(w.contains("cannot be divided by 3"), "{w}");
}

/// A buy posted on the split's own day, after the split's rows in the feed
/// (one broker removes each day's lot as its own leg). The broker removed
/// both lots, so the day's buy was held at the split: it is restated with
/// the earlier one, and the sale of every new share realizes the cash.
#[test]
fn a_buy_on_the_splits_day_the_broker_removed_is_split_with_the_rest() {
    let book = vec![
        trade("2026-04-01", "EXLEV", "4000", "-3600.00", Effect::Opening),
        leg("2026-04-08", "EXLEV", "-4000", "2026-04-08:EXLEV", None),
        leg("2026-04-08", "EXLEV", "100", "2026-04-08:EXLEV", None),
        leg("2026-04-08", "EXLEV", "-2000", "2026-04-08:EXLEV", None),
        leg("2026-04-08", "EXLEV", "50", "2026-04-08:EXLEV", None),
        trade("2026-04-08", "EXLEV", "2000", "-1400.00", Effect::Opening),
        // A cancelled buy that day moves nothing and decides nothing.
        cancelled(trade(
            "2026-04-08",
            "EXLEV",
            "300",
            "-210.00",
            Effect::Opening,
        )),
        trade("2026-04-13", "EXLEV", "-150", "5500.00", Effect::Closing),
    ];
    let r = compute(&[of(book)], EOY);
    assert!(warning(&r, "realized_splits").is_none(), "{:?}", r.warnings);
    assert_eq!(r.splits.len(), 1);
    assert_eq!(r.splits[0].held_before, 6_000_000_000);
    assert!(
        r.splits[0].problems.is_empty(),
        "{:?}",
        r.splits[0].problems
    );
    // 5,500.00 − 3,600.00 − 1,400.00, and nothing left open.
    assert_eq!(r.short_term, amt("500.00"));
    assert!(r.open_lots.is_empty(), "{:?}", r.open_lots);
}

/// A buy on the split's day that the broker did not remove came after the
/// split: it stays in the new shares as traded.
#[test]
fn a_buy_after_the_split_on_its_day_stays_after_it() {
    let book = vec![
        trade("2026-04-01", "EXLEV", "4000", "-3600.00", Effect::Opening),
        leg("2026-04-08", "EXLEV", "-4000", "2026-04-08:EXLEV", None),
        leg("2026-04-08", "EXLEV", "100", "2026-04-08:EXLEV", None),
        trade("2026-04-08", "EXLEV", "100", "-1400.00", Effect::Opening),
        trade("2026-04-13", "EXLEV", "-200", "5500.00", Effect::Closing),
    ];
    let r = compute(&[of(book)], EOY);
    assert!(warning(&r, "realized_splits").is_none(), "{:?}", r.warnings);
    assert_eq!(r.splits[0].held_before, 4_000_000_000);
    assert_eq!(r.short_term, amt("500.00"));
    assert!(r.open_lots.is_empty(), "{:?}", r.open_lots);
}

const PUT_100: &str = "XYZ 2026-12-18 put 100.00";
const PUT_50: &str = "XYZ 2026-12-18 put 50.00";

/// A put spread at strikes 200 and 100 through a 2-for-1 split: the 200
/// becomes two at 100 and the 100 two at 50, whichever row comes first.
/// The 200's new key is the 100's old one, and the two never merge.
#[test]
fn a_spread_whose_new_strike_is_its_other_legs_old_one_keeps_two_contracts() {
    let put_200 = "XYZ 2026-12-18 put 200.00";
    let opt = |date: &str, symbol: &str, qty: &str, cash: &str, effect: Effect| {
        super::tests::option_trade(date, symbol, qty, cash, effect, "2026-12-18")
    };
    for high_first in [true, false] {
        let mut opens = vec![
            opt("2026-03-02", put_200, "1", "-900.00", Effect::Opening),
            opt("2026-03-02", PUT_100, "-1", "300.00", Effect::Opening),
        ];
        if !high_first {
            opens.reverse();
        }
        let mut rows = vec![trade(
            "2026-03-01",
            "XYZ",
            "100",
            "-5000.00",
            Effect::Opening,
        )];
        rows.extend(opens);
        rows.extend([
            leg("2026-06-01", "XYZ", "-100", "fwd", Some((2, 1))),
            leg("2026-06-01", "XYZ", "200", "fwd", None),
            // Each leg closed under its own adjusted contract.
            opt("2026-07-01", PUT_100, "-2", "1000.00", Effect::Closing),
            opt("2026-07-01", PUT_50, "2", "-100.00", Effect::Closing),
        ]);
        let r = compute(&[of(rows)], EOY);
        assert_eq!(r.unmatched_closes, 0, "high first: {high_first}");
        // 1,000.00 − 900.00 on the long leg, 300.00 − 100.00 on the short.
        assert_eq!(r.short_term, amt("300.00"), "high first: {high_first}");
        assert_eq!(r.open_lots.len(), 1, "only the shares: {:?}", r.open_lots);
        let mut moved: Vec<(&str, &str)> = r.splits[0]
            .options
            .iter()
            .map(|a| (a.from.as_str(), a.to.as_str()))
            .collect();
        moved.sort();
        assert_eq!(moved, [(PUT_100, PUT_50), (put_200, PUT_100)]);
    }
}

/// A put bought in an earlier year and a positions capture from before a
/// 2-for-1 split that lists it under its old contract: the capture is read
/// under the new contract and count, so the carried put is no phantom and
/// closes under its new contract.
#[test]
fn a_carried_option_is_checked_against_holdings_from_before_the_split() {
    let mut book = of(vec![
        leg("2026-06-01", "XYZ", "-100", "fwd", Some((2, 1))),
        leg("2026-06-01", "XYZ", "200", "fwd", None),
        super::tests::option_trade(
            "2026-07-01",
            NEW_PUT,
            "-2",
            "300.00",
            Effect::Closing,
            "2026-12-18",
        ),
    ]);
    book.history = Some(LotHistory {
        year: 2026,
        earlier: vec![
            trade("2025-11-03", "XYZ", "100", "-5000.00", Effect::Opening),
            super::tests::option_trade(
                "2025-11-03",
                OLD_PUT,
                "1",
                "-200.00",
                Effect::Opening,
                "2026-12-18",
            ),
        ],
        gap: HistoryGap {
            year: 2024,
            cause: GapCause::Missing,
        },
        later: Vec::new(),
        next_year: NextYear::Missing,
        holdings: Holdings::Snapshot(HeldBook {
            as_of: "2026-01-02".into(),
            equities: BTreeMap::from([("XYZ".to_string(), 100_000_000)]),
            options: Ok(BTreeMap::from([(OLD_PUT.to_string(), 1_000_000)])),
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
    assert_eq!(r.unmatched_closes, 0);
    assert_eq!(r.short_term, amt("100.00"));
}

/// A put bought in an IRA before a 2-for-1 split replaces the taxable
/// puts sold at a loss after it: the IRA's row is re-keyed with the book's,
/// so § 1091 sees one contract (Rev. Rul. 2008-5) and the 150.00 loss is
/// disallowed.
#[test]
fn a_replacement_option_kept_off_the_books_is_re_keyed_with_them() {
    let mut ira = super::tests::option_trade(
        "2026-05-25",
        OLD_PUT,
        "1",
        "-120.00",
        Effect::Opening,
        "2026-12-18",
    );
    ira.account = Some("SAMPLE09".into());
    let mut pt = of(protective_put_through_a_forward_split(vec![
        super::tests::option_trade(
            "2026-06-10",
            NEW_PUT,
            "-2",
            "50.00",
            Effect::Closing,
            "2026-12-18",
        ),
    ]));
    pt.wash_only = vec![WashOnlyTrade {
        trade: ira,
        retirement: true,
        owner: WashOwner::Household,
    }];
    *pt.sheltered_rows.entry("ira_roth".into()).or_default() += 1;
    let r = compute(&[pt], EOY);
    assert_eq!(r.wash_sales.disallowed_total, amt("150.00"));
}
