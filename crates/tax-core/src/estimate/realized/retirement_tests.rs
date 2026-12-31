//! Purchases in retirement accounts as § 1091 replacements: a taxable loss
//! with substantially identical stock bought in the household's IRA within
//! 30 days either side is disallowed, and the disallowed loss is added to no
//! basis (IRC § 1091(a); Rev. Rul. 2008-5). A purchase not known to be a
//! return taxpayer's (an account whose tax status the feed does not state,
//! a minor's IRA, an unplaced registration) is named, not applied.
//! Synthetic trades only.

use super::tests::{amt, of, trade, EOY};
use super::*;

/// A purchase in a return taxpayer's own retirement account, kept off the
/// taxable books the way `trades::provider_trades` keeps it.
fn ira(date: &str, symbol: &str, qty: &str, net: &str) -> WashOnlyTrade {
    let mut t = trade(date, symbol, qty, net, Effect::Opening);
    t.account = Some("SAMPLE09".into());
    WashOnlyTrade {
        trade: t,
        retirement: true,
        owner: WashOwner::Household,
    }
}

/// A purchase in an account whose tax status the feed does not state.
fn unstated(date: &str, symbol: &str, qty: &str, net: &str) -> WashOnlyTrade {
    WashOnlyTrade {
        retirement: false,
        owner: WashOwner::Unknown("unknown".into()),
        ..ira(date, symbol, qty, net)
    }
}

/// A taxable book of `trades` with `kept` held off it, counted the way the
/// reader counts them.
fn book(trades: Vec<Trade>, kept: Vec<WashOnlyTrade>) -> ProviderTrades {
    let mut pt = of(trades);
    for w in &kept {
        let counts = if w.retirement {
            &mut pt.sheltered_rows
        } else {
            &mut pt.unstamped_rows
        };
        *counts
            .entry(if w.retirement { "ira_roth" } else { "unknown" }.to_string())
            .or_default() += 1;
    }
    pt.wash_only = kept;
    pt
}

fn warning<'a>(r: &'a RealizedYtd, code: &str) -> Option<&'a str> {
    r.warnings
        .iter()
        .find(|w| w.code == code)
        .map(|w| w.message.as_str())
}

/// Buy 10 for 1000.00, sell them for 600.00 (a 400.00 loss), and buy 10 in
/// the IRA on `ira_day`.
fn sold_at_a_loss_then(ira_day: &str) -> RealizedYtd {
    compute(
        &[book(
            vec![
                trade("2026-03-02", "WSH", "10", "-1000.00", Effect::Opening),
                trade("2026-03-10", "WSH", "-10", "600.00", Effect::Closing),
            ],
            vec![ira(ira_day, "WSH", "10", "-650.00")],
        )],
        EOY,
    )
}

/// An IRA buy ten days after the loss sale disallows the whole loss, and
/// no lot takes it as basis: the figure rises by the 400.00 for good. Day
/// 30 is still inside the window; day 31 is not, and the loss stands.
#[test]
fn an_ira_buy_after_a_loss_disallows_it_with_no_basis_carry() {
    let r = sold_at_a_loss_then("2026-03-20");
    let wash = &r.wash_sales;
    assert_eq!(wash.disallowed_total, amt("400.00"));
    assert_eq!(wash.disallowed_by_retirement, amt("400.00"));
    assert_eq!(wash.deferred_into_open_basis, Amount::ZERO);
    assert_eq!(wash.deferred_into_next_year, Amount::ZERO);
    assert_eq!(wash.pairs_affected, 1);
    assert_eq!(r.short_term, Amount::ZERO, "the loss is gone");
    assert_eq!(r.pairs.len(), 1);
    assert_eq!(r.pairs[0].wash_disallowed, amt("400.00"));
    assert_eq!(r.pairs[0].wash_basis, Amount::ZERO);
    assert!(
        r.open_lots.is_empty(),
        "the IRA's shares are no taxable lot"
    );
    assert_eq!(r.open_cost_basis, Amount::ZERO);
    let msg = warning(&r, "realized_wash_sales").expect("the wash scope");
    assert!(msg.contains("Rev. Rul. 2008-5"), "{msg}");
    assert!(msg.contains("$400.00 of the disallowed loss"), "{msg}");
    assert!(msg.contains("ira_roth: 1"), "{msg}");
    assert!(
        warning(&r, "realized_sheltered_accounts").is_none(),
        "an applied purchase is not named as unapplied"
    );

    assert_eq!(
        sold_at_a_loss_then("2026-04-09")
            .wash_sales
            .disallowed_by_retirement,
        amt("400.00"),
        "day 30 is inside the window"
    );
    let r = sold_at_a_loss_then("2026-04-10");
    assert_eq!(r.wash_sales.disallowed_total, Amount::ZERO);
    assert_eq!(r.wash_sales.disallowed_by_retirement, Amount::ZERO);
    assert_eq!(r.short_term, amt("-400.00"), "day 31: the loss stands");
}

/// The shares still held in the taxable book take none of the loss either:
/// a lot of 20 bought outside the window, half sold at a loss, half held,
/// with the IRA buy inside the window. The held half keeps its own cost,
/// no W basis and no tacked holding period.
#[test]
fn a_held_taxable_lot_takes_no_basis_from_an_ira_wash() {
    let r = compute(
        &[book(
            vec![
                trade("2026-01-02", "WSH", "20", "-2000.00", Effect::Opening),
                trade("2026-03-10", "WSH", "-10", "600.00", Effect::Closing),
            ],
            vec![ira("2026-03-20", "WSH", "10", "-650.00")],
        )],
        EOY,
    );
    assert_eq!(r.wash_sales.disallowed_by_retirement, amt("400.00"));
    assert_eq!(r.open_lots.len(), 1);
    let held = &r.open_lots[0];
    assert_eq!(held.cost, amt("1000.00"));
    assert_eq!(held.wash_basis, Amount::ZERO);
    assert_eq!(held.wash_tacked_days, 0);
    assert_eq!(r.open_cost_basis, amt("1000.00"));
}

/// The window runs 30 days BEFORE the sale too: an IRA buy 18 days before
/// it washes the loss, one 31 days before does not, and day 30 does.
#[test]
fn an_ira_buy_before_the_sale_inside_30_days_counts() {
    let r = sold_at_a_loss_then("2026-02-20");
    assert_eq!(r.wash_sales.disallowed_by_retirement, amt("400.00"));
    assert_eq!(r.short_term, Amount::ZERO);
    assert_eq!(
        sold_at_a_loss_then("2026-02-08")
            .wash_sales
            .disallowed_by_retirement,
        amt("400.00"),
        "day −30 is inside the window"
    );
    let r = sold_at_a_loss_then("2026-02-07");
    assert_eq!(r.wash_sales.disallowed_total, Amount::ZERO);
    assert_eq!(r.short_term, amt("-400.00"), "day −31: the loss stands");
}

/// The IRA bought 4 of the 10 shares sold: 4/10 of the 400.00 loss is
/// disallowed, the rest stands.
#[test]
fn a_partial_ira_buy_disallows_only_the_matched_shares() {
    let r = compute(
        &[book(
            vec![
                trade("2026-03-02", "WSH", "10", "-1000.00", Effect::Opening),
                trade("2026-03-10", "WSH", "-10", "600.00", Effect::Closing),
            ],
            vec![ira("2026-03-20", "WSH", "4", "-260.00")],
        )],
        EOY,
    );
    assert_eq!(r.wash_sales.disallowed_total, amt("160.00"));
    assert_eq!(r.wash_sales.disallowed_by_retirement, amt("160.00"));
    assert_eq!(r.short_term, amt("-240.00"), "the unwashed 6/10");
    assert_eq!(r.pairs[0].wash_disallowed, amt("160.00"));
}

/// A spouse's purchase washes the loss too (Pub 550, "Wash Sales"). The
/// pass reads every book it is handed, so a spouse's IRA at the spouse's
/// own brokerage washes the joint figure's loss; the seller's books alone
/// (what each spouse's own figure is computed from) do not see it, as for
/// a spouse's taxable purchase.
#[test]
fn a_spouses_ira_buy_counts_where_the_spouses_books_are_read() {
    let seller = of(vec![
        trade("2026-03-02", "WSH", "10", "-1000.00", Effect::Opening),
        trade("2026-03-10", "WSH", "-10", "600.00", Effect::Closing),
    ]);
    let mut spouse = book(vec![], vec![ira("2026-03-20", "WSH", "10", "-650.00")]);
    spouse.provider = "fid".into();
    let joint = compute(&[seller.clone(), spouse], EOY);
    assert_eq!(joint.wash_sales.disallowed_by_retirement, amt("400.00"));
    assert_eq!(joint.short_term, Amount::ZERO);
    let own = compute(&[seller], EOY);
    assert_eq!(own.wash_sales.disallowed_total, Amount::ZERO);
    assert_eq!(own.short_term, amt("-400.00"));
}

/// A purchase in an account whose tax status the feed does not state is
/// not applied on a guess: the loss stays in the figure, and the warning
/// names the purchase. One outside every loss's window is not named.
#[test]
fn an_unstated_accounts_buy_keeps_the_loss_and_is_named() {
    let r = compute(
        &[book(
            vec![
                trade("2026-03-02", "WSH", "10", "-1000.00", Effect::Opening),
                trade("2026-03-10", "WSH", "-10", "600.00", Effect::Closing),
            ],
            vec![
                unstated("2026-03-20", "WSH", "10", "-650.00"),
                unstated("2026-06-01", "WSH", "5", "-300.00"),
            ],
        )],
        EOY,
    );
    assert_eq!(r.wash_sales.disallowed_total, Amount::ZERO);
    assert_eq!(r.wash_sales.disallowed_by_retirement, Amount::ZERO);
    assert_eq!(r.short_term, amt("-400.00"), "the loss is kept");
    let msg = warning(&r, "realized_sheltered_accounts").expect("named");
    assert!(
        msg.contains("10 WSH on 2026-03-20 at schw · account …LE09"),
        "{msg}"
    );
    assert!(!msg.contains("2026-06-01"), "outside the window: {msg}");
    assert!(msg.contains("the figure keeps those losses"), "{msg}");
    assert!(
        msg.contains("In accounts whose tax status the feed does not state"),
        "{msg}"
    );
    assert!(!msg.ends_with('.'), "{msg}");
    let unstamped = warning(&r, "realized_unstamped_accounts").expect("the rows");
    assert!(unstamped.contains("unknown: 2"), "{unstamped}");

    // Only purchases outside the window: nothing is at stake, nothing named.
    let r = compute(
        &[book(
            vec![
                trade("2026-03-02", "WSH", "10", "-1000.00", Effect::Opening),
                trade("2026-03-10", "WSH", "-10", "600.00", Effect::Closing),
            ],
            vec![unstated("2026-06-01", "WSH", "5", "-300.00")],
        )],
        EOY,
    );
    assert!(warning(&r, "realized_sheltered_accounts").is_none());
    assert!(warning(&r, "realized_unstamped_accounts").is_some());
}

/// A retirement-account purchase whose owner is `owner`, in place of the
/// household's own IRA.
fn owned_by(owner: WashOwner, date: &str, symbol: &str, qty: &str, net: &str) -> WashOnlyTrade {
    WashOnlyTrade {
        owner,
        ..ira(date, symbol, qty, net)
    }
}

/// A minor's Roth IRA (E*TRADE's `ROTH_IRA_MINORS`) under the parent's
/// login buys the ticker 10 days after the parent's loss sale. That is the
/// child's acquisition, and § 1091 reaches a spouse's purchase (Pub 550)
/// but not a child's: the loss stands, and the purchase is named.
#[test]
fn a_minors_ira_buy_leaves_the_loss_and_is_named() {
    let r = compute(
        &[book(
            vec![
                trade("2026-03-02", "WSH", "10", "-1000.00", Effect::Opening),
                trade("2026-03-10", "WSH", "-10", "600.00", Effect::Closing),
            ],
            vec![owned_by(
                WashOwner::Other("ROTH_IRA_MINORS".into()),
                "2026-03-20",
                "WSH",
                "10",
                "-650.00",
            )],
        )],
        EOY,
    );
    assert_eq!(r.wash_sales.disallowed_total, Amount::ZERO);
    assert_eq!(r.wash_sales.disallowed_by_retirement, Amount::ZERO);
    assert_eq!(r.short_term, amt("-400.00"), "the loss stands");
    let msg = warning(&r, "realized_sheltered_accounts").expect("named");
    assert!(
        msg.contains("10 WSH on 2026-03-20 at schw · account …LE09 (`ROTH_IRA_MINORS`)"),
        "{msg}"
    );
    assert!(
        msg.contains("In retirement accounts that are someone else's"),
        "{msg}"
    );
    assert!(msg.contains("not extended to a child's"), "{msg}");
    assert!(!msg.contains("tax status the feed does not state"), "{msg}");
}

/// An inherited IRA under the household's own login is the household's: the
/// beneficiary owns and directs it, so its purchase washes the loss for good
/// like the holder's own IRA's.
#[test]
fn an_inherited_ira_buy_applies() {
    let inherited = crate::estimate::account_tax::wash_owner(
        crate::estimate::account_tax::RetirementRegistration::Inherited,
    );
    let r = compute(
        &[book(
            vec![
                trade("2026-03-02", "WSH", "10", "-1000.00", Effect::Opening),
                trade("2026-03-10", "WSH", "-10", "600.00", Effect::Closing),
            ],
            vec![owned_by(inherited, "2026-03-20", "WSH", "10", "-650.00")],
        )],
        EOY,
    );
    assert_eq!(r.wash_sales.disallowed_by_retirement, amt("400.00"));
    assert_eq!(r.short_term, Amount::ZERO);
    assert!(warning(&r, "realized_sheltered_accounts").is_none());
}

/// A retirement registration the provider's vocabulary does not place is
/// named and not applied, beside an unstamped account's purchase, each
/// under its own reason.
#[test]
fn an_unplaced_retirement_registration_is_named_not_applied() {
    let r = compute(
        &[book(
            vec![
                trade("2026-03-02", "WSH", "10", "-1000.00", Effect::Opening),
                trade("2026-03-10", "WSH", "-10", "600.00", Effect::Closing),
            ],
            vec![
                owned_by(
                    WashOwner::Unknown("NEW_PLAN_KIND".into()),
                    "2026-03-20",
                    "WSH",
                    "4",
                    "-260.00",
                ),
                unstated("2026-03-21", "WSH", "3", "-195.00"),
            ],
        )],
        EOY,
    );
    assert_eq!(r.wash_sales.disallowed_total, Amount::ZERO);
    assert_eq!(r.short_term, amt("-400.00"), "the loss stands");
    let msg = warning(&r, "realized_sheltered_accounts").expect("named");
    assert!(
        msg.contains(
            "In retirement accounts whose registration the engine does not place: 4 WSH \
             on 2026-03-20 at schw · account …LE09 (`NEW_PLAN_KIND`)"
        ),
        "{msg}"
    );
    assert!(
        msg.contains(
            "In accounts whose tax status the feed does not state: 3 WSH on 2026-03-21 at \
             schw · account …LE09."
        ),
        "{msg}"
    );
    assert!(msg.contains("`crates/tax-core/src/stamps.rs`"), "{msg}");
}

/// One allocation across taxable and retirement replacements, in purchase
/// order, each share used once. Two losses of 10 shares (400.00 and
/// 300.00), then 6 shares bought in the taxable book on 03-15 and 10 in the
/// IRA on 03-18. The first loss takes the 6 taxable shares (240.00 into
/// their basis) and 4 IRA shares (160.00 lost); the second finds the
/// taxable lot used up and takes the 6 IRA shares left (180.00 lost), so
/// 120.00 of it stands.
#[test]
fn taxable_and_ira_replacements_allocate_once_in_purchase_order() {
    let r = compute(
        &[book(
            vec![
                trade("2026-03-02", "WSH", "20", "-2000.00", Effect::Opening),
                trade("2026-03-10", "WSH", "-10", "600.00", Effect::Closing),
                trade("2026-03-12", "WSH", "-10", "700.00", Effect::Closing),
                trade("2026-03-15", "WSH", "6", "-390.00", Effect::Opening),
            ],
            vec![ira("2026-03-18", "WSH", "10", "-650.00")],
        )],
        EOY,
    );
    let wash = &r.wash_sales;
    assert_eq!(wash.disallowed_total, amt("580.00"));
    assert_eq!(wash.deferred_into_open_basis, amt("240.00"));
    assert_eq!(wash.disallowed_by_retirement, amt("340.00"));
    assert_eq!(wash.pairs_affected, 2);
    assert_eq!(r.short_term, amt("-120.00"));
    let held = &r.open_lots[0];
    assert_eq!((held.quantity, held.wash_basis), (6_000_000, amt("240.00")));

    // The IRA bought first: it takes the first 6 shares of the loss, and
    // the taxable lot bought after it the other 4.
    let r = compute(
        &[book(
            vec![
                trade("2026-03-02", "WSH", "10", "-1000.00", Effect::Opening),
                trade("2026-03-10", "WSH", "-10", "600.00", Effect::Closing),
                trade("2026-03-16", "WSH", "10", "-650.00", Effect::Opening),
            ],
            vec![ira("2026-03-14", "WSH", "6", "-390.00")],
        )],
        EOY,
    );
    assert_eq!(r.wash_sales.disallowed_by_retirement, amt("240.00"));
    assert_eq!(r.wash_sales.deferred_into_open_basis, amt("160.00"));

    // Bought the same day: with no execution order across books, the
    // taxable purchase is matched first.
    let r = compute(
        &[book(
            vec![
                trade("2026-03-02", "WSH", "10", "-1000.00", Effect::Opening),
                trade("2026-03-10", "WSH", "-10", "600.00", Effect::Closing),
                trade("2026-03-15", "WSH", "6", "-390.00", Effect::Opening),
            ],
            vec![ira("2026-03-15", "WSH", "10", "-650.00")],
        )],
        EOY,
    );
    assert_eq!(r.wash_sales.deferred_into_open_basis, amt("240.00"));
    assert_eq!(r.wash_sales.disallowed_by_retirement, amt("160.00"));
}

/// The IRA's own sale of the shares does not free them: the purchase is
/// what § 1091(a) tests, so a buy and sale inside the IRA before the loss
/// sale still washes it.
#[test]
fn an_ira_sale_does_not_shrink_the_replacement() {
    let mut sold_in_ira = ira("2026-03-05", "WSH", "-10", "640.00");
    sold_in_ira.trade.effect = Effect::Closing;
    let r = compute(
        &[book(
            vec![
                trade("2026-03-02", "WSH", "10", "-1000.00", Effect::Opening),
                trade("2026-03-10", "WSH", "-10", "600.00", Effect::Closing),
            ],
            vec![ira("2026-03-03", "WSH", "10", "-650.00"), sold_in_ira],
        )],
        EOY,
    );
    assert_eq!(r.wash_sales.disallowed_by_retirement, amt("400.00"));
    assert_eq!(r.pairs.len(), 1, "the IRA's sale is no pair");
}

/// A call bought in the IRA on stock sold at a loss replaces 100 shares a
/// contract (Pub 550's cross-instrument case, the default identity), and a
/// half-contract's worth of loss stands when the IRA bought too few.
#[test]
fn the_identity_rules_apply_to_ira_purchases() {
    let mut call = ira("2026-03-20", "WSH 2026-06-19 call 50.00", "1", "-120.00");
    call.trade.expires = Some("2026-06-19".into());
    let r = compute(
        &[book(
            vec![
                trade("2026-03-02", "WSH", "150", "-15000.00", Effect::Opening),
                trade("2026-03-10", "WSH", "-150", "9000.00", Effect::Closing),
            ],
            vec![call],
        )],
        EOY,
    );
    assert_eq!(r.wash_sales.disallowed_by_retirement, amt("4000.00"));
    assert_eq!(r.short_term, amt("-2000.00"), "50 of the 150 shares");
}

/// One provider for `year` with the adjacent years' captures attached, the
/// way `trades::attach_history` attaches them.
fn with_history(
    trades: Vec<Trade>,
    earlier_wash_only: Vec<WashOnlyTrade>,
    later_wash_only: Vec<WashOnlyTrade>,
) -> ProviderTrades {
    ProviderTrades {
        provider: "schw".into(),
        trades,
        history: Some(LotHistory {
            year: 2026,
            earlier: Vec::new(),
            gap: HistoryGap {
                year: 2024,
                cause: GapCause::Missing,
            },
            later: Vec::new(),
            earlier_wash_only,
            later_wash_only,
            next_year: NextYear::Read,
            holdings: Holdings::Unverified(UnverifiedReason::NoCapture),
            feed_gaps: Vec::new(),
        }),
        ..ProviderTrades::default()
    }
}

/// § 1091(a) counts days, not tax years. A December loss with a January
/// IRA buy (the next year's capture) is disallowed in the year and rides
/// no January basis; a January loss with a December IRA buy (the earlier
/// year's capture) is disallowed too. A January IRA buy past the window
/// is not read.
#[test]
fn ira_buys_across_the_year_boundary_wash() {
    let trades = vec![
        trade("2026-01-02", "JAN", "10", "-1000.00", Effect::Opening),
        trade("2026-01-10", "JAN", "-10", "600.00", Effect::Closing), // −400
        trade("2026-11-02", "DEC", "10", "-1000.00", Effect::Opening),
        trade("2026-12-20", "DEC", "-10", "700.00", Effect::Closing), // −300
    ];
    let r = compute(
        &[with_history(
            trades.clone(),
            vec![ira("2025-12-28", "JAN", "10", "-640.00")],
            vec![ira("2027-01-05", "DEC", "10", "-680.00")],
        )],
        "2027-03-01",
    );
    let wash = &r.wash_sales;
    assert_eq!(wash.disallowed_total, amt("700.00"));
    assert_eq!(wash.disallowed_by_retirement, amt("700.00"));
    assert_eq!(wash.deferred_into_next_year, Amount::ZERO, "no basis");
    assert_eq!(r.short_term, Amount::ZERO);

    let r = compute(
        &[with_history(
            trades,
            Vec::new(),
            vec![ira("2027-02-15", "DEC", "10", "-680.00")],
        )],
        "2027-03-01",
    );
    assert_eq!(r.wash_sales.disallowed_total, Amount::ZERO);
    assert_eq!(r.short_term, amt("-700.00"));
}

/// An earlier year's own loss uses up the IRA shares it washes against, in
/// purchase order. A December 2025 loss (350.00) finds the December IRA
/// buy before the January taxable buy, so its loss is lost there and
/// carries no basis into the January shares; January's own loss then finds
/// the IRA shares used and stands. Without the IRA buy the December loss
/// rides the January shares and deepens January's loss instead.
#[test]
fn an_earlier_years_loss_uses_the_ira_shares_first() {
    let year = vec![
        trade("2026-01-02", "CAR", "10", "-1000.00", Effect::Opening),
        trade("2026-01-10", "CAR", "-10", "600.00", Effect::Closing), // −400
    ];
    let earlier = vec![
        trade("2025-11-03", "CAR", "10", "-1000.00", Effect::Opening),
        trade("2025-12-15", "CAR", "-10", "650.00", Effect::Closing), // 2025's −350
    ];
    let mut pt = with_history(
        year.clone(),
        vec![ira("2025-12-28", "CAR", "10", "-640.00")],
        Vec::new(),
    );
    pt.history.as_mut().unwrap().earlier = earlier.clone();
    let r = compute(&[pt], "2026-12-31");
    assert_eq!(r.wash_sales.disallowed_total, Amount::ZERO);
    assert_eq!(r.wash_sales.carried_in, Amount::ZERO, "no basis carried");
    assert_eq!(r.short_term, amt("-400.00"));

    let mut pt = with_history(year, Vec::new(), Vec::new());
    pt.history.as_mut().unwrap().earlier = earlier;
    let r = compute(&[pt], "2026-12-31");
    assert_eq!(r.wash_sales.carried_in, amt("350.00"));
    assert_eq!(r.short_term, amt("-750.00"));
}

/// The figure is the pairs, and every disallowed cent lands somewhere:
/// over seeded books with retirement purchases beside the taxable trades,
/// the year's disallowance is the basis it raised on later sales, the part
/// riding open shares, and the part lost to the IRA, and no pair carries
/// basis from an IRA wash. A book whose IRA purchases match no loss
/// returns exactly what the book without them returns.
#[test]
fn retirement_washes_always_reconcile() {
    let mut seed: u64 = 0x1ea5;
    let mut next = |n: u64| {
        seed ^= seed << 13;
        seed ^= seed >> 7;
        seed ^= seed << 17;
        seed % n
    };
    let date = |day: u64| {
        let (m, d) = ((day - 1) / 28 + 1, (day - 1) % 28 + 1);
        format!("2026-{m:02}-{d:02}")
    };
    let mut lost = 0;
    for _ in 0..400 {
        let mut trades = Vec::new();
        for _ in 0..next(20) {
            let qty = 1 + next(9) as i64;
            let buy = next(2) == 0;
            let cash = qty * (50 + next(100) as i64) * 100;
            trades.push(Trade {
                quantity: if buy { qty } else { -qty } * 1_000_000,
                net_amount: Amount::from_cents(if buy { -cash } else { cash }),
                ..trade(
                    &date(1 + next(200)),
                    ["AAA", "BBB"][next(2) as usize],
                    "1",
                    "-1",
                    Effect::Infer,
                )
            });
        }
        let kept: Vec<WashOnlyTrade> = (0..next(6))
            .map(|_| {
                let qty = (1 + next(9)).to_string();
                ira(
                    &date(1 + next(200)),
                    ["AAA", "BBB"][next(2) as usize],
                    &qty,
                    "-500.00",
                )
            })
            .collect();
        for identity in [WashIdentity::Exact, WashIdentity::Broad] {
            let r = compute_with(&[book(trades.clone(), kept.clone())], EOY, identity);
            let sum: Amount = r.pairs.iter().map(Pair::gain).sum();
            assert_eq!(sum, r.short_term + r.long_term);
            let disallowed: Amount = r.pairs.iter().map(|p| p.wash_disallowed).sum();
            let basis: Amount = r.pairs.iter().map(|p| p.wash_basis).sum();
            let w = &r.wash_sales;
            assert_eq!(disallowed, w.disallowed_total);
            assert_eq!(
                disallowed,
                basis + w.deferred_into_open_basis + w.disallowed_by_retirement
            );
            assert!(w.disallowed_by_retirement <= w.disallowed_total);
            let open: Amount = r.open_lots.iter().map(|l| l.cost + l.wash_basis).sum();
            assert_eq!(open, r.open_cost_basis);
            if identity == WashIdentity::Exact {
                lost += usize::from(w.disallowed_by_retirement.is_positive());
            }
        }
        // IRA purchases of a symbol the book never trades change nothing.
        let elsewhere: Vec<WashOnlyTrade> = kept
            .iter()
            .map(|w| {
                let mut w = w.clone();
                w.trade.symbol = "ZZZ".into();
                w
            })
            .collect();
        let with = compute(&[book(trades.clone(), elsewhere)], EOY);
        let mut without_rows = book(trades.clone(), Vec::new());
        without_rows.sheltered_rows = with_rows_counted(kept.len());
        let without = compute(&[without_rows], EOY);
        assert_eq!(format!("{with:?}"), format!("{without:?}"));
    }
    assert!(lost > 50, "{lost}");
}

/// The sheltered-row counts `book` gives `n` retirement rows.
fn with_rows_counted(n: usize) -> BTreeMap<String, usize> {
    if n == 0 {
        BTreeMap::new()
    } else {
        BTreeMap::from([("ira_roth".to_string(), n)])
    }
}
