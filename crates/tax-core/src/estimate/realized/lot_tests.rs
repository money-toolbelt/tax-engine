//! Specific identification ([`Trade::lot`]) and the one-purchase rule of
//! the wash pass ([`LotRef::split_purchase`]), each on a synthetic book.
//! Every figure is hand-checked in the comment above its assertion.

use super::tests::{amt, of, trade, EOY};
use super::*;

fn named(mut t: Trade, key: &str, acquired: &str, split_purchase: bool) -> Trade {
    t.lot = Some(LotRef {
        key: key.into(),
        acquired: acquired.into(),
        cost: None,
        split_purchase,
    });
    t
}

/// A sale naming the basis `cost` of the shares it closes.
fn costed(t: Trade, key: &str, acquired: &str, cost: &str) -> Trade {
    let mut t = named(t, key, acquired, false);
    t.lot.as_mut().unwrap().cost = Some(amt(cost));
    t
}

fn in_book(mut t: Trade, book: &str) -> Trade {
    t.account = Some(book.into());
    t
}

/// Two lots of AAA, the older cheaper: 1 share at 10 (Jan 5), 1 at 50
/// (Feb 2). A sale of 1 share for 40 on Jun 1.
fn two_lots(sale: Trade) -> RealizedYtd {
    compute(
        &[of(vec![
            named(
                trade("2026-01-05", "AAA", "1", "-10.00", Effect::Opening),
                "old",
                "2026-01-05",
                false,
            ),
            named(
                trade("2026-02-02", "AAA", "1", "-50.00", Effect::Opening),
                "new",
                "2026-02-02",
                false,
            ),
            sale,
        ])],
        EOY,
    )
}

fn sale() -> Trade {
    trade("2026-06-01", "AAA", "-1", "40.00", Effect::Closing)
}

#[test]
fn a_sale_closes_the_lot_it_names_first() {
    // The newer lot: 40 − 50 = −10, where FIFO would book 40 − 10 = 30.
    let r = two_lots(named(sale(), "new", "2026-02-02", false));
    assert_eq!(r.short_term, amt("-10.00"));
    assert_eq!(r.open_cost_basis, amt("10.00"));
}

#[test]
fn a_key_no_lot_carries_falls_back_to_the_day_then_to_fifo() {
    // No lot is keyed `other`; the Feb 2 lot is acquired that day: −10.
    let r = two_lots(named(sale(), "other", "2026-02-02", false));
    assert_eq!(r.short_term, amt("-10.00"));
    // Neither key nor day: the oldest lot, 40 − 10 = 30.
    let r = two_lots(named(sale(), "other", "2026-03-03", false));
    assert_eq!(r.short_term, amt("30.00"));
    // No name at all: FIFO, as before.
    let r = two_lots(sale());
    assert_eq!(r.short_term, amt("30.00"));
}

#[test]
fn a_named_lot_closed_in_part_keeps_its_rest() {
    // 2 shares at 100 (Mar 2), named; 1 at 30 (Jan 5). Selling 1 of the
    // named lot for 40: 40 − 50 = −10; its other share (50) and the Jan 5
    // share (30) stay open: 80.
    let r = compute(
        &[of(vec![
            trade("2026-01-05", "AAA", "1", "-30.00", Effect::Opening),
            named(
                trade("2026-03-02", "AAA", "2", "-100.00", Effect::Opening),
                "k",
                "2026-03-02",
                false,
            ),
            named(
                trade("2026-06-01", "AAA", "-1", "40.00", Effect::Closing),
                "k",
                "2026-03-02",
                false,
            ),
        ])],
        EOY,
    );
    assert_eq!(r.short_term, amt("-10.00"));
    assert_eq!(r.open_cost_basis, amt("80.00"));
}

/// A purchase of AAA on Mar 2 listed as two lots, `sold` (1 share at 100)
/// and `held` (1 share at 100), and the sold lot's sale for 60 on Mar 20.
fn one_purchase(split_purchase: bool) -> RealizedYtd {
    compute(
        &[of(vec![
            named(
                trade("2026-03-02", "AAA", "1", "-100.00", Effect::Opening),
                "sold",
                "2026-03-02",
                split_purchase,
            ),
            named(
                trade("2026-03-02", "AAA", "1", "-100.00", Effect::Opening),
                "held",
                "2026-03-02",
                split_purchase,
            ),
            named(
                trade("2026-03-20", "AAA", "-1", "60.00", Effect::Closing),
                "sold",
                "2026-03-02",
                split_purchase,
            ),
        ])],
        EOY,
    )
}

#[test]
fn the_rest_of_a_split_purchase_is_never_its_own_sales_replacement() {
    // One purchase: the −40 loss stands, and the sale is named.
    let r = one_purchase(true);
    assert_eq!(r.short_term, amt("-40.00"));
    assert_eq!(r.wash_sales.disallowed_total, Amount::ZERO);
    assert_eq!(r.wash_sales.same_purchase.len(), 1);
    assert_eq!(r.wash_sales.same_purchase[0].symbol, "AAA");
    // Lots that are each their own purchase: the held one, bought 18 days
    // before the sale, replaces it; the 40 defers into its open basis.
    let r = one_purchase(false);
    assert_eq!(r.wash_sales.disallowed_total, amt("40.00"));
    assert_eq!(r.short_term, Amount::ZERO);
    assert!(r.wash_sales.same_purchase.is_empty());
}

#[test]
fn another_days_purchase_still_replaces_a_split_purchases_loss() {
    // The same loss, and a second purchase of AAA on Mar 25 in the same
    // book: a separate purchase, so it replaces the sale (−40 disallowed).
    let r = compute(
        &[of(vec![
            named(
                trade("2026-03-02", "AAA", "1", "-100.00", Effect::Opening),
                "sold",
                "2026-03-02",
                true,
            ),
            named(
                trade("2026-03-20", "AAA", "-1", "60.00", Effect::Closing),
                "sold",
                "2026-03-02",
                true,
            ),
            named(
                trade("2026-03-25", "AAA", "1", "-70.00", Effect::Opening),
                "later",
                "2026-03-25",
                true,
            ),
        ])],
        EOY,
    );
    assert_eq!(r.wash_sales.disallowed_total, amt("40.00"));
    assert!(r.wash_sales.same_purchase.is_empty());
}

#[test]
fn a_close_never_takes_a_lot_of_the_other_direction() {
    // A short lot of AAA keyed `k` (opened by a sale of 1 for 60) and a long
    // one bought for 10: a sale closing `k` closes the long lot (40 − 10 =
    // 30) and leaves the short one open.
    let r = compute(
        &[of(vec![
            named(
                trade("2026-01-05", "AAA", "-1", "60.00", Effect::Opening),
                "k",
                "2026-01-05",
                false,
            ),
            trade("2026-01-06", "AAA", "1", "-10.00", Effect::Opening),
            named(
                trade("2026-06-01", "AAA", "-1", "40.00", Effect::Closing),
                "k",
                "2026-01-05",
                false,
            ),
        ])],
        EOY,
    );
    assert_eq!(r.short_term, amt("30.00"));
}

#[test]
fn a_sale_naming_its_cost_finds_the_same_day_lot_of_that_basis() {
    // Two lots of Mar 2: 1 share at 150 first, 2 shares at 200. A sale of
    // 1 share naming a cost of 100 is half the 200 lot: 120 − 100 = 20.
    let lots = || {
        vec![
            trade("2026-03-02", "AAA", "1", "-150.00", Effect::Opening),
            trade("2026-03-02", "AAA", "2", "-200.00", Effect::Opening),
        ]
    };
    let sale = || trade("2026-06-01", "AAA", "-1", "120.00", Effect::Closing);
    let mut book = lots();
    book.push(costed(sale(), "none", "2026-03-02", "100.00"));
    assert_eq!(compute(&[of(book)], EOY).short_term, amt("20.00"));
    // Naming no cost, the day alone: the first lot, 120 − 150 = −30.
    let mut book = lots();
    book.push(named(sale(), "none", "2026-03-02", false));
    assert_eq!(compute(&[of(book)], EOY).short_term, amt("-30.00"));
}

#[test]
fn a_lot_outside_the_sales_purchase_still_replaces_it() {
    // The sold lot is one of a split purchase; the held lot the same day is
    // a plain purchase, or a split purchase in another book: either is a
    // separate purchase, so it replaces the sale (−40 disallowed).
    let sold = |book: &str| {
        vec![
            in_book(
                named(
                    trade("2026-03-02", "AAA", "1", "-100.00", Effect::Opening),
                    "sold",
                    "2026-03-02",
                    true,
                ),
                book,
            ),
            in_book(
                named(
                    trade("2026-03-20", "AAA", "-1", "60.00", Effect::Closing),
                    "sold",
                    "2026-03-02",
                    true,
                ),
                book,
            ),
        ]
    };
    let plain = trade("2026-03-02", "AAA", "1", "-100.00", Effect::Opening);
    let mut book = sold("a");
    book.insert(1, in_book(plain, "a"));
    let r = compute(&[of(book)], EOY);
    assert_eq!(r.wash_sales.disallowed_total, amt("40.00"));
    assert!(r.wash_sales.same_purchase.is_empty());

    let other = in_book(
        named(
            trade("2026-03-02", "AAA", "1", "-100.00", Effect::Opening),
            "held",
            "2026-03-02",
            true,
        ),
        "b",
    );
    let mut book = sold("a");
    book.insert(1, other);
    let r = compute(&[of(book)], EOY);
    assert_eq!(r.wash_sales.disallowed_total, amt("40.00"));
    assert!(r.wash_sales.same_purchase.is_empty());
}

#[test]
fn a_lot_of_the_purchase_sold_before_the_loss_is_not_named() {
    // One purchase of Mar 2 in two lots: one sold at a gain on Mar 10, the
    // other at a loss on Mar 20. The first held no shares at the loss, so
    // no separate purchase could have replaced it: nothing to name.
    let r = compute(
        &[of(vec![
            named(
                trade("2026-03-02", "AAA", "1", "-100.00", Effect::Opening),
                "a",
                "2026-03-02",
                true,
            ),
            named(
                trade("2026-03-02", "AAA", "1", "-100.00", Effect::Opening),
                "b",
                "2026-03-02",
                true,
            ),
            named(
                trade("2026-03-10", "AAA", "-1", "110.00", Effect::Closing),
                "a",
                "2026-03-02",
                true,
            ),
            named(
                trade("2026-03-20", "AAA", "-1", "60.00", Effect::Closing),
                "b",
                "2026-03-02",
                true,
            ),
        ])],
        EOY,
    );
    assert_eq!(r.short_term, amt("-30.00"));
    assert!(
        r.wash_sales.same_purchase.is_empty(),
        "{:?}",
        r.wash_sales.same_purchase
    );
}
