//! Transfers in kind between books: shares that leave one broker and
//! arrive at another keep their basis, acquisition date and § 1091
//! adjustments, and no transfer is ever a sale. Synthetic trades only.

use super::tests::{amt, trade, EOY};
use super::*;

/// A book for `year` with its history attached and `holdings` as the
/// positions evidence.
fn book(
    provider: &str,
    earlier: Vec<Trade>,
    trades: Vec<Trade>,
    holdings: Holdings,
) -> ProviderTrades {
    ProviderTrades {
        provider: provider.into(),
        trades,
        history: Some(LotHistory {
            year: 2026,
            earlier,
            gap: HistoryGap {
                year: 2024,
                cause: GapCause::Missing,
            },
            later: vec![],
            next_year: NextYear::Missing,
            holdings,
            feed_gaps: Vec::new(),
            earlier_wash_only: Vec::new(),
            later_wash_only: Vec::new(),
        }),
        ..ProviderTrades::default()
    }
}

fn transfer(date: &str, symbol: &str, qty: &str) -> Trade {
    let mut t = trade(date, symbol, qty, "0", Effect::Transfer);
    t.signing = CashSigning::DerivedAtLift;
    t.transfer = Some(TransferLeg {
        reference: Some("REF-1".into()),
        ..TransferLeg::default()
    });
    t
}

fn holding(as_of: &str, equities: &[(&str, &str)]) -> Holdings {
    Holdings::Snapshot(HeldBook {
        as_of: as_of.into(),
        equities: equities
            .iter()
            .map(|(s, q)| (s.to_string(), parse_qty(q).unwrap()))
            .collect(),
        options: Ok(BTreeMap::new()),
        unknown: Default::default(),
        accounts: Default::default(),
        tagged: false,
        default_accounts: Default::default(),
    })
}

fn none() -> Holdings {
    Holdings::Unverified(UnverifiedReason::NoCapture)
}

fn warning<'a>(r: &'a RealizedYtd, code: &str) -> Option<&'a str> {
    r.warnings
        .iter()
        .find(|w| w.code == code)
        .map(|w| w.message.as_str())
}

/// The sending broker: a lot bought the year before, transferred out in
/// March. Its positions capture after the transfer holds none of it.
fn sender() -> ProviderTrades {
    book(
        "aaa",
        vec![trade("2025-02-03", "XYZ", "10", "-1000.00", Effect::Infer)],
        vec![transfer("2026-03-02", "XYZ", "-10")],
        holding("2026-06-01", &[]),
    )
}

/// A carried lot that left by an ACATS transfer out the capture records is
/// no phantom, even with no receiving side found: the replay moves it out
/// on the transfer's day, before the year starts. Without the row, the
/// same lot is phantom, left by a route the order feed does not record.
#[test]
fn a_lot_explained_by_an_acats_row_is_not_phantom() {
    let earlier = |with_row: bool| {
        let mut rows = vec![trade("2025-02-03", "XYZ", "10", "-1000.00", Effect::Infer)];
        if with_row {
            rows.push(transfer("2025-09-02", "XYZ", "-10"));
        }
        rows
    };
    let r = compute(
        &[book(
            "aaa",
            earlier(true),
            vec![],
            holding("2026-06-01", &[]),
        )],
        EOY,
    );
    assert!(r.phantom_lots.is_empty(), "{:?}", r.phantom_lots);
    assert!(warning(&r, "realized_phantom_lots").is_none());
    assert!(r.open_lots.is_empty());

    let r = compute(
        &[book(
            "aaa",
            earlier(false),
            vec![],
            holding("2026-06-01", &[]),
        )],
        EOY,
    );
    assert_eq!(r.phantom_lots.len(), 1);
    assert_eq!(r.phantom_lots[0].class, PhantomClass::Unrecorded);
    assert!(warning(&r, "realized_phantom_lots").is_some());
}

/// Shares out at one broker and in at another, recorded on both sides, then
/// sold there: one sale, at the receiving broker, against the original
/// basis and acquisition date, so long-term. The carried lot that left by
/// the transfer is no phantom, no transfer is a sale, neither account's
/// cash check fires, and the Form 8949 rows reconcile to the figure.
#[test]
fn a_transferred_lot_sells_at_the_receiver_with_its_basis_and_date() {
    let receiver = book(
        "bbb",
        vec![],
        vec![
            transfer("2026-03-05", "XYZ", "10"),
            trade("2026-04-01", "XYZ", "-10", "1500.00", Effect::Infer),
        ],
        none(),
    );
    let sources = [sender(), receiver];
    let r = compute(&sources, EOY);
    assert_eq!(r.pairs.len(), 1, "{:?}", r.pairs);
    let pair = &r.pairs[0];
    assert_eq!(pair.provider, "bbb");
    assert_eq!(pair.opened, "2025-02-03");
    assert_eq!(pair.open_cash, amt("-1000.00"));
    assert_eq!(pair.term, Term::Long);
    assert_eq!(r.long_term, amt("500.00"));
    assert_eq!(r.short_term, Amount::ZERO);
    assert!(r.phantom_lots.is_empty(), "{:?}", r.phantom_lots);
    assert_eq!(r.unmatched_closes, 0);
    assert!(r.open_lots.is_empty());
    assert_eq!(r.transfers.len(), 1);
    let t = &r.transfers[0];
    assert_eq!(t.found, TransferFound::Recorded);
    assert_eq!(
        (t.from.as_deref(), t.to.as_deref()),
        (Some("aaa"), Some("bbb"))
    );
    assert_eq!(t.received.as_deref(), Some("2026-03-05"));
    assert_eq!(t.basis, amt("1000.00"));
    assert_eq!(t.uncovered, 0);
    assert!(warning(&r, "realized_transfers").is_some());
    assert!(
        warning(&r, "realized_cash_check").is_none(),
        "{:?}",
        r.warnings
    );
    assert!(warning(&r, "realized_phantom_lots").is_none());

    let export = crate::export::rows::build(&sources, EOY);
    assert!(export.agrees(), "{}", export.reconciliation());
    assert_eq!(export.rows.len(), 1);
    assert_eq!(export.rows[0].acquired, "2025-02-03");
    assert_eq!(export.rows[0].basis, amt("1000.00"));
    assert_eq!(export.rows[0].proceeds, amt("1500.00"));
}

/// The receiving broker keeps no record of the transfer: its sale of shares
/// it never bought is the evidence, so the receipt is inferred, booked on
/// the transfer's day, and the sale pairs against the carried basis.
#[test]
fn a_receipt_with_no_record_is_inferred_from_the_receivers_sale() {
    let receiver = book(
        "bbb",
        vec![],
        vec![trade("2026-03-09", "XYZ", "-10", "1500.00", Effect::Infer)],
        none(),
    );
    let r = compute(&[receiver, sender()], EOY);
    assert_eq!(r.pairs.len(), 1);
    assert_eq!(r.pairs[0].opened, "2025-02-03");
    assert_eq!(r.long_term, amt("500.00"));
    assert_eq!(r.unmatched_closes, 0);
    assert_eq!(r.transfers[0].found, TransferFound::Inferred);
    assert_eq!(r.transfers[0].received.as_deref(), Some("2026-03-02"));
    assert!(
        warning(&r, "realized_cash_check").is_none(),
        "{:?}",
        r.warnings
    );
}

/// A transfer out no other book shows: the lots leave the sending book,
/// nothing is sold, and the transfer is named. The sending account's cash
/// check still balances (the lots took their cost with them).
#[test]
fn an_unmatched_transfer_out_is_named_and_never_a_sale() {
    let lone = book(
        "aaa",
        vec![],
        vec![
            trade("2026-01-05", "XYZ", "10", "-1000.00", Effect::Infer),
            transfer("2026-03-02", "XYZ", "-10"),
            // A later buy and sale of its own: not paired with the lot that
            // left.
            trade("2026-05-01", "XYZ", "2", "-300.00", Effect::Infer),
            trade("2026-05-02", "XYZ", "-2", "320.00", Effect::Infer),
        ],
        none(),
    );
    let r = compute(&[lone], EOY);
    assert_eq!(r.pairs.len(), 1);
    assert_eq!(r.pairs[0].open_cash, amt("-300.00"));
    assert_eq!(r.short_term, amt("20.00"));
    assert!(r.open_lots.is_empty());
    assert_eq!(r.transfers.len(), 1);
    assert_eq!(r.transfers[0].found, TransferFound::Unmatched);
    assert_eq!(r.transfers[0].basis, amt("1000.00"));
    let message = warning(&r, "realized_transfer_unmatched").expect("named");
    assert!(message.contains("NO sale"), "{message}");
    assert!(
        warning(&r, "realized_cash_check").is_none(),
        "{:?}",
        r.warnings
    );
}

/// A loss washed into replacement shares that are then transferred: the
/// deferral and the tacked holding period ride the shares to the receiving
/// broker and land on its sale (§ 1091(d), § 1223(3)).
#[test]
fn a_wash_deferral_travels_with_the_transferred_shares() {
    let washed = book(
        "aaa",
        vec![],
        vec![
            trade("2026-01-05", "XYZ", "10", "-1000.00", Effect::Infer),
            trade("2026-02-02", "XYZ", "-10", "800.00", Effect::Infer),
            trade("2026-02-10", "XYZ", "10", "-850.00", Effect::Infer),
            transfer("2026-03-02", "XYZ", "-10"),
        ],
        none(),
    );
    let receiver = book(
        "bbb",
        vec![],
        vec![trade("2026-04-01", "XYZ", "-10", "1200.00", Effect::Infer)],
        none(),
    );
    let r = compute(&[washed, receiver], EOY);
    assert_eq!(r.wash_sales.disallowed_total, amt("200.00"));
    let sale = r
        .pairs
        .iter()
        .find(|p| p.provider == "bbb")
        .expect("the receiver's sale");
    assert_eq!(sale.open_cash, amt("-850.00"));
    assert_eq!(sale.wash_basis, amt("200.00"));
    // 28 days held on the washed shares move the acquisition back.
    assert_eq!(sale.acquired(), "2026-01-13");
    assert_eq!(sale.gain(), amt("150.00"));
    // The loss is disallowed and comes back through the replacement's sale.
    assert_eq!(r.short_term, amt("150.00"));
    assert_eq!(r.wash_sales.deferred_into_open_basis, Amount::ZERO);
}

/// Part of a lot moves and both parts stay open: each book holds its
/// share of the lot's shares and cash, and the open basis sums exactly.
#[test]
fn a_partly_transferred_lot_is_open_in_both_books() {
    let split = book(
        "aaa",
        vec![],
        vec![
            trade("2026-01-05", "XYZ", "10", "-1000.00", Effect::Infer),
            transfer("2026-03-02", "XYZ", "-4"),
        ],
        none(),
    );
    let receiver = book(
        "bbb",
        vec![],
        vec![transfer("2026-03-03", "XYZ", "4")],
        none(),
    );
    let r = compute(&[receiver, split], EOY);
    assert!(r.pairs.is_empty());
    let mut held: Vec<(&str, i64, Amount)> = r
        .open_lots
        .iter()
        .map(|l| (l.provider.as_str(), l.quantity, l.cost))
        .collect();
    held.sort();
    assert_eq!(
        held,
        vec![
            ("aaa", parse_qty("6").unwrap(), amt("600.00")),
            ("bbb", parse_qty("4").unwrap(), amt("400.00")),
        ]
    );
    assert_eq!(r.open_cost_basis, amt("1000.00"));
    assert!(
        warning(&r, "realized_cash_check").is_none(),
        "{:?}",
        r.warnings
    );
}

/// An incoming transfer no captured broker sent: it carries no basis, so a
/// sale of it is an unmatched close, and both are named.
#[test]
fn an_incoming_transfer_with_no_sender_is_named() {
    let receiver = book(
        "bbb",
        vec![],
        vec![
            transfer("2026-03-05", "XYZ", "10"),
            trade("2026-04-01", "XYZ", "-10", "1500.00", Effect::Infer),
        ],
        none(),
    );
    let r = compute(&[receiver], EOY);
    assert!(r.pairs.is_empty());
    assert_eq!(r.unmatched_closes, 1);
    assert_eq!(r.unmatched_incoming.len(), 1);
    assert!(warning(&r, "realized_transfer_in_unmatched").is_some());
}

/// Transfer fees are named and in no figure.
#[test]
fn a_transfer_fee_is_named_and_in_no_figure() {
    let mut fee_book = sender();
    fee_book.transfer_fees.push(TransferFee {
        provider: "aaa".into(),
        date: "2026-03-02".into(),
        amount: amt("25.00"),
        reference: None,
    });
    let without = compute(&[sender()], EOY);
    let with = compute(&[fee_book], EOY);
    assert_eq!(with.short_term, without.short_term);
    assert_eq!(with.long_term, without.long_term);
    assert_eq!(with.transfer_fees.len(), 1);
    let message = warning(&with, "realized_transfer_fees").expect("named");
    assert!(message.contains("not deductible"), "{message}");
    assert!(message.contains("25.00"), "{message}");
}

/// Rows tagged with another account keep their own FIFO book: a sale there
/// never closes the default account's lot.
#[test]
fn each_account_keeps_its_own_book() {
    let mut other = trade("2026-03-01", "XYZ", "-5", "600.00", Effect::Infer);
    other.account = Some("ACCT2".into());
    let mut bought = trade("2026-02-01", "XYZ", "5", "-450.00", Effect::Infer);
    bought.account = Some("ACCT2".into());
    let r = compute(
        &[book(
            "brk",
            vec![],
            vec![
                trade("2026-01-05", "XYZ", "5", "-500.00", Effect::Infer),
                bought,
                other,
            ],
            none(),
        )],
        EOY,
    );
    assert_eq!(r.providers, vec!["brk", "brk:ACCT2"]);
    assert_eq!(r.pairs.len(), 1);
    assert_eq!(r.pairs[0].provider, "brk:ACCT2");
    assert_eq!(r.pairs[0].open_cash, amt("-450.00"));
    assert_eq!(r.open_lots.len(), 1);
    assert_eq!(r.open_lots[0].provider, "brk");
}

/// The recorded match: the same symbol and quantity at another book, within
/// 10 days either way. Day 10 links; day 11, another quantity or another
/// symbol does not.
#[test]
fn a_recorded_receipt_links_only_within_the_window_and_on_symbol_and_quantity() {
    let cases = [
        ("2026-03-12", "XYZ", "10", true),
        ("2026-02-20", "XYZ", "10", true),
        ("2026-02-19", "XYZ", "10", false),
        ("2026-03-13", "XYZ", "10", false),
        ("2026-03-05", "XYZ", "9", false),
        ("2026-03-05", "ABC", "10", false),
    ];
    for (date, symbol, qty, links) in cases {
        let receiver = book("bbb", vec![], vec![transfer(date, symbol, qty)], none());
        let r = compute(&[sender(), receiver], EOY);
        let found = r.transfers[0].found;
        if links {
            assert_eq!(found, TransferFound::Recorded, "{date} {symbol} {qty}");
        } else {
            assert_ne!(found, TransferFound::Recorded, "{date} {symbol} {qty}");
            assert_eq!(r.unmatched_incoming.len(), 1, "{date} {symbol} {qty}");
        }
    }
}

/// No sale yet: the receiving account's positions capture holds shares its
/// trades never bought, which is the evidence.
#[test]
fn a_receipt_is_inferred_from_the_receivers_positions() {
    let receiver = book(
        "bbb",
        vec![],
        vec![],
        holding("2026-03-20", &[("XYZ", "10")]),
    );
    let r = compute(&[sender(), receiver], EOY);
    assert_eq!(r.transfers[0].found, TransferFound::Inferred);
    assert_eq!(r.transfers[0].to.as_deref(), Some("bbb"));
    assert!(r.pairs.is_empty());
    assert_eq!(r.open_lots.len(), 1);
    assert_eq!(r.open_lots[0].provider, "bbb");
    assert_eq!(r.open_lots[0].opened, "2025-02-03");
    assert_eq!(r.open_cost_basis, amt("1000.00"));
}

/// The positions evidence counts only on or after the transfer out (less
/// the 3-day lead): a capture on the transfer's day infers the receipt, one
/// well before it does not.
#[test]
fn a_positions_capture_before_the_transfer_is_no_evidence() {
    for (as_of, inferred) in [
        ("2026-03-02", true),
        ("2026-02-27", true),
        ("2026-02-26", false),
        ("2026-02-20", false),
    ] {
        let receiver = book("bbb", vec![], vec![], holding(as_of, &[("XYZ", "10")]));
        let r = compute(&[sender(), receiver], EOY);
        let t = &r.transfers[0];
        if inferred {
            assert_eq!(t.found, TransferFound::Inferred, "{as_of}");
        } else {
            assert_eq!(t.found, TransferFound::Unmatched, "{as_of}");
            assert!(r.open_lots.iter().all(|l| l.provider != "bbb"), "{as_of}");
        }
    }
}

/// Two transfers with no record on the receiving side, the first inferred
/// into the book that sends the second: the row the receipt adds shifts
/// that book's rows, and the second transfer still links to its own
/// receipt.
#[test]
fn an_inferred_receipt_into_a_sending_book_keeps_its_transfer_linked() {
    let middle = book(
        "bbb",
        vec![],
        vec![
            trade("2026-01-10", "ABC", "3", "-300.00", Effect::Infer),
            trade("2026-03-09", "XYZ", "-10", "1500.00", Effect::Infer),
            transfer("2026-04-01", "ABC", "-3"),
        ],
        none(),
    );
    let last = book(
        "ccc",
        vec![],
        vec![trade("2026-04-06", "ABC", "-3", "330.00", Effect::Infer)],
        none(),
    );
    let r = compute(&[last, middle, sender()], EOY);
    let routes: Vec<(&str, Option<&str>, TransferFound)> = r
        .transfers
        .iter()
        .map(|t| (t.symbol.as_str(), t.to.as_deref(), t.found))
        .collect();
    assert_eq!(
        routes,
        vec![
            ("XYZ", Some("bbb"), TransferFound::Inferred),
            ("ABC", Some("ccc"), TransferFound::Inferred),
        ]
    );
    assert_eq!(r.pairs.len(), 2);
    assert_eq!(r.short_term, amt("30.00"));
    assert_eq!(r.long_term, amt("500.00"));
}

/// An earlier year whose only default-account row is an incoming transfer
/// leg naming the account (no default mark on the leg), and a sale this
/// year in that account: the default-account numbers another capture or
/// the positions evidence marks put the leg in the default book, so the
/// sale pairs against the transferred lot.
#[test]
fn a_default_account_leg_from_an_earlier_year_joins_the_default_book() {
    let mut leg = transfer("2025-11-04", "XYZ", "10");
    leg.account = Some("ACCT1".into());
    let sending = book(
        "aaa",
        vec![
            trade("2025-02-03", "XYZ", "10", "-1000.00", Effect::Infer),
            transfer("2025-11-02", "XYZ", "-10"),
        ],
        vec![],
        none(),
    );
    let mut receiving = book(
        "rrr",
        vec![leg],
        vec![trade("2026-04-01", "XYZ", "-10", "1500.00", Effect::Infer)],
        none(),
    );
    receiving.default_accounts.insert("ACCT1".into());
    let r = compute(&[sending.clone(), receiving.clone()], EOY);
    assert_eq!(r.providers, vec!["aaa", "rrr"]);
    assert_eq!(r.pairs.len(), 1, "{:?}", r.pairs);
    assert_eq!(r.pairs[0].provider, "rrr");
    assert_eq!(r.long_term, amt("500.00"));
    assert_eq!(r.unmatched_closes, 0);

    // The same mark from the positions evidence alone.
    receiving.default_accounts.clear();
    let mut held = holding("2026-06-01", &[]);
    if let Holdings::Snapshot(snapshot) = &mut held {
        snapshot.default_accounts.insert("ACCT1".into());
    }
    receiving.history.as_mut().unwrap().holdings = held;
    let r = compute(&[sending, receiving], EOY);
    assert_eq!(r.providers, vec!["aaa", "rrr"]);
    assert_eq!(r.pairs.len(), 1);
}

/// One leg of a split at the receiving broker, in action `id`.
fn split_leg(date: &str, symbol: &str, qty: &str, ratio: Option<(i64, i64)>) -> Trade {
    let mut t = trade(date, symbol, qty, "0", Effect::Split);
    t.split = Some(SplitLeg {
        action: Some(format!("{date}:{symbol}")),
        ratio: ratio.and_then(|(n, o)| Ratio::of(n, o)),
        cusip: None,
        cash_in_lieu: false,
    });
    t
}

/// Shares transferred in, then split at the receiving broker, then sold:
/// the lots that came with the transfer are split too, so every new share
/// sold finds its basis. A 4-for-1 split sells 40 new shares against the
/// 10 old ones' 1,000.00; a 1-for-10 split sells the one new share.
#[test]
fn shares_split_after_a_transfer_in_carry_their_lots_through_the_split() {
    for ((new, old), held, sold) in [((4, 1), "40", "-40"), ((1, 10), "1", "-1")] {
        let receiver = book(
            "bbb",
            vec![],
            vec![
                transfer("2026-03-05", "XYZ", "10"),
                split_leg("2026-04-01", "XYZ", "-10", Some((new, old))),
                split_leg("2026-04-01", "XYZ", held, None),
                trade("2026-05-01", "XYZ", sold, "1500.00", Effect::Infer),
            ],
            none(),
        );
        let r = compute(&[sender(), receiver], EOY);
        assert_eq!(r.unmatched_closes, 0, "{new}:{old}");
        assert!(r.open_lots.is_empty(), "{new}:{old}: {:?}", r.open_lots);
        assert_eq!(r.long_term, amt("500.00"), "{new}:{old}");
        assert_eq!(r.pairs.len(), 1, "{new}:{old}");
        assert_eq!(r.pairs[0].opened, "2025-02-03");
        assert!(
            r.splits[0].problems.is_empty(),
            "{new}:{old}: {:?}",
            r.splits[0].problems
        );
    }
}

/// The receiving book: `rows`, then a 4-for-1 split of XYZ on `split` (the
/// broker's legs for `held` old shares) and a sale of `sold` new shares.
fn split_receiver(
    provider: &str,
    rows: Vec<Trade>,
    split: &str,
    held: i64,
    sold: (&str, &str),
) -> ProviderTrades {
    let mut rows = rows;
    rows.extend([
        split_leg(split, "XYZ", &format!("-{held}"), Some((4, 1))),
        split_leg(split, "XYZ", &format!("{}", held * 4), None),
        trade("2026-06-01", "XYZ", sold.0, sold.1, Effect::Infer),
    ]);
    book(provider, vec![], rows, none())
}

/// One sender, two transfers of 10 to the same receiver, then a 4-for-1
/// split there and all 80 new shares sold: the sender's rows are split
/// once, never once per transfer.
#[test]
fn two_transfers_from_one_sender_are_split_once() {
    let sender = book(
        "aaa",
        vec![trade("2025-02-03", "XYZ", "20", "-2000.00", Effect::Infer)],
        vec![
            transfer("2026-03-02", "XYZ", "-10"),
            transfer("2026-03-16", "XYZ", "-10"),
        ],
        holding("2026-05-01", &[]),
    );
    let receiver = split_receiver(
        "bbb",
        vec![
            transfer("2026-03-05", "XYZ", "10"),
            transfer("2026-03-19", "XYZ", "10"),
        ],
        "2026-04-01",
        20,
        ("-80", "3000.00"),
    );
    let r = compute(&[sender, receiver], EOY);
    assert_eq!(r.unmatched_closes, 0);
    assert!(r.open_lots.is_empty(), "{:?}", r.open_lots);
    assert!(r.phantom_lots.is_empty(), "{:?}", r.phantom_lots);
    assert_eq!(r.long_term, amt("1000.00"));
}

/// A sender that transfers half its lot and sells the rest before the
/// split: its sale is in the same units as its lot, so nothing is left
/// open or over-closed.
#[test]
fn a_senders_sale_before_the_split_is_in_the_same_units_as_its_lot() {
    let sender = book(
        "aaa",
        vec![trade("2025-02-03", "XYZ", "20", "-2000.00", Effect::Infer)],
        vec![
            transfer("2026-03-02", "XYZ", "-10"),
            trade("2026-03-20", "XYZ", "-10", "1400.00", Effect::Infer),
        ],
        holding("2026-05-01", &[]),
    );
    let receiver = split_receiver(
        "bbb",
        vec![transfer("2026-03-05", "XYZ", "10")],
        "2026-04-01",
        10,
        ("-40", "1500.00"),
    );
    let r = compute(&[sender, receiver], EOY);
    assert_eq!(r.unmatched_closes, 0);
    assert!(r.open_lots.is_empty(), "{:?}", r.open_lots);
    assert!(r.phantom_lots.is_empty(), "{:?}", r.phantom_lots);
    // 1,400.00 − 1,000.00 at the sender, 1,500.00 − 1,000.00 at the receiver.
    assert_eq!(r.long_term, amt("900.00"));
}

/// A sender whose positions capture from the year start counts the old
/// shares: it is restated with its rows, so its carried lot is no phantom.
#[test]
fn a_senders_holdings_before_the_split_are_read_in_the_new_shares() {
    let sender = book(
        "aaa",
        vec![trade("2025-02-03", "XYZ", "20", "-2000.00", Effect::Infer)],
        vec![transfer("2026-03-02", "XYZ", "-10")],
        holding("2026-01-02", &[("XYZ", "20")]),
    );
    let receiver = split_receiver(
        "bbb",
        vec![transfer("2026-03-05", "XYZ", "10")],
        "2026-04-01",
        10,
        ("-40", "1500.00"),
    );
    let r = compute(&[sender, receiver], EOY);
    assert!(r.phantom_lots.is_empty(), "{:?}", r.phantom_lots);
    assert_eq!(r.unmatched_closes, 0);
    assert_eq!(r.long_term, amt("500.00"));
    // The sender's other 10 old shares are 40 new ones, still open.
    assert_eq!(r.open_lots.len(), 1, "{:?}", r.open_lots);
    assert_eq!(r.open_lots[0].quantity, 40_000_000);
}

/// A sender that kept shares through the split, which its broker dates a
/// day apart from the receiver's: its own split restated its rows, and the
/// receiver's does not restate them again. The chain runs back through a
/// middle book that kept none.
#[test]
fn a_split_both_brokers_carry_a_day_apart_is_applied_once() {
    let first = book(
        "aaa",
        vec![trade("2025-02-03", "XYZ", "20", "-2000.00", Effect::Infer)],
        vec![
            transfer("2026-03-02", "XYZ", "-10"),
            split_leg("2026-03-31", "XYZ", "-10", Some((4, 1))),
            split_leg("2026-03-31", "XYZ", "40", None),
        ],
        holding("2026-05-01", &[("XYZ", "40")]),
    );
    let middle = book(
        "ccc",
        vec![],
        vec![
            transfer("2026-03-05", "XYZ", "10"),
            transfer("2026-03-09", "XYZ", "-10"),
        ],
        holding("2026-05-01", &[]),
    );
    let last = split_receiver(
        "bbb",
        vec![transfer("2026-03-12", "XYZ", "10")],
        "2026-04-01",
        10,
        ("-40", "1500.00"),
    );
    let r = compute(&[first, middle, last], EOY);
    assert_eq!(r.unmatched_closes, 0);
    assert!(r.phantom_lots.is_empty(), "{:?}", r.phantom_lots);
    assert_eq!(r.long_term, amt("500.00"));
    assert_eq!(r.open_lots.len(), 1, "{:?}", r.open_lots);
    assert_eq!(r.open_lots[0].quantity, 40_000_000);
}

/// A put received by a linked transfer before a 2-for-1 split of its
/// underlying at the receiving broker: the sender's lot is re-keyed to the
/// adjusted contract with the receiver's rows, so closing the two new puts
/// finds it.
#[test]
fn an_option_received_before_a_split_is_re_keyed_at_its_sender_too() {
    let old_put = "XYZ 2026-12-18 put 40.00";
    let new_put = "XYZ 2026-12-18 put 20.00";
    let opt = |date: &str, symbol: &str, qty: &str, cash: &str, effect: Effect| {
        super::tests::option_trade(date, symbol, qty, cash, effect, "2026-12-18")
    };
    let sender = book(
        "aaa",
        vec![],
        vec![
            opt("2026-02-02", old_put, "1", "-200.00", Effect::Opening),
            transfer("2026-03-02", old_put, "-1"),
        ],
        holding("2026-05-01", &[]),
    );
    let receiver = book(
        "bbb",
        vec![],
        vec![
            trade("2026-03-01", "XYZ", "100", "-5000.00", Effect::Opening),
            transfer("2026-03-05", old_put, "1"),
            split_leg("2026-06-01", "XYZ", "-100", Some((2, 1))),
            split_leg("2026-06-01", "XYZ", "200", None),
            opt("2026-07-01", new_put, "-2", "300.00", Effect::Closing),
        ],
        none(),
    );
    let r = compute(&[sender, receiver], EOY);
    assert_eq!(r.unmatched_closes, 0, "{:?}", r.warnings);
    assert_eq!(r.short_term, amt("100.00"));
    assert_eq!(r.open_lots.len(), 1, "only the shares: {:?}", r.open_lots);
}

/// Puts at strikes 40 and 20, both received by linked transfer before a
/// 2-for-1 split at the receiving broker: the sender's lots are re-keyed
/// together, so the 40 becomes two at 20 and the 20 two at 10, in either
/// row order, and each closes against its own cost.
#[test]
fn a_spread_received_before_a_split_keeps_two_contracts_at_its_sender() {
    let put = |strike: &str| format!("XYZ 2026-12-18 put {strike}");
    let opt = |date: &str, symbol: &str, qty: &str, cash: &str, effect: Effect| {
        super::tests::option_trade(date, symbol, qty, cash, effect, "2026-12-18")
    };
    for high_first in [true, false] {
        let mut opens = vec![
            (put("40.00"), "-500.00", "2026-03-02"),
            (put("20.00"), "-100.00", "2026-03-03"),
        ];
        if !high_first {
            opens.reverse();
        }
        let mut sent = Vec::new();
        let mut received = vec![trade(
            "2026-03-01",
            "XYZ",
            "100",
            "-5000.00",
            Effect::Opening,
        )];
        for (symbol, cash, day) in &opens {
            sent.push(opt("2026-02-02", symbol, "1", cash, Effect::Opening));
            sent.push(transfer(day, symbol, "-1"));
            let arrived = format!("2026-03-{:02}", day[8..].parse::<u32>().unwrap() + 3);
            received.push(transfer(&arrived, symbol, "1"));
        }
        received.extend([
            split_leg("2026-06-01", "XYZ", "-100", Some((2, 1))),
            split_leg("2026-06-01", "XYZ", "200", None),
            opt("2026-07-01", &put("20.00"), "-2", "800.00", Effect::Closing),
            opt("2026-07-01", &put("10.00"), "-2", "160.00", Effect::Closing),
        ]);
        let sender = book("aaa", vec![], sent, holding("2026-05-01", &[]));
        let receiver = book("bbb", vec![], received, none());
        let r = compute(&[sender, receiver], EOY);
        assert_eq!(r.unmatched_closes, 0, "high first: {high_first}");
        // 800.00 − 500.00 and 160.00 − 100.00.
        assert_eq!(r.short_term, amt("360.00"), "high first: {high_first}");
        assert_eq!(r.open_lots.len(), 1, "only the shares: {:?}", r.open_lots);
    }
}

/// One sender's puts at strikes 40 and 20 sent to two books, both of which
/// carry the same 2-for-1 split: the sender's rows are re-keyed in one
/// pass, so the 40 is not moved on to the 10 with the 20.
#[test]
fn a_spread_sent_to_two_books_that_both_split_is_re_keyed_once() {
    let put = |strike: &str| format!("XYZ 2026-12-18 put {strike}");
    let opt = |date: &str, symbol: &str, qty: &str, cash: &str, effect: Effect| {
        super::tests::option_trade(date, symbol, qty, cash, effect, "2026-12-18")
    };
    let sender = book(
        "aaa",
        vec![],
        vec![
            opt("2026-02-02", &put("40.00"), "1", "-500.00", Effect::Opening),
            opt("2026-02-02", &put("20.00"), "1", "-100.00", Effect::Opening),
            transfer("2026-03-02", &put("40.00"), "-1"),
            transfer("2026-03-09", &put("20.00"), "-1"),
        ],
        holding("2026-05-01", &[]),
    );
    let receiver = |provider: &str, arrived: &str, old: &str, new: &str, cash: &str| {
        book(
            provider,
            vec![],
            vec![
                trade("2026-03-01", "XYZ", "100", "-5000.00", Effect::Opening),
                transfer(arrived, &put(old), "1"),
                split_leg("2026-06-01", "XYZ", "-100", Some((2, 1))),
                split_leg("2026-06-01", "XYZ", "200", None),
                opt("2026-07-01", &put(new), "-2", cash, Effect::Closing),
            ],
            none(),
        )
    };
    let r = compute(
        &[
            sender,
            receiver("bbb", "2026-03-05", "40.00", "20.00", "800.00"),
            receiver("ccc", "2026-03-12", "20.00", "10.00", "160.00"),
        ],
        EOY,
    );
    assert_eq!(r.unmatched_closes, 0);
    // 800.00 − 500.00 and 160.00 − 100.00.
    assert_eq!(r.short_term, amt("360.00"));
    assert_eq!(r.open_lots.len(), 2, "only the shares: {:?}", r.open_lots);
}

/// One split leg in action `action`, for a split that renames the shares.
fn renaming_leg(
    date: &str,
    symbol: &str,
    qty: &str,
    action: &str,
    ratio: Option<(i64, i64)>,
) -> Trade {
    let mut t = split_leg(date, symbol, qty, ratio);
    if let Some(leg) = t.split.as_mut() {
        leg.action = Some(action.into());
    }
    t
}

/// Shares received before two splits at the receiving broker, the first
/// renaming XYZ to XYZN 3-for-1 and the second 2-for-1: the sender's kept
/// shares go through both, one day after the other, so its 10 old shares
/// are 60 new ones.
#[test]
fn a_sender_follows_a_rename_and_then_a_split_in_turn() {
    let sender = book(
        "aaa",
        vec![trade("2025-02-03", "XYZ", "20", "-2000.00", Effect::Infer)],
        vec![transfer("2026-03-02", "XYZ", "-10")],
        holding("2026-01-02", &[("XYZ", "20")]),
    );
    let receiver = book(
        "bbb",
        vec![],
        vec![
            transfer("2026-03-05", "XYZ", "10"),
            renaming_leg("2026-04-01", "XYZ", "-10", "rename", Some((3, 1))),
            renaming_leg("2026-04-01", "XYZN", "30", "rename", None),
            split_leg("2026-05-01", "XYZN", "-30", Some((2, 1))),
            split_leg("2026-05-01", "XYZN", "60", None),
            trade("2026-06-01", "XYZN", "-60", "1500.00", Effect::Infer),
        ],
        none(),
    );
    let r = compute(&[sender, receiver], EOY);
    assert_eq!(r.unmatched_closes, 0);
    assert!(r.phantom_lots.is_empty(), "{:?}", r.phantom_lots);
    assert_eq!(r.long_term, amt("500.00"));
    assert_eq!(r.open_lots.len(), 1, "{:?}", r.open_lots);
    assert_eq!(r.open_lots[0].symbol, "XYZN");
    assert_eq!(r.open_lots[0].quantity, 60_000_000);
}

/// A sender that split its own shares, a day before the receiver, after
/// transferring out a put it had held since the year before: only the put
/// is left to restate there, and its positions capture from the year start
/// is re-keyed to the two new puts, so the carried lot is no phantom.
#[test]
fn a_contract_left_to_restate_alone_is_re_keyed_in_the_senders_holdings() {
    let old_put = "XYZ 2026-12-18 put 40.00";
    let new_put = "XYZ 2026-12-18 put 20.00";
    let opt = |date: &str, symbol: &str, qty: &str, cash: &str, effect: Effect| {
        super::tests::option_trade(date, symbol, qty, cash, effect, "2026-12-18")
    };
    let mut held = holding("2026-01-02", &[("XYZ", "100")]);
    if let Holdings::Snapshot(h) = &mut held {
        h.options = Ok([(old_put.to_string(), parse_qty("1").unwrap())]
            .into_iter()
            .collect());
    }
    let sender = book(
        "aaa",
        vec![
            trade("2025-02-03", "XYZ", "100", "-5000.00", Effect::Opening),
            opt("2025-11-03", old_put, "1", "-500.00", Effect::Opening),
        ],
        vec![
            transfer("2026-03-02", old_put, "-1"),
            split_leg("2026-06-01", "XYZ", "-100", Some((2, 1))),
            split_leg("2026-06-01", "XYZ", "200", None),
        ],
        held,
    );
    let receiver = book(
        "bbb",
        vec![],
        vec![
            trade("2026-03-01", "XYZ", "100", "-5000.00", Effect::Opening),
            transfer("2026-03-05", old_put, "1"),
            split_leg("2026-06-02", "XYZ", "-100", Some((2, 1))),
            split_leg("2026-06-02", "XYZ", "200", None),
            opt("2026-07-01", new_put, "-2", "800.00", Effect::Closing),
        ],
        none(),
    );
    let r = compute(&[sender, receiver], EOY);
    assert!(r.phantom_lots.is_empty(), "{:?}", r.phantom_lots);
    assert_eq!(r.unmatched_closes, 0);
    assert_eq!(r.short_term, amt("300.00"));
    assert_eq!(r.open_lots.len(), 2, "only the shares: {:?}", r.open_lots);
}

/// One sender's shares of two companies, sent to a book that splits XYZ
/// 4-for-1 on 1 April and ABC 2-for-1 on 4 April. The sender sells ABC on
/// 2 April, between the two: its sale is restated by ABC's own split, not
/// left in the old shares because XYZ's split came first.
#[test]
fn two_shares_split_days_apart_are_each_restated_to_their_own_day() {
    let sender = book(
        "aaa",
        vec![
            trade("2025-02-03", "XYZ", "10", "-1000.00", Effect::Infer),
            trade("2025-02-03", "ABC", "20", "-2000.00", Effect::Infer),
        ],
        vec![
            transfer("2026-03-02", "XYZ", "-10"),
            transfer("2026-03-02", "ABC", "-10"),
            trade("2026-04-02", "ABC", "-10", "1400.00", Effect::Infer),
        ],
        holding("2026-05-01", &[]),
    );
    let receiver = book(
        "bbb",
        vec![],
        vec![
            transfer("2026-03-05", "XYZ", "10"),
            transfer("2026-03-05", "ABC", "10"),
            split_leg("2026-04-01", "XYZ", "-10", Some((4, 1))),
            split_leg("2026-04-01", "XYZ", "40", None),
            split_leg("2026-04-04", "ABC", "-10", Some((2, 1))),
            split_leg("2026-04-04", "ABC", "20", None),
            trade("2026-06-01", "XYZ", "-40", "1500.00", Effect::Infer),
            trade("2026-06-01", "ABC", "-20", "1300.00", Effect::Infer),
        ],
        none(),
    );
    let r = compute(&[sender, receiver], EOY);
    assert_eq!(r.unmatched_closes, 0);
    assert!(r.open_lots.is_empty(), "{:?}", r.open_lots);
    assert!(r.phantom_lots.is_empty(), "{:?}", r.phantom_lots);
    // XYZ 1,500.00 − 1,000.00; ABC 1,400.00 − 1,000.00 and 1,300.00 − 1,000.00.
    assert_eq!(r.long_term, amt("1200.00"));
}
