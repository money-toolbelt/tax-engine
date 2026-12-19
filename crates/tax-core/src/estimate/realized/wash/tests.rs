use super::super::tests::{amt, of, option_trade, trade, EOY};
use super::super::*;

/// WASH SALES — the year-figure identity. A loss whose replacement lot
/// is still OPEN at capture end defers OUT of the year: buy 10 @ −1000,
/// sell 10 @ +600 (a $400 loss), re-buy 10 @ −650 within the window and
/// hold. Disallowed 400, all deferred into the open lot: short_term
/// becomes 0 (the loss is not deductible this year) and the open basis
/// carries 650 + 400.
#[test]
fn a_washed_loss_into_an_open_replacement_defers_out_of_the_year() {
    let r = compute(
        &[of(vec![
            trade("2026-03-02", "WSH", "10", "-1000.00", Effect::Opening),
            trade("2026-03-10", "WSH", "-10", "600.00", Effect::Closing),
            trade("2026-03-20", "WSH", "10", "-650.00", Effect::Opening),
        ])],
        EOY,
    );
    assert_eq!(r.wash_sales.disallowed_total, amt("400.00"));
    assert_eq!(r.wash_sales.deferred_into_open_basis, amt("400.00"));
    assert_eq!(r.wash_sales.pairs_affected, 1);
    assert_eq!(
        r.short_term,
        Amount::ZERO,
        "the loss is disallowed this year"
    );
    assert_eq!(
        r.open_cost_basis,
        amt("1050.00"),
        "650 basis + 400 deferred"
    );
    let w = r
        .warnings
        .iter()
        .find(|w| w.code == "realized_wash_sales")
        .expect("the wash scope is named");
    assert!(w.message.contains("ARE detected"), "{}", w.message);
    assert!(w.message.contains("$400.00"), "{}", w.message);
    assert!(w.message.contains("spouse"), "{}", w.message);
    assert!(w.message.contains("NARROWER"), "{}", w.message);
}

/// A replacement CLOSED within the year nets out: the deferral raises
/// the replacement's basis, and that basis comes back out of its own
/// close inside the same figure — disallowed is counted, the year's
/// short_term is untouched (identical to the no-wash sum).
#[test]
fn a_washed_loss_into_a_closed_replacement_nets_out_intra_year() {
    let r = compute(
        &[of(vec![
            trade("2026-03-02", "WSH", "10", "-1000.00", Effect::Opening),
            trade("2026-03-10", "WSH", "-10", "600.00", Effect::Closing), // −400
            trade("2026-03-20", "WSH", "10", "-650.00", Effect::Opening),
            trade("2026-04-05", "WSH", "-10", "700.00", Effect::Closing), // +50
        ])],
        EOY,
    );
    assert_eq!(r.wash_sales.disallowed_total, amt("400.00"));
    assert_eq!(r.wash_sales.deferred_into_open_basis, Amount::ZERO);
    assert_eq!(
        r.short_term,
        amt("-350.00"),
        "−400 + 50: the intra-year wash nets to the plain cash sum"
    );
}

/// The window is ±30 DAYS: a replacement 31 days out is NOT a wash.
#[test]
fn a_replacement_outside_the_window_is_not_a_wash() {
    let r = compute(
        &[of(vec![
            trade("2026-03-02", "WSH", "10", "-1000.00", Effect::Opening),
            trade("2026-03-10", "WSH", "-10", "600.00", Effect::Closing),
            trade("2026-04-10", "WSH", "10", "-650.00", Effect::Opening), // day 31
        ])],
        EOY,
    );
    assert_eq!(r.wash_sales.disallowed_total, Amount::ZERO);
    assert_eq!(r.short_term, amt("-400.00"), "the loss stands");
    // …and exactly 30 days out IS one (the boundary is inclusive).
    let r = compute(
        &[of(vec![
            trade("2026-03-02", "WSH", "10", "-1000.00", Effect::Opening),
            trade("2026-03-10", "WSH", "-10", "600.00", Effect::Closing),
            trade("2026-04-09", "WSH", "10", "-650.00", Effect::Opening), // day 30
        ])],
        EOY,
    );
    assert_eq!(r.wash_sales.disallowed_total, amt("400.00"));
}

/// A lot cannot replace the shares sold OUT of it: a lone round trip at
/// a loss (its only same-window acquisition is its own source lot) is
/// not a wash of itself.
#[test]
fn a_lots_own_source_shares_are_not_its_replacement() {
    let r = compute(
        &[of(vec![
            trade("2026-03-02", "WSH", "10", "-1000.00", Effect::Opening),
            trade("2026-03-10", "WSH", "-10", "600.00", Effect::Closing),
        ])],
        EOY,
    );
    assert_eq!(r.wash_sales.disallowed_total, Amount::ZERO);
    assert_eq!(r.short_term, amt("-400.00"));
}

/// CROSS-BROKERAGE: a schw loss washed by an rhd re-buy of the same
/// ticker — the real edge each broker's own 1099-B misses, and the
/// reason identity matches across every captured book.
#[test]
fn a_wash_is_detected_across_brokerages() {
    let schw = of(vec![
        trade("2026-03-02", "XBRK", "10", "-1000.00", Effect::Opening),
        trade("2026-03-10", "XBRK", "-10", "600.00", Effect::Closing), // −400
    ]);
    let mut rhd_buy = trade("2026-03-15", "XBRK", "10", "-620.00", Effect::Infer);
    rhd_buy.signing = CashSigning::DerivedAtLift;
    let mut rhd = of(vec![rhd_buy]);
    rhd.provider = "rhd".into();
    let r = compute(&[schw, rhd], EOY);
    assert_eq!(r.wash_sales.disallowed_total, amt("400.00"));
    assert_eq!(
        r.wash_sales.deferred_into_open_basis,
        amt("400.00"),
        "the rhd replacement is still open"
    );
    assert_eq!(r.short_term, Amount::ZERO);
}

/// Direction-aware (§ 1091(e) treated symmetrically): a loss closing a
/// SHORT washes against a re-SHORT within the window, and a re-BUY of
/// the same ticker does NOT replace a short.
#[test]
fn short_side_washes_match_direction() {
    // Short at 500, buy back at 900 (−400 loss), re-short within window.
    let r = compute(
        &[of(vec![
            trade("2026-03-02", "SHT", "-10", "500.00", Effect::Opening),
            trade("2026-03-10", "SHT", "10", "-900.00", Effect::Closing),
            trade("2026-03-15", "SHT", "-10", "520.00", Effect::Opening),
        ])],
        EOY,
    );
    assert_eq!(r.wash_sales.disallowed_total, amt("400.00"));
    assert!(
        r.pairs.iter().all(|p| p.wash_tacked_days == 0),
        "a short sale's property is acquired at the cover: nothing tacks"
    );
    // Same loss but the later trade is a long BUY: wrong direction, no wash.
    let r = compute(
        &[of(vec![
            trade("2026-03-02", "SHT", "-10", "500.00", Effect::Opening),
            trade("2026-03-10", "SHT", "10", "-900.00", Effect::Closing),
            trade("2026-03-15", "SHT", "10", "-520.00", Effect::Opening),
        ])],
        EOY,
    );
    assert_eq!(r.wash_sales.disallowed_total, Amount::ZERO);
}

/// Replacement capacity is single-use, and partial replacement disallows
/// pro-rata: two 10-share losses, one 10-share re-buy → only one loss
/// washes (whichever is earlier), the other stands.
#[test]
fn replacement_capacity_is_single_use_and_pro_rata() {
    let r = compute(
        &[of(vec![
            trade("2026-03-02", "CAP", "20", "-2000.00", Effect::Opening),
            trade("2026-03-10", "CAP", "-10", "600.00", Effect::Closing), // −400
            trade("2026-03-12", "CAP", "-10", "700.00", Effect::Closing), // −300
            trade("2026-03-20", "CAP", "10", "-650.00", Effect::Opening), // 10 shares capacity
        ])],
        EOY,
    );
    // Only the first (earlier) loss finds capacity; 400 disallowed, all
    // deferred (the replacement is open at end).
    assert_eq!(r.wash_sales.disallowed_total, amt("400.00"));
    assert_eq!(r.wash_sales.pairs_affected, 1);
    assert_eq!(r.wash_sales.deferred_into_open_basis, amt("400.00"));
    // Partial: a 4-share re-buy against a 10-share 400 loss → 160.
    let r = compute(
        &[of(vec![
            trade("2026-03-02", "CAP", "10", "-1000.00", Effect::Opening),
            trade("2026-03-10", "CAP", "-10", "600.00", Effect::Closing),
            trade("2026-03-20", "CAP", "4", "-260.00", Effect::Opening),
        ])],
        EOY,
    );
    assert_eq!(r.wash_sales.disallowed_total, amt("160.00"));
    assert_eq!(r.wash_sales.deferred_into_open_basis, amt("160.00"));
    assert_eq!(
        r.short_term,
        amt("-240.00"),
        "the unwashed 6/10 of the loss"
    );
}

/// Gains never wash, and an expired-unresolved option lot is not
/// replacement capacity (its P/L already sits outside the figure).
#[test]
fn gains_dont_wash_and_unresolved_lots_are_not_capacity() {
    let r = compute(
        &[of(vec![
            trade("2026-03-02", "GN", "10", "-1000.00", Effect::Opening),
            trade("2026-03-10", "GN", "-10", "1200.00", Effect::Closing), // +200
            trade("2026-03-15", "GN", "10", "-1100.00", Effect::Opening),
        ])],
        EOY,
    );
    assert_eq!(
        r.wash_sales.disallowed_total,
        Amount::ZERO,
        "a gain never washes"
    );
    // A loss whose only same-window acquisition became an expired
    // unresolved option: no capacity, no wash.
    let r = compute(
        &[of(vec![
            option_trade(
                "2026-03-02",
                "UND 2026-04-17 call 50.00",
                "1",
                "-300.00",
                Effect::Opening,
                "2026-04-17",
            ),
            option_trade(
                "2026-03-10",
                "UND 2026-04-17 call 50.00",
                "-1",
                "100.00",
                Effect::Closing,
                "2026-04-17",
            ), // −200 loss (its own source lot is never its replacement)
            option_trade(
                "2026-03-12",
                "UND 2026-04-17 call 50.00",
                "1",
                "-250.00",
                Effect::Opening,
                "2026-04-17",
            ), // expires unresolved (as_of past expiry)
        ])],
        "2026-08-24",
    );
    // The 03-10 close realizes −200; its only in-window acquisition
    // besides its own source lot (the 03-12 re-buy) EXPIRED unresolved —
    // no capacity, so the loss stands un-washed.
    assert_eq!(r.wash_sales.disallowed_total, Amount::ZERO);
    assert_eq!(r.short_term, amt("-200.00"));
    assert_eq!(r.unresolved_option_lots, 1);
}

/// A replacement lot only PARTIALLY open at year end: each disallowed
/// piece rides the SPECIFIC replacement shares matched to it (§ 1091(d)),
/// the earliest still-held first. The first loss (4 shares) rides
/// replacement shares 1–4, which the 03-20 close sells; the second (6
/// shares) rides shares 5–10, of which share 5 is sold on 03-20 and
/// shares 6–10 are still open.
#[test]
fn a_partially_open_replacement_defers_by_the_specific_shares() {
    let r = compute(
        &[of(vec![
            trade("2026-03-02", "PRT", "10", "-1000.00", Effect::Opening),
            trade("2026-03-05", "PRT", "-4", "240.00", Effect::Closing), // −160
            trade("2026-03-06", "PRT", "-6", "360.00", Effect::Closing), // −240
            trade("2026-03-09", "PRT", "10", "-650.00", Effect::Opening),
            trade("2026-03-20", "PRT", "-5", "340.00", Effect::Closing), // +15
        ])],
        EOY,
    );
    // 160 rides shares 1–4 (all sold 03-20); 240 rides shares 5–10:
    // 40 on share 5 (sold), 200 on shares 6–10 (open).
    assert_eq!(r.wash_sales.disallowed_total, amt("400.00"));
    assert_eq!(r.wash_sales.pairs_affected, 2);
    assert_eq!(r.wash_sales.deferred_into_open_basis, amt("200.00"));
    // The 03-20 sale splits where the two deferrals meet: shares 1–4
    // carry 160, share 5 carries 40.
    let sold: Vec<&Pair> = r
        .pairs
        .iter()
        .filter(|p| p.closed == "2026-03-20")
        .collect();
    let bases: Vec<(i64, Amount)> = sold.iter().map(|p| (p.quantity, p.wash_basis)).collect();
    assert_eq!(
        bases,
        vec![(4_000_000, amt("160.00")), (1_000_000, amt("40.00"))]
    );
    // Raw ST: −160 − 240 + 15 = −385; the deferred 200 raises it.
    assert_eq!(r.short_term, amt("-185.00"));
    // The open half's outlay (325) plus the deferred loss (200).
    assert_eq!(r.open_cost_basis, amt("525.00"));
}

/// Strict FIFO attribution where it differs from a uniform spread: a
/// 10-share loss replaced by a 20-share lot rides the lot's FIRST 10
/// shares, which the 04-20 close sells — so nothing defers out of the
/// year (a uniform spread would have carried half, 200, into the open
/// shares).
#[test]
fn a_deferral_rides_the_earliest_replacement_shares() {
    let r = compute(
        &[of(vec![
            trade("2026-03-02", "FIF", "10", "-1000.00", Effect::Opening),
            trade("2026-03-10", "FIF", "-10", "600.00", Effect::Closing), // −400
            trade("2026-03-15", "FIF", "20", "-1300.00", Effect::Opening),
            trade("2026-04-20", "FIF", "-10", "700.00", Effect::Closing), // +50
        ])],
        EOY,
    );
    assert_eq!(r.wash_sales.disallowed_total, amt("400.00"));
    assert_eq!(r.wash_sales.deferred_into_open_basis, Amount::ZERO);
    let sold = r.pairs.iter().find(|p| p.closed == "2026-04-20").unwrap();
    assert_eq!(sold.wash_basis, amt("400.00"));
    assert_eq!(sold.gain(), amt("-350.00"));
    assert_eq!(r.short_term, amt("-350.00"), "−400 + 50, nothing carried");
    assert_eq!(r.open_cost_basis, amt("650.00"), "the open 10 at cost");
}

/// A replacement bought BEFORE the loss sale and partly sold before it:
/// only its shares still held after the sale replace (the sold ones have
/// no basis left to carry a deferral), so the whole 400 rides the 10
/// shares still open.
#[test]
fn only_shares_held_after_the_sale_replace() {
    let mut p2 = of(vec![
        trade("2026-02-20", "HLD", "20", "-1200.00", Effect::Opening),
        trade("2026-02-25", "HLD", "-10", "650.00", Effect::Closing), // +50
    ]);
    p2.provider = "rhd".into();
    let p1 = of(vec![
        trade("2026-03-01", "HLD", "10", "-1000.00", Effect::Opening),
        trade("2026-03-10", "HLD", "-10", "600.00", Effect::Closing), // −400
    ]);
    let r = compute(&[p1, p2.clone()], EOY);
    assert_eq!(r.wash_sales.disallowed_total, amt("400.00"));
    assert_eq!(r.wash_sales.deferred_into_open_basis, amt("400.00"));
    let early = r.pairs.iter().find(|p| p.closed == "2026-02-25").unwrap();
    assert_eq!(early.wash_basis, Amount::ZERO, "sold before the loss");
    assert_eq!(r.short_term, amt("50.00"), "−400 + 50 + 400 carried");

    // The same replacement wholly sold before the loss: no capacity.
    p2.trades[1] = trade("2026-02-25", "HLD", "-20", "1300.00", Effect::Closing);
    let p1 = of(vec![
        trade("2026-03-01", "HLD", "10", "-1000.00", Effect::Opening),
        trade("2026-03-10", "HLD", "-10", "600.00", Effect::Closing),
    ]);
    let r = compute(&[p1, p2], EOY);
    assert_eq!(r.wash_sales.disallowed_total, Amount::ZERO);
    assert_eq!(r.short_term, amt("-300.00"), "−400 + 100");
}

/// The window's BEFORE side, across a month end: the loss sale is
/// 2026-03-02 and February has 28 days, so 2026-01-31 is exactly 30
/// days before (in the window, § 1091(a)) and 2026-01-30 is 31 days
/// before (outside). The replacement sits at another broker so FIFO
/// does not sell it as the loss lot.
#[test]
fn the_window_includes_day_30_before_and_excludes_day_31() {
    let run = |bought: &str| {
        let mut early = of(vec![trade(bought, "WIN", "10", "-700.00", Effect::Opening)]);
        early.provider = "rhd".into();
        compute(
            &[
                early,
                of(vec![
                    trade("2026-02-10", "WIN", "10", "-1000.00", Effect::Opening),
                    trade("2026-03-02", "WIN", "-10", "600.00", Effect::Closing),
                ]),
            ],
            EOY,
        )
    };
    let inside = run("2026-01-31");
    assert_eq!(inside.wash_sales.disallowed_total, amt("400.00"));
    assert_eq!(inside.wash_sales.deferred_into_open_basis, amt("400.00"));
    let outside = run("2026-01-30");
    assert_eq!(outside.wash_sales.disallowed_total, Amount::ZERO);
    assert_eq!(outside.short_term, amt("-400.00"));
}

/// The window's AFTER side across a year-internal month end, and the
/// same-day edge: a re-buy later on the sale day itself is day 0.
#[test]
fn the_window_after_side_counts_calendar_days() {
    let run = |rebought: &str| {
        compute(
            &[of(vec![
                trade("2026-01-20", "AFT", "10", "-1000.00", Effect::Opening),
                trade("2026-01-31", "AFT", "-10", "600.00", Effect::Closing),
                trade(rebought, "AFT", "10", "-650.00", Effect::Opening),
            ])],
            EOY,
        )
        .wash_sales
        .disallowed_total
    };
    assert_eq!(run("2026-03-02"), amt("400.00"), "day 30");
    assert_eq!(run("2026-03-03"), Amount::ZERO, "day 31");
    assert_eq!(run("2026-01-31"), amt("400.00"), "day 0");
}

/// A CHAINED cascade (§ 1091(d) applied in sequence): the first loss
/// (400) defers into B, which sells for a cash gain of 50 but, carrying
/// the 400, realizes a 350 loss — which washes again into C, still open
/// at year end. A single round would have left the year at −350.
#[test]
fn a_deferred_loss_washes_again_down_the_chain() {
    let r = compute(
        &[of(vec![
            trade("2026-03-02", "CHN", "10", "-1000.00", Effect::Opening), // A
            trade("2026-03-10", "CHN", "-10", "600.00", Effect::Closing),  // −400
            trade("2026-03-15", "CHN", "10", "-600.00", Effect::Opening),  // B
            trade("2026-03-20", "CHN", "-10", "650.00", Effect::Closing),  // +50
            trade("2026-03-25", "CHN", "10", "-640.00", Effect::Opening),  // C
        ])],
        EOY,
    );
    assert_eq!(r.wash_sales.disallowed_total, amt("750.00"), "400 + 350");
    assert_eq!(r.wash_sales.chained_disallowed, amt("350.00"));
    assert_eq!(r.wash_sales.pairs_affected, 2);
    assert_eq!(r.wash_sales.deferred_into_open_basis, amt("350.00"));
    assert_eq!(r.short_term, Amount::ZERO, "−400 + 50 + 350 carried");
    assert_eq!(r.open_cost_basis, amt("990.00"), "640 + 350");
    let b = r.pairs.iter().find(|p| p.closed == "2026-03-20").unwrap();
    assert_eq!(
        (b.wash_basis, b.wash_disallowed, b.gain()),
        (amt("400.00"), amt("350.00"), Amount::ZERO)
    );
    // Three links: C sells at a loss of its own plus the 350 it
    // carries, and D (still open) takes all of it.
    let r = compute(
        &[of(vec![
            trade("2026-03-02", "CHN", "10", "-1000.00", Effect::Opening),
            trade("2026-03-10", "CHN", "-10", "600.00", Effect::Closing), // −400
            trade("2026-03-15", "CHN", "10", "-600.00", Effect::Opening),
            trade("2026-03-20", "CHN", "-10", "650.00", Effect::Closing), // +50
            trade("2026-03-25", "CHN", "10", "-640.00", Effect::Opening),
            trade("2026-04-01", "CHN", "-10", "630.00", Effect::Closing), // −10
            trade("2026-04-05", "CHN", "10", "-620.00", Effect::Opening),
        ])],
        EOY,
    );
    assert_eq!(
        r.wash_sales.disallowed_total,
        amt("1110.00"),
        "400 + 350 + 360"
    );
    assert_eq!(r.wash_sales.chained_disallowed, amt("700.00"), "350 + 350");
    assert_eq!(r.wash_sales.deferred_into_open_basis, amt("360.00"));
    assert_eq!(r.short_term, Amount::ZERO, "−400 + 50 − 10 + 360");
}

/// § 1091 tests each lot sold: a sale that NETS to a gain still washes
/// its losing lot (v0 tested the sale's net and missed it).
#[test]
fn a_losing_lot_washes_inside_a_net_gain_sale() {
    let r = compute(
        &[of(vec![
            trade("2026-06-01", "MIX", "5", "-400.00", Effect::Opening),
            trade("2026-06-02", "MIX", "5", "-700.00", Effect::Opening),
            trade("2026-06-10", "MIX", "-10", "1200.00", Effect::Closing), // +200, −100
            trade("2026-06-20", "MIX", "5", "-610.00", Effect::Opening),
        ])],
        EOY,
    );
    assert_eq!(r.wash_sales.disallowed_total, amt("100.00"));
    assert_eq!(r.wash_sales.deferred_into_open_basis, amt("100.00"));
    assert_eq!(r.short_term, amt("200.00"), "+200 − 100 + 100");
}

/// The lot being sold is not its own replacement, but ANOTHER lot is,
/// even when part of it goes in the same sale: the 15-share sale takes
/// all of A (−200) and 5 of B (−50). B's 5 still-held shares, bought 5
/// days before, replace 5 of A's 10 loss shares (−100); B's own loss
/// has no replacement (A is wholly sold, B is its own lot).
#[test]
fn another_lots_held_shares_replace_even_from_the_same_sale() {
    let r = compute(
        &[of(vec![
            trade("2026-03-01", "OWN", "10", "-1000.00", Effect::Opening), // A
            trade("2026-03-20", "OWN", "10", "-900.00", Effect::Opening),  // B
            trade("2026-03-25", "OWN", "-15", "1200.00", Effect::Closing),
        ])],
        EOY,
    );
    assert_eq!(r.wash_sales.disallowed_total, amt("100.00"));
    assert_eq!(r.wash_sales.deferred_into_open_basis, amt("100.00"));
    let a = r.pairs.iter().find(|p| p.opened == "2026-03-01").unwrap();
    let b = r.pairs.iter().find(|p| p.opened == "2026-03-20").unwrap();
    assert_eq!(a.wash_disallowed, amt("100.00"));
    assert_eq!(b.wash_disallowed, Amount::ZERO);
}

/// Stock sold at a loss, then a call on it bought: Pub 550 lists "a
/// contract or option to buy substantially identical stock", so both
/// readings wash it — one contract covers 100 shares, so a 200-share
/// loss is half replaced. A WRITTEN call is not an option to acquire.
#[test]
fn a_call_bought_replaces_stock_sold_at_a_loss() {
    let call = "STK 2026-09-18 call 20.00";
    let book = |qty: &str, net: &str| {
        vec![of(vec![
            trade("2026-05-01", "STK", "200", "-5000.00", Effect::Opening),
            trade("2026-05-11", "STK", "-200", "4400.00", Effect::Closing), // −600
            option_trade("2026-05-20", call, qty, net, Effect::Opening, "2026-09-18"),
        ])]
    };
    let r = compute(&book("1", "-150.00"), "2026-06-30");
    assert_eq!(
        r.wash_sales.disallowed_total,
        amt("300.00"),
        "100 of 200 shares"
    );
    assert_eq!(r.wash_sales.deferred_into_open_basis, amt("300.00"));
    assert_eq!(r.wash_sales.broad.disallowed_total, amt("300.00"));
    let written = compute(&book("-1", "150.00"), "2026-06-30");
    assert_eq!(written.wash_sales.disallowed_total, Amount::ZERO);
    assert_eq!(written.wash_sales.broad.disallowed_total, Amount::ZERO);
}

/// Stock quantities that are not whole contracts: 150 shares sold at a
/// loss against ONE call match 100 shares (two thirds of the loss) and
/// use the whole contract, so a later 50-share loss finds no capacity
/// left. Against TWO calls the same 150 shares match fully and claim 1.5
/// contracts, leaving exactly 0.5 for the later 50 shares. A fractional
/// share remainder finer than a contract's millionths stays unmatched
/// rather than claiming more call than it counts.
#[test]
fn stock_against_calls_matches_the_same_shares_on_both_sides() {
    let call = "STK 2026-09-18 call 20.00";
    let book = |calls: &str, call_net: &str, first: &str| {
        vec![of(vec![
            trade("2026-05-01", "STK", first, "-3000.00", Effect::Opening),
            trade(
                "2026-05-11",
                "STK",
                &format!("-{first}"),
                "2700.00",
                Effect::Closing,
            ), // −300
            option_trade(
                "2026-05-12",
                call,
                calls,
                call_net,
                Effect::Opening,
                "2026-09-18",
            ),
            // 31 days after the first sale (outside its window), 30
            // after the call (inside this sale's).
            trade("2026-06-11", "STK", "50", "-1000.00", Effect::Opening),
            trade("2026-06-11", "STK", "-50", "900.00", Effect::Closing), // −100
        ])]
    };
    let one = compute(&book("1", "-90.00", "150"), "2026-06-30");
    assert_eq!(one.wash_sales.disallowed_total, amt("200.00"), "100 of 150");
    assert_eq!(one.wash_sales.pairs_affected, 1, "no capacity left");
    let two = compute(&book("2", "-180.00", "150"), "2026-06-30");
    assert_eq!(two.wash_sales.disallowed_total, amt("400.00"), "300 + 100");
    assert_eq!(two.wash_sales.deferred_into_open_basis, amt("400.00"));
    // 150.00005 shares: the 0.00005 below a contract's resolution stays
    // unmatched, so 1.5 contracts are claimed and the later 50 shares
    // still fit in the 0.5 left.
    let frac = compute(&book("2", "-180.00", "150.00005"), "2026-06-30");
    assert_eq!(frac.wash_sales.pairs_affected, 2);
    assert_eq!(frac.wash_sales.disallowed_total, amt("400.00"));
}

/// The BROAD reading (labeled, never the default): a call sold at a loss
/// is replaced by the same root's call at another strike and expiry, or
/// by the stock; a put is not a call. The default figure ignores all
/// three and carries the broad totals beside it.
#[test]
fn the_broad_reading_spans_strikes_and_expiries_and_is_reported_beside() {
    let lost = "BRD 2026-06-19 call 50.00";
    let book = |symbol: &str, qty: &str, net: &str, option: bool| {
        let mut t = vec![
            option_trade(
                "2026-04-01",
                lost,
                "2",
                "-800.00",
                Effect::Opening,
                "2026-06-19",
            ),
            option_trade(
                "2026-04-10",
                lost,
                "-2",
                "300.00",
                Effect::Closing,
                "2026-06-19",
            ), // −500
        ];
        t.push(if option {
            option_trade(
                "2026-04-20",
                symbol,
                qty,
                net,
                Effect::Opening,
                "2026-07-17",
            )
        } else {
            trade("2026-04-20", symbol, qty, net, Effect::Opening)
        });
        vec![of(t)]
    };
    let other_strike = book("BRD 2026-07-17 call 55.00", "2", "-260.00", true);
    let exact = compute(&other_strike, "2026-05-01");
    assert_eq!(exact.wash_sales.identity, WashIdentity::Exact);
    assert_eq!(exact.wash_sales.disallowed_total, Amount::ZERO);
    assert_eq!(exact.short_term, amt("-500.00"), "the default ignores it");
    assert_eq!(exact.wash_sales.broad.disallowed_total, amt("500.00"));
    assert_eq!(
        exact.wash_sales.broad.deferred_into_open_basis,
        amt("500.00")
    );
    let broad = compute_with(&other_strike, "2026-05-01", WashIdentity::Broad);
    assert_eq!(broad.wash_sales.identity, WashIdentity::Broad);
    assert_eq!(broad.wash_sales.disallowed_total, amt("500.00"));
    assert_eq!(broad.short_term, Amount::ZERO);
    assert_eq!(broad.wash_sales.broad, broad.wash_sales.totals());
    let w = broad
        .warnings
        .iter()
        .find(|w| w.code == "realized_wash_sales")
        .unwrap();
    assert!(w.message.contains("broad identity"), "{}", w.message);
    assert!(w.message.contains("BROADER reading"), "{}", w.message);

    // One contract of stock-equivalent: 100 shares replace 1 of the 2
    // contracts sold, so half the loss.
    let stock = book("BRD", "100", "-4000.00", false);
    assert_eq!(
        compute(&stock, "2026-05-01").wash_sales.disallowed_total,
        Amount::ZERO
    );
    assert_eq!(
        compute_with(&stock, "2026-05-01", WashIdentity::Broad)
            .wash_sales
            .disallowed_total,
        amt("250.00")
    );
    // A put is the opposite exposure, under either reading.
    let put = book("BRD 2026-07-17 put 45.00", "2", "-200.00", true);
    assert_eq!(
        compute(&put, "2026-05-01")
            .wash_sales
            .broad
            .disallowed_total,
        Amount::ZERO
    );
}

/// The default's warning names the reading, the chain, and the broad
/// reading's size.
#[test]
fn the_wash_warning_names_the_reading_and_the_broad_size() {
    let r = compute(
        &[of(vec![
            option_trade(
                "2026-04-01",
                "WRN 2026-06-19 call 50.00",
                "1",
                "-400.00",
                Effect::Opening,
                "2026-06-19",
            ),
            option_trade(
                "2026-04-10",
                "WRN 2026-06-19 call 50.00",
                "-1",
                "150.00",
                Effect::Closing,
                "2026-06-19",
            ),
            option_trade(
                "2026-04-20",
                "WRN 2026-06-19 call 55.00",
                "1",
                "-120.00",
                Effect::Opening,
                "2026-06-19",
            ),
        ])],
        "2026-05-01",
    );
    let w = r
        .warnings
        .iter()
        .find(|w| w.code == "realized_wash_sales")
        .unwrap();
    assert!(w.message.contains("exact identity"), "{}", w.message);
    assert!(w.message.contains("NARROWER"), "{}", w.message);
    assert!(w.message.contains("chained cascade"), "{}", w.message);
    assert!(
        w.message
            .contains("$250.00 would be disallowed across 1 sale(s)"),
        "{}",
        w.message
    );
}

/// HOLDING-PERIOD TACKING (§ 1223(3); Pub 550, "Wash Sales"): the
/// replacement takes on the washed shares' 184 days (2025-03-01 to
/// 2025-09-01), so its acquisition date moves from 2025-09-15 back to
/// 2025-03-15. Sold on 2026-03-15, the anniversary, it is still
/// short-term; sold a day later it is long-term, where its own six
/// months would have left it short.
#[test]
fn a_replacement_takes_on_the_washed_shares_holding_period() {
    let run = |sold: &str| {
        compute(
            &[of(vec![
                trade("2025-03-01", "TCK", "10", "-1000.00", Effect::Opening),
                trade("2025-09-01", "TCK", "-10", "600.00", Effect::Closing), // −400
                trade("2025-09-15", "TCK", "10", "-650.00", Effect::Opening),
                trade(sold, "TCK", "-10", "700.00", Effect::Closing), // +50 − 400
            ])],
            EOY,
        )
    };
    let on = run("2026-03-15");
    let b = on.pairs.iter().find(|p| p.opened == "2025-09-15").unwrap();
    assert_eq!(b.wash_tacked_days, 184);
    assert_eq!(b.acquired(), "2025-03-15");
    assert_eq!(b.term, Term::Short, "sold on the anniversary");
    assert_eq!(
        (on.short_term, on.long_term),
        (amt("-350.00"), Amount::ZERO)
    );

    let after = run("2026-03-16");
    let b = after
        .pairs
        .iter()
        .find(|p| p.opened == "2025-09-15")
        .unwrap();
    assert_eq!(b.term, Term::Long, "the day after the tacked anniversary");
    assert_eq!(Term::of(&b.opened, &b.closed), Term::Short, "untacked");
    assert_eq!(after.long_term, amt("-350.00"));
    assert_eq!(after.short_term, Amount::ZERO, "−400 + 400 disallowed");
    // The washed slice itself keeps its own dates.
    let a = after
        .pairs
        .iter()
        .find(|p| p.opened == "2025-03-01")
        .unwrap();
    assert_eq!(
        (a.wash_tacked_days, a.acquired()),
        (0, "2025-03-01".to_string())
    );
}

/// Only the replacement shares that absorbed the deferral take on the
/// holding period: a 10-share loss replaced inside a 20-share lot splits
/// that lot's later sale into a tacked, long-term 10 (acquired
/// 2025-01-11: 2025-07-10 less the 180 days of 2025-01-02 to
/// 2025-07-01) and an untacked, short-term 10.
#[test]
fn only_the_replacement_shares_take_on_the_holding_period() {
    let r = compute(
        &[of(vec![
            trade("2025-01-02", "SPL", "10", "-1000.00", Effect::Opening),
            trade("2025-07-01", "SPL", "-10", "600.00", Effect::Closing), // −400
            trade("2025-07-10", "SPL", "20", "-1300.00", Effect::Opening),
            trade("2026-02-01", "SPL", "-20", "1500.00", Effect::Closing),
        ])],
        EOY,
    );
    let sale: Vec<&Pair> = r
        .pairs
        .iter()
        .filter(|p| p.closed == "2026-02-01")
        .collect();
    let rows: Vec<(i64, String, Term, Amount)> = sale
        .iter()
        .map(|p| (p.quantity, p.acquired(), p.term, p.gain()))
        .collect();
    assert_eq!(
        rows,
        vec![
            (10_000_000, "2025-01-11".into(), Term::Long, amt("-300.00")),
            (10_000_000, "2025-07-10".into(), Term::Short, amt("100.00")),
        ]
    );
    assert_eq!(r.long_term, amt("-300.00"));
    assert_eq!(r.short_term, amt("100.00"), "−400 + 400 disallowed + 100");
}

/// A chain adds up: C takes on B's days held, which include A's. The
/// result is A's purchase date moved forward only by the days out of
/// the position (9 between A's sale and B's buy, 4 between B's sale and
/// C's buy): 2025-01-02 + 13 = 2025-01-15.
#[test]
fn a_chain_tacks_every_link_holding_period() {
    let r = compute(
        &[of(vec![
            trade("2025-01-02", "CHT", "10", "-1000.00", Effect::Opening), // A
            trade("2025-04-01", "CHT", "-10", "600.00", Effect::Closing),  // −400
            trade("2025-04-10", "CHT", "10", "-600.00", Effect::Opening),  // B
            trade("2025-08-01", "CHT", "-10", "650.00", Effect::Closing),  // −350 adj.
            trade("2025-08-05", "CHT", "10", "-640.00", Effect::Opening),  // C
            trade("2026-03-01", "CHT", "-10", "700.00", Effect::Closing),
        ])],
        EOY,
    );
    let b = r.pairs.iter().find(|p| p.opened == "2025-04-10").unwrap();
    assert_eq!(
        (b.wash_tacked_days, b.acquired()),
        (89, "2025-01-11".to_string())
    );
    let c = r.pairs.iter().find(|p| p.opened == "2025-08-05").unwrap();
    assert_eq!(c.acquired(), "2025-01-15");
    assert_eq!(c.term, Term::Long);
    // C: 700 − 640 − 350 carried = −290, long-term by the chain.
    assert_eq!(r.long_term, amt("-290.00"));
}

/// An event whose date cannot be parsed is COUNTED and NAMED in the wash
/// warning, never silently dropped: an undated loss close goes
/// un-checked, an undated open supplies no replacement capacity.
#[test]
fn undated_events_are_counted_and_named_in_the_wash_warning() {
    let r = compute(
        &[of(vec![
            // An undated CLOSE: its loss cannot enter the scan even with
            // a re-buy sitting right there in the window.
            trade("2026-03-02", "UND", "10", "-1000.00", Effect::Opening),
            trade("2026-03-XX", "UND", "-10", "600.00", Effect::Closing),
            trade("2026-03-05", "UND", "10", "-900.00", Effect::Opening),
            // An undated OPEN: no capacity for the dated loss before it.
            trade("2026-04-01", "UNB", "5", "-500.00", Effect::Opening),
            trade("2026-04-10", "UNB", "-5", "300.00", Effect::Closing),
            trade("2026-04-XY", "UNB", "5", "-450.00", Effect::Opening),
            // An IMPOSSIBLE date (June 31st) is undated too — rejected,
            // never silently normalized into the scan at a wrong day.
            trade("2026-06-01", "IMP", "5", "-500.00", Effect::Opening),
            trade("2026-06-31", "IMP", "-5", "400.00", Effect::Closing),
        ])],
        EOY,
    );
    assert_eq!(r.wash_sales.disallowed_total, Amount::ZERO);
    assert_eq!(r.short_term, amt("-700.00"));
    let wash = r
        .warnings
        .iter()
        .find(|w| w.code == "realized_wash_sales")
        .unwrap();
    assert!(
        wash.message
            .contains("3 trade event(s) carried unparseable dates"),
        "{}",
        wash.message
    );
}
