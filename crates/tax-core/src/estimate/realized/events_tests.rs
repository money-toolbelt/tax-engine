//! Option events — expirations, exercises and assignments — through the
//! engine, one synthetic book per Pub 550 ("Options") rule. Every figure
//! is hand-checked in the comment above its assertion.

use super::tests::{amt, of, option_trade, trade, EOY};
use super::*;

const CALL: &str = "UND 2026-04-17 call 40.00";
const PUT: &str = "UND 2026-04-17 put 25.00";

/// An expiration event on `contract` closing `contracts` (unsigned).
fn expiration(date: &str, contract: &str, contracts: &str) -> Trade {
    option_trade(
        date,
        contract,
        contracts,
        "0",
        Effect::Expiration,
        "2026-04-17",
    )
}

/// An exercise (closes a long: `-contracts`) or an assignment (closes a
/// short: `+contracts`) moving `shares` of UND for `cash`. The expiry is the
/// contract key's own (`ROOT YYYY-MM-DD type strike`).
fn settle(date: &str, contract: &str, contracts: &str, shares: &str, cash: &str) -> Trade {
    let expiry = contract.split_whitespace().nth(1).expect("a contract key");
    let mut t = option_trade(date, contract, contracts, "0", Effect::Closing, expiry);
    t.delivery = Some(Delivery {
        symbol: "UND".into(),
        quantity: parse_qty(shares).unwrap(),
        net_amount: amt(cash),
    });
    t
}

fn rhd(trades: Vec<Trade>) -> ProviderTrades {
    ProviderTrades {
        provider: "rhd".into(),
        ..of(trades)
    }
}

/// The figure is the pairs': Σ gain over the pairs equals short + long,
/// and no transfer slice leaves the engine.
fn assert_reconciles(r: &RealizedYtd) {
    let sum: Amount = r.pairs.iter().map(Pair::gain).sum();
    assert_eq!(sum, r.short_term + r.long_term);
    assert!(r.pairs.iter().all(|p| !p.transfer), "transfers never leave");
}

/// A long option that expires is a loss of the premium paid, dated the
/// expiry: bought for 150, expired → −150.
#[test]
fn a_long_option_expiring_realizes_the_premium_paid_as_a_loss() {
    let r = compute(
        &[rhd(vec![
            option_trade(
                "2026-03-02",
                CALL,
                "1",
                "-150.00",
                Effect::Opening,
                "2026-04-17",
            ),
            expiration("2026-04-17", CALL, "1"),
        ])],
        EOY,
    );
    assert_eq!(r.short_term, amt("-150.00"));
    assert_eq!(r.unresolved_option_lots, 0, "the event resolved it");
    assert_eq!(r.unmatched_closes, 0);
    let pair = &r.pairs[0];
    assert_eq!(
        (pair.opened.as_str(), pair.closed.as_str()),
        ("2026-03-02", "2026-04-17")
    );
    assert_eq!(
        (pair.open_cash, pair.close_cash),
        (amt("-150.00"), Amount::ZERO)
    );
    assert!(!pair.short_sale);
    assert_reconciles(&r);
}

/// A written option that expires is a gain of the premium received: sold
/// two puts for 200, both expired → +200. The expiration row does not say
/// the side; the open short lot decides it.
#[test]
fn a_short_option_expiring_realizes_the_premium_received_as_a_gain() {
    let r = compute(
        &[rhd(vec![
            option_trade(
                "2026-03-02",
                PUT,
                "-2",
                "200.00",
                Effect::Opening,
                "2026-04-17",
            ),
            expiration("2026-04-17", PUT, "2"),
        ])],
        EOY,
    );
    assert_eq!(r.short_term, amt("200.00"));
    assert_eq!(r.unresolved_option_lots, 0);
    assert!(r.pairs[0].short_sale, "a written option closes as a short");
    assert_reconciles(&r);
}

/// An expiration with nothing open matches no lot: an unmatched close with
/// no cash to exclude — named, never guessed.
#[test]
fn an_expiration_with_no_open_lot_is_unmatched() {
    let r = compute(&[rhd(vec![expiration("2026-04-17", CALL, "1")])], EOY);
    assert_eq!(r.short_term, Amount::ZERO);
    assert_eq!(r.unmatched_closes, 1);
    assert_eq!(r.excluded_cash_flow, Amount::ZERO);
}

/// A long call exercised: no gain on the option; its premium joins the
/// basis of the shares acquired. Two calls for 300, exercised into 200
/// shares at 40 (8,000) → basis 8,300 from the exercise date; sold for
/// 9,000 → +700, and the option makes no row.
#[test]
fn a_long_call_exercised_adds_its_premium_to_the_shares_basis() {
    let r = compute(
        &[rhd(vec![
            option_trade(
                "2026-03-02",
                CALL,
                "2",
                "-300.00",
                Effect::Opening,
                "2026-04-17",
            ),
            settle("2026-03-20", CALL, "-2", "200", "-8000.00"),
            trade("2026-05-01", "UND", "-200", "9000.00", Effect::Infer),
        ])],
        EOY,
    );
    assert_eq!(r.short_term, amt("700.00"));
    assert_eq!(r.pairs.len(), 1, "the shares' sale only");
    let pair = &r.pairs[0];
    assert_eq!(pair.symbol, "UND");
    assert_eq!(pair.opened, "2026-03-20", "held from the exercise");
    assert_eq!(
        (pair.open_cash, pair.close_cash),
        (amt("-8300.00"), amt("9000.00"))
    );
    assert_eq!(
        r.matched_pairs, 1,
        "the shares' sale is the one matched pair; the exercise itself is no pair"
    );
    assert_eq!(r.unresolved_option_lots, 0);
    assert!(r.open_lots.is_empty());
    assert_reconciles(&r);
}

/// Shares received by exercise and still held carry the premium in their
/// open basis, not in the year's figure.
#[test]
fn shares_from_an_exercise_still_held_carry_the_premium_as_open_basis() {
    let r = compute(
        &[rhd(vec![
            option_trade(
                "2026-03-02",
                CALL,
                "1",
                "-150.00",
                Effect::Opening,
                "2026-04-17",
            ),
            settle("2026-03-20", CALL, "-1", "100", "-4000.00"),
        ])],
        EOY,
    );
    assert_eq!(r.short_term, Amount::ZERO);
    assert_eq!(r.open_cost_basis, amt("4150.00"));
    assert_eq!(r.open_lots.len(), 1);
    assert_eq!(r.open_lots[0].symbol, "UND");
    assert_eq!(r.open_lots[0].opened, "2026-03-20");
    assert_eq!(r.open_lots[0].cost, amt("4150.00"));
}

/// A long put exercised: its premium reduces the amount realized on the
/// shares delivered. 100 shares bought for 5,000; a put bought for 100;
/// exercised, delivering the shares at 45 (4,500) → realized 4,400 → −600,
/// held from the shares' own purchase.
#[test]
fn a_long_put_exercised_reduces_the_amount_realized() {
    let r = compute(
        &[rhd(vec![
            trade("2026-01-10", "UND", "100", "-5000.00", Effect::Infer),
            option_trade(
                "2026-02-02",
                PUT,
                "1",
                "-100.00",
                Effect::Opening,
                "2026-04-17",
            ),
            settle("2026-03-02", PUT, "-1", "-100", "4500.00"),
        ])],
        EOY,
    );
    assert_eq!(r.short_term, amt("-600.00"));
    assert_eq!(r.pairs.len(), 1);
    let pair = &r.pairs[0];
    assert_eq!(
        (pair.opened.as_str(), pair.closed.as_str()),
        ("2026-01-10", "2026-03-02")
    );
    assert_eq!(pair.close_cash, amt("4400.00"));
    assert_reconciles(&r);
}

/// A short call assigned: the shares are sold at the strike plus the
/// premium received. 100 shares for 4,000; a call written for 150;
/// assigned at 50 for 4,999.90 (net of the sale's fees) → realized
/// 5,149.90 → +1,149.90. The shares are gone: no open lot is left.
#[test]
fn a_short_call_assigned_sells_the_shares_at_the_strike_plus_premium() {
    let r = compute(
        &[rhd(vec![
            trade("2026-01-10", "UND", "100", "-4000.00", Effect::Infer),
            option_trade(
                "2026-02-02",
                CALL,
                "-1",
                "150.00",
                Effect::Opening,
                "2026-04-17",
            ),
            settle("2026-04-17", CALL, "1", "-100", "4999.90"),
        ])],
        EOY,
    );
    assert_eq!(r.short_term, amt("1149.90"));
    assert_eq!(r.pairs[0].close_cash, amt("5149.90"));
    assert!(r.open_lots.is_empty(), "the called-away shares close");
    assert_eq!(r.open_cost_basis, Amount::ZERO);
    assert_reconciles(&r);
}

/// A short put assigned: the shares are acquired at the strike less the
/// premium. A put written for 300; assigned 100 shares at 25 (2,500) →
/// basis 2,200; sold for 2,600 → +400.
#[test]
fn a_short_put_assigned_acquires_the_shares_at_the_strike_less_premium() {
    let r = compute(
        &[rhd(vec![
            option_trade(
                "2026-02-02",
                PUT,
                "-1",
                "300.00",
                Effect::Opening,
                "2026-04-17",
            ),
            settle("2026-04-17", PUT, "1", "100", "-2500.00"),
            trade("2026-06-01", "UND", "-100", "2600.00", Effect::Infer),
        ])],
        EOY,
    );
    assert_eq!(r.short_term, amt("400.00"));
    assert_eq!(r.pairs[0].open_cash, amt("-2200.00"));
    assert_eq!(r.pairs[0].opened, "2026-04-17");
    assert_reconciles(&r);
}

/// Wash rules still apply to the share legs: shares acquired by a put
/// assignment within 30 days of a loss sale replace it (§ 1091(a)). 100
/// bought for 3,000, sold for 2,500 (−500); 10 days later a written put
/// (premium 300) is assigned, acquiring 100 at 25 → basis 2,200, held.
/// The 500 is disallowed and rides the new shares: the year's figure is
/// 0, and the open basis 2,700.
#[test]
fn shares_acquired_by_assignment_replace_a_loss_sale() {
    let r = compute(
        &[rhd(vec![
            trade("2026-03-01", "UND", "100", "-3000.00", Effect::Infer),
            option_trade(
                "2026-03-02",
                PUT,
                "-1",
                "300.00",
                Effect::Opening,
                "2026-04-17",
            ),
            trade("2026-03-10", "UND", "-100", "2500.00", Effect::Infer),
            settle("2026-03-20", PUT, "1", "100", "-2500.00"),
        ])],
        EOY,
    );
    assert_eq!(r.wash_sales.disallowed_total, amt("500.00"));
    assert_eq!(r.wash_sales.deferred_into_open_basis, amt("500.00"));
    assert_eq!(r.short_term, Amount::ZERO);
    assert_eq!(r.open_cost_basis, amt("2700.00"));
    assert_reconciles(&r);
}

/// The phantom-lot case: covered calls written against shares bought
/// through the order feed, then assigned. Without the events the shares
/// stay open forever and the calls sit expired-unresolved; with them,
/// both books close flat. 200 shares in two buys (4,000 and 4,100); two
/// calls written (+120, +80) and assigned at 45 in two events (4,499.95
/// and 4,499.90, net of fees). FIFO: the first assignment's 100 shares
/// close the first lot, the second's the second.
#[test]
fn covered_calls_assigned_close_the_share_lots_they_cover() {
    let call2 = "UND 2026-05-15 call 45.00";
    let c2_open = option_trade(
        "2026-04-20",
        call2,
        "-1",
        "80.00",
        Effect::Opening,
        "2026-05-15",
    );
    let c2_assign = settle("2026-05-15", call2, "1", "-100", "4499.90");
    let r = compute(
        &[rhd(vec![
            trade("2026-03-01", "UND", "100", "-4000.00", Effect::Infer),
            trade("2026-03-05", "UND", "100", "-4100.00", Effect::Infer),
            option_trade(
                "2026-03-10",
                "UND 2026-04-17 call 45.00",
                "-1",
                "120.00",
                Effect::Opening,
                "2026-04-17",
            ),
            settle(
                "2026-04-17",
                "UND 2026-04-17 call 45.00",
                "1",
                "-100",
                "4499.95",
            ),
            c2_open,
            c2_assign,
        ])],
        EOY,
    );
    // (4,499.95 + 120 − 4,000) + (4,499.90 + 80 − 4,100) = 619.95 + 479.90.
    assert_eq!(r.short_term, amt("1099.85"));
    assert!(r.open_lots.is_empty(), "no share or option lot left open");
    assert_eq!(r.unresolved_option_lots, 0);
    assert_eq!(r.pairs.len(), 2);
    assert_reconciles(&r);
}

/// An exercise whose option lot the capture never saw still moves its
/// shares, at the strike alone, and names the contracts as unmatched.
#[test]
fn an_exercise_without_its_option_lot_moves_shares_at_the_strike() {
    let r = compute(
        &[rhd(vec![
            settle("2026-03-20", CALL, "-1", "100", "-4000.00"),
            trade("2026-05-01", "UND", "-100", "4500.00", Effect::Infer),
        ])],
        EOY,
    );
    assert_eq!(r.short_term, amt("500.00"));
    assert_eq!(r.unmatched_closes, 1);
    assert_eq!(r.excluded_cash_flow, Amount::ZERO);
}

/// The year-boundary reconciliation counts an event's legs: shares a
/// carried covered call's assignment delivers after the year start, and
/// the contract the assignment closes, are flows between the year start
/// and the positions capture — so a capture holding neither does not mark
/// the carried shares or the call phantom. 100 shares bought in 2025 for
/// 4,000 and a January call written for 150; assigned in January at 45
/// for 4,499.95 → +649.95, nothing phantom, nothing open.
#[test]
fn a_carried_covered_call_assigned_after_the_year_start_is_not_phantom() {
    let jan_call = "UND 2026-01-16 call 45.00";
    let assign = settle("2026-01-16", jan_call, "1", "-100", "4499.95");
    let pt = ProviderTrades {
        provider: "rhd".into(),
        trades: vec![assign],
        history: Some(LotHistory {
            year: 2026,
            earlier: vec![
                trade("2025-11-03", "UND", "100", "-4000.00", Effect::Infer),
                option_trade(
                    "2025-12-01",
                    jan_call,
                    "-1",
                    "150.00",
                    Effect::Opening,
                    "2026-01-16",
                ),
            ],
            gap: HistoryGap {
                year: 2024,
                cause: GapCause::Missing,
            },
            later: vec![],
            next_year: NextYear::Missing,
            holdings: Holdings::Snapshot(HeldBook {
                as_of: "2026-06-01".into(),
                equities: BTreeMap::new(),
                options: Ok(BTreeMap::new()),
                unknown: Default::default(),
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
    let r = compute(&[pt], EOY);
    assert!(r.phantom_lots.is_empty(), "{:?}", r.phantom_lots);
    assert_eq!(r.long_term + r.short_term, amt("649.95"));
    assert!(r.open_lots.is_empty());
    assert_reconciles(&r);
}

/// A cash-settled exercise (no shares) closes the option like a sale:
/// bought for 300, settled for 1,000 → +700.
#[test]
fn a_cash_settled_exercise_closes_the_option_for_its_cash() {
    let r = compute(
        &[rhd(vec![
            option_trade(
                "2026-03-02",
                CALL,
                "1",
                "-300.00",
                Effect::Opening,
                "2026-04-17",
            ),
            option_trade(
                "2026-04-17",
                CALL,
                "-1",
                "1000.00",
                Effect::Closing,
                "2026-04-17",
            ),
        ])],
        EOY,
    );
    assert_eq!(r.short_term, amt("700.00"));
}

/// The engine, not the feed order, puts a day's option events after its
/// orders: a long call bought, then sold to close on its expiry day by an
/// order the capture lists AFTER the expiration. The order closes the lot
/// (+50), and the expiration finds nothing open.
#[test]
fn an_expiry_day_order_closes_before_the_expiration_whatever_the_feed_order() {
    let r = compute(
        &[rhd(vec![
            option_trade(
                "2026-03-02",
                CALL,
                "1",
                "-150.00",
                Effect::Opening,
                "2026-04-17",
            ),
            expiration("2026-04-17", CALL, "1"),
            option_trade(
                "2026-04-17",
                CALL,
                "-1",
                "200.00",
                Effect::Closing,
                "2026-04-17",
            ),
        ])],
        EOY,
    );
    assert_eq!(r.short_term, amt("50.00"));
    assert_eq!(r.pairs.len(), 1);
    assert_eq!(r.pairs[0].close_cash, amt("200.00"));
    assert_eq!(
        r.unmatched_closes, 1,
        "the expiration, with nothing left open"
    );
}

/// An assignment in the next year's capture (inside the wash window) is
/// that year's: the shares it delivers were held at this year's end, so
/// the lots stay open here, like any January sale's.
#[test]
fn a_january_assignment_is_the_next_years() {
    let jan_call = "UND 2027-01-15 call 45.00";
    let pt = ProviderTrades {
        provider: "rhd".into(),
        trades: vec![
            trade("2026-11-02", "UND", "100", "-4000.00", Effect::Infer),
            option_trade(
                "2026-12-01",
                jan_call,
                "-1",
                "150.00",
                Effect::Opening,
                "2027-01-15",
            ),
        ],
        history: Some(LotHistory {
            year: 2026,
            earlier: vec![],
            gap: HistoryGap {
                year: 2025,
                cause: GapCause::Missing,
            },
            later: vec![settle("2027-01-15", jan_call, "1", "-100", "4499.95")],
            next_year: NextYear::Read,
            holdings: Holdings::Unverified(UnverifiedReason::NoCapture),
            feed_gaps: Vec::new(),
            earlier_wash_only: Vec::new(),
            later_wash_only: Vec::new(),
        }),
        ..ProviderTrades::default()
    };
    let r = compute(&[pt], EOY);
    assert_eq!(r.short_term, Amount::ZERO);
    let mut held: Vec<&str> = r.open_lots.iter().map(|l| l.symbol.as_str()).collect();
    held.sort();
    assert_eq!(held, vec!["UND", jan_call], "both held at the year end");
}

/// Share legs run under the day scheduler like orders: a call assignment
/// that delivers shares, listed before the same day's put assignment that
/// receives them, waits for the put's leg instead of selling short. Both
/// written for 100 (call) and 80 (put); 100 shares put at 25 (2,500) and
/// called at 30 (3,000): basis 2,500 − 80 = 2,420, proceeds 3,000 + 100 =
/// 3,100 → +680, one long pair.
#[test]
fn a_share_leg_waits_for_the_same_day_leg_that_supplies_it() {
    let call = "UND 2026-04-17 call 30.00";
    let r = compute(
        &[rhd(vec![
            option_trade(
                "2026-03-02",
                call,
                "-1",
                "100.00",
                Effect::Opening,
                "2026-04-17",
            ),
            option_trade(
                "2026-03-02",
                PUT,
                "-1",
                "80.00",
                Effect::Opening,
                "2026-04-17",
            ),
            settle("2026-04-17", call, "1", "-100", "3000.00"),
            settle("2026-04-17", PUT, "1", "100", "-2500.00"),
        ])],
        EOY,
    );
    assert_eq!(r.short_term, amt("680.00"));
    assert_eq!(r.pairs.len(), 1);
    assert!(
        !r.pairs[0].short_sale,
        "the delivered shares were the put's"
    );
    assert_eq!(r.unmatched_closes, 0);
    assert!(r.open_lots.is_empty());
    assert_reconciles(&r);
}
