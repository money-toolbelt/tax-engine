//! The lot history across years: earlier years' captures supply the lots a
//! sale this year closes (basis, holding period — IRC § 1222, Pub 550), and
//! washes cross the year boundary both ways (§ 1091, § 1223(3)). Synthetic
//! trades only.

use super::tests::{amt, option_trade, trade};
use super::*;

/// One provider's trades for `year`, with the adjacent years attached the
/// way `trades::attach_history` attaches them.
fn year_of(
    year: u16,
    earlier: Vec<Trade>,
    trades: Vec<Trade>,
    later: Vec<Trade>,
    gap: u16,
) -> ProviderTrades {
    let next_year = if later.is_empty() {
        NextYear::Missing
    } else {
        NextYear::Read
    };
    ProviderTrades {
        provider: "schw".into(),
        trades,
        history: Some(LotHistory {
            year,
            earlier,
            gap: HistoryGap {
                year: gap,
                cause: GapCause::Missing,
            },
            later,
            next_year,
            holdings: Holdings::Unverified(UnverifiedReason::NoCapture),
            feed_gaps: Vec::new(),
            earlier_wash_only: Vec::new(),
            later_wash_only: Vec::new(),
        }),
        ..ProviderTrades::default()
    }
}

/// The provider's attached history, for a test to adjust.
fn hist(pt: &mut ProviderTrades) -> &mut LotHistory {
    pt.history.as_mut().expect("attached")
}

fn warning<'a>(r: &'a RealizedYtd, code: &str) -> Option<&'a str> {
    r.warnings
        .iter()
        .find(|w| w.code == code)
        .map(|w| w.message.as_str())
}

/// A lot bought in an earlier year's capture and sold this year more than a
/// year later is long-term (§ 1222), with the earlier opening as its basis.
/// Without the history the same sale is an unmatched close. The earlier
/// year's own round trip is that year's figure, not this one's.
#[test]
fn a_prior_year_lot_closed_this_year_is_long_term() {
    let earlier = vec![
        trade("2025-02-03", "OLD", "5", "-500.00", Effect::Opening),
        trade("2025-02-10", "OLD", "-5", "800.00", Effect::Closing),
        trade("2025-03-02", "XYZ", "10", "-1000.00", Effect::Opening),
    ];
    let sale = || trade("2026-06-01", "XYZ", "-10", "1500.00", Effect::Closing);
    let r = compute(
        &[year_of(2026, earlier, vec![sale()], vec![], 2024)],
        "2026-12-31",
    );
    assert_eq!(r.long_term, amt("500.00"));
    assert_eq!(
        r.short_term,
        Amount::ZERO,
        "2025's round trip is not 2026's"
    );
    assert_eq!((r.trades, r.matched_pairs, r.unmatched_closes), (1, 1, 0));
    assert_eq!(r.pairs.len(), 1);
    assert_eq!(r.pairs[0].opened, "2025-03-02");
    assert_eq!(r.pairs[0].term, Term::Long);
    assert_eq!(r.open_cost_basis, Amount::ZERO);
    let h = &r.history[0];
    assert_eq!((h.from_year, h.prior_lots_closed), (Some(2025), 1));
    let scope = warning(&r, "realized_scope").unwrap();
    assert!(scope.contains("schw lots from 2025"), "{scope}");

    // The same sale read from its own year alone: unmatched, as before.
    let alone = compute(&[super::tests::of(vec![sale()])], "2026-12-31");
    assert_eq!(alone.unmatched_closes, 1);
    assert_eq!(alone.excluded_cash_flow, amt("1500.00"));
    assert_eq!(alone.long_term, Amount::ZERO);
}

/// A prior-year lot held a year or less is short-term: sold ON the first
/// anniversary of the purchase it is still short; the day after, long
/// (Pub 550, "Holding Period").
#[test]
fn a_prior_year_lot_held_under_a_year_is_short_term() {
    let r = compute(
        &[year_of(
            2026,
            vec![trade(
                "2025-09-15",
                "ABC",
                "10",
                "-1000.00",
                Effect::Opening,
            )],
            vec![
                trade("2026-03-02", "ABC", "-4", "380.00", Effect::Closing),
                trade("2026-09-15", "ABC", "-3", "360.00", Effect::Closing),
                trade("2026-09-16", "ABC", "-3", "390.00", Effect::Closing),
            ],
            vec![],
            2024,
        )],
        "2026-12-31",
    );
    let terms: Vec<(&str, Term)> = r
        .pairs
        .iter()
        .map(|p| (p.closed.as_str(), p.term))
        .collect();
    assert_eq!(
        terms,
        [
            ("2026-03-02", Term::Short),
            ("2026-09-15", Term::Short),
            ("2026-09-16", Term::Long),
        ]
    );
    // 380 − 400 and 360 − 300 short; 390 − 300 long.
    assert_eq!(r.short_term, amt("40.00"));
    assert_eq!(r.long_term, amt("90.00"));
}

/// A December loss replaced by a January buy washes (§ 1091(a) counts 30
/// days, not the tax year). In the loss year the loss is disallowed and
/// rides the January shares; the next year's sales and its buys past the
/// window are not read. In the next year the January shares carry the
/// deferred loss as basis and the washed shares' holding period (§ 1091(d),
/// § 1223(3)).
#[test]
fn a_december_loss_washed_by_a_january_buy() {
    let y2026 = vec![
        trade("2026-11-02", "DEC", "10", "-1000.00", Effect::Opening),
        trade("2026-12-20", "DEC", "-10", "600.00", Effect::Closing), // −400
    ];
    let y2027 = vec![
        trade("2027-01-05", "DEC", "10", "-620.00", Effect::Opening),
        trade("2027-01-12", "DEC", "-10", "640.00", Effect::Closing),
        trade("2027-02-15", "DEC", "10", "-700.00", Effect::Opening),
    ];
    let r = compute(
        &[year_of(2026, vec![], y2026.clone(), y2027.clone(), 2025)],
        "2027-03-01",
    );
    let wash = &r.wash_sales;
    assert_eq!(wash.disallowed_total, amt("400.00"));
    assert_eq!(wash.deferred_into_next_year, amt("400.00"));
    assert_eq!(wash.deferred_into_open_basis, Amount::ZERO);
    assert_eq!(r.short_term, Amount::ZERO, "the loss is disallowed in 2026");
    assert_eq!(r.pairs.len(), 1, "2027's sale is not 2026's");
    assert_eq!(r.pairs[0].wash_disallowed, amt("400.00"));
    assert_eq!(
        r.open_cost_basis,
        Amount::ZERO,
        "nothing held at 2026's end"
    );
    assert!(r.open_lots.is_empty());
    assert_eq!(
        r.history[0].later_openings, 1,
        "February is past the window"
    );
    let msg = warning(&r, "realized_wash_sales").unwrap();
    assert!(msg.contains("first 30 days of the next year"), "{msg}");
    // Without the next year's capture the loss stands.
    let alone = compute(
        &[year_of(2026, vec![], y2026.clone(), vec![], 2025)],
        "2027-03-01",
    );
    assert_eq!(alone.short_term, amt("-400.00"));

    // 2027: the January lot's sale carries the deferred loss: 640 − 620 −
    // 400 = −380, and its holding period starts 48 days earlier (the days
    // the washed shares were held).
    let next = compute(&[year_of(2027, y2026, y2027, vec![], 2025)], "2027-12-31");
    assert_eq!(next.wash_sales.carried_in, amt("400.00"));
    assert_eq!(next.wash_sales.disallowed_total, Amount::ZERO);
    let sold = &next.pairs[0];
    assert_eq!(
        (sold.wash_basis, sold.wash_tacked_days),
        (amt("400.00"), 48)
    );
    assert_eq!(sold.acquired(), "2026-11-18");
    assert_eq!(next.short_term, amt("-380.00"));
    // The February buy is open at 2027's end with its own cost.
    assert_eq!(next.open_cost_basis, amt("700.00"));
}

/// § 1223(3) across the boundary: shares washed after more than a year lend
/// that year to their January replacement, so a sale of the replacement
/// eleven months later is long-term.
#[test]
fn a_tacked_holding_period_crosses_the_year_into_long_term() {
    let earlier = vec![
        trade("2025-12-01", "TCK", "10", "-1000.00", Effect::Opening),
        trade("2026-12-20", "TCK", "-10", "600.00", Effect::Closing), // −400
    ];
    let r = compute(
        &[year_of(
            2027,
            earlier,
            vec![
                trade("2027-01-05", "TCK", "10", "-620.00", Effect::Opening),
                trade("2027-12-01", "TCK", "-10", "1100.00", Effect::Closing),
            ],
            vec![],
            2024,
        )],
        "2027-12-31",
    );
    let sold = &r.pairs[0];
    assert_eq!(sold.wash_tacked_days, 384, "2025-12-01 to 2026-12-20");
    assert_eq!(Term::of(&sold.opened, &sold.closed), Term::Short);
    assert_eq!(sold.term, Term::Long);
    // 1100 − 620 − 400.
    assert_eq!(r.long_term, amt("80.00"));
    assert_eq!(r.short_term, Amount::ZERO);
}

/// A missing prior-year capture keeps today's behaviour — the close is
/// unmatched and its cash excluded — and the warning names the provider and
/// the year whose capture would supply the lot. A provider whose history
/// stops earlier names that year; one with no unmatched close is not named.
#[test]
fn a_missing_prior_year_capture_is_named() {
    let schw = year_of(
        2026,
        vec![],
        vec![trade("2026-02-02", "OLD", "-5", "700.00", Effect::Closing)],
        vec![],
        2025,
    );
    let mut rhd = year_of(
        2026,
        vec![trade("2024-05-01", "AAA", "1", "-10.00", Effect::Opening)],
        vec![trade("2026-04-01", "BBB", "-2", "50.00", Effect::Closing)],
        vec![],
        2023,
    );
    rhd.provider = "rhd".into();
    let mut m1 = year_of(
        2026,
        vec![],
        vec![trade("2026-04-01", "CCC", "1", "-20.00", Effect::Opening)],
        vec![],
        2025,
    );
    m1.provider = "m1f".into();
    let r = compute(&[schw, rhd, m1], "2026-12-31");
    assert_eq!(r.unmatched_closes, 2);
    assert_eq!(r.excluded_cash_flow, amt("750.00"));
    assert_eq!(r.short_term, Amount::ZERO);
    let msg = warning(&r, "realized_missing_history").expect("the gap is named");
    assert!(msg.contains("trades/2025/schw.json is missing"), "{msg}");
    assert!(
        msg.contains("tax pull --year 2025 --only trades --provider schw --force"),
        "{msg}"
    );
    assert!(msg.contains("trades/2023/rhd.json"), "{msg}");
    assert!(
        !msg.contains("m1f"),
        "no unmatched close, nothing to find: {msg}"
    );
    let scope = warning(&r, "realized_scope").unwrap();
    assert!(
        scope.contains("m1f lots from this year (no 2025 capture), no next-year capture"),
        "{scope}"
    );

    // An unreadable capture is named as such.
    let mut torn = year_of(
        2026,
        vec![],
        vec![trade("2026-02-02", "OLD", "-5", "700.00", Effect::Closing)],
        vec![],
        2025,
    );
    hist(&mut torn).gap.cause = GapCause::Unreadable;
    let r = compute(&[torn], "2026-12-31");
    let msg = warning(&r, "realized_missing_history").unwrap();
    assert!(msg.contains("trades/2025/schw.json is unreadable"), "{msg}");

    // No history looked up (one capture read alone): no such warning.
    let r = compute(
        &[super::tests::of(vec![trade(
            "2026-02-02",
            "OLD",
            "-5",
            "700.00",
            Effect::Closing,
        )])],
        "2026-12-31",
    );
    assert!(warning(&r, "realized_missing_history").is_none());
}

/// An unreadable next-year capture is named — the January replacement of a
/// December loss would go unseen — and the scope says which next-year
/// captures were read. Undated rows in an adjacent year's capture are
/// counted apart from the year's own.
#[test]
fn an_unreadable_next_year_and_adjacent_undated_rows_are_named() {
    let mut pt = year_of(
        2026,
        vec![trade("2025-13-40", "BAD", "1", "-10.00", Effect::Opening)],
        vec![trade("2026-12-20", "DEC", "1", "-10.00", Effect::Opening)],
        vec![],
        2024,
    );
    hist(&mut pt).next_year = NextYear::Unreadable;
    let r = compute(&[pt.clone()], "2026-12-31");
    let msg = warning(&r, "realized_next_year_unreadable").expect("named");
    assert!(msg.contains("trades/2027/schw.json"), "{msg}");
    let scope = warning(&r, "realized_scope").unwrap();
    assert!(scope.contains("next year's capture UNREADABLE"), "{scope}");
    let wash = warning(&r, "realized_wash_sales").unwrap();
    assert!(
        wash.contains("1 trade event(s) in the earlier or next years' captures"),
        "{wash}"
    );
    assert!(
        !wash.contains("carried unparseable dates and were EXCLUDED"),
        "{wash}"
    );
    assert_eq!(r.trades, 1, "the earlier year's row is not this year's");

    // An undated row in the next year's capture is counted the same way;
    // a dated one past the 30-day window is out of scope and not counted.
    hist(&mut pt).next_year = NextYear::Read;
    hist(&mut pt).later = vec![
        trade("2027-02-30", "JAN", "1", "-10.00", Effect::Opening),
        trade("2027-03-15", "MAR", "1", "-10.00", Effect::Opening),
    ];
    let r = compute(&[pt], "2027-03-31");
    let wash = warning(&r, "realized_wash_sales").unwrap();
    assert!(
        wash.contains("2 trade event(s) in the earlier or next years' captures"),
        "{wash}"
    );
    assert_eq!(r.history[0].later_openings, 1, "the undated January row");
}

/// The open lots at the year end, split where a deferral covers only some of
/// a replacement's shares: each entry carries one basis and one holding
/// period, and together they are `open_cost_basis`.
#[test]
fn open_lots_carry_basis_and_the_tacked_holding_period() {
    let r = compute(
        &[year_of(
            2026,
            vec![],
            vec![
                trade("2026-03-02", "WSH", "10", "-1000.00", Effect::Opening),
                trade("2026-03-10", "WSH", "-10", "600.00", Effect::Closing), // −400
                trade("2026-03-20", "WSH", "15", "-975.00", Effect::Opening),
                trade("2026-06-01", "NEW", "5", "-300.00", Effect::Opening),
            ],
            vec![],
            2025,
        )],
        "2026-12-31",
    );
    let lots: Vec<(&str, i64, Amount, Amount, i64)> = r
        .open_lots
        .iter()
        .map(|l| {
            (
                l.symbol.as_str(),
                l.quantity / 1_000_000,
                l.cost,
                l.wash_basis,
                l.wash_tacked_days,
            )
        })
        .collect();
    assert_eq!(
        lots,
        [
            ("NEW", 5, amt("300.00"), Amount::ZERO, 0),
            ("WSH", 10, amt("650.00"), amt("400.00"), 8),
            ("WSH", 5, amt("325.00"), Amount::ZERO, 0),
        ]
    );
    let total: Amount = r.open_lots.iter().map(|l| l.cost + l.wash_basis).sum();
    assert_eq!(total, r.open_cost_basis);
    assert_eq!(r.open_cost_basis, amt("1675.00"));
    let washed = &r.open_lots[1];
    assert_eq!(washed.acquired().as_deref(), Some("2026-03-12"));
    assert_eq!(washed.short_term_through().as_deref(), Some("2027-03-12"));
}

/// An option lot from an earlier year that expired in that year is that
/// year's unresolved position, not this one's; one expiring this year is.
#[test]
fn an_earlier_years_expired_option_is_not_this_years_unresolved() {
    let old = "UND 2025-07-18 call 50.00";
    let new = "UND 2026-02-20 call 50.00";
    let r = compute(
        &[year_of(
            2026,
            vec![option_trade(
                "2025-06-01",
                old,
                "-1",
                "150.00",
                Effect::Opening,
                "2025-07-18",
            )],
            vec![option_trade(
                "2026-02-01",
                new,
                "-1",
                "90.00",
                Effect::Opening,
                "2026-02-20",
            )],
            vec![],
            2024,
        )],
        "2026-12-31",
    );
    assert_eq!(r.unresolved_option_lots, 1);
    assert_eq!(r.unresolved_options, amt("90.00"));
    assert_eq!(r.open_cost_basis, Amount::ZERO);
}

/// The year-end clock: an option open at Dec 31 that expires in January is
/// open basis for the year even when the engine runs in March.
#[test]
fn the_open_lots_are_read_at_the_year_end() {
    let r = compute(
        &[year_of(
            2026,
            vec![],
            vec![option_trade(
                "2026-12-01",
                "UND 2027-01-15 put 40.00",
                "1",
                "-80.00",
                Effect::Opening,
                "2027-01-15",
            )],
            vec![],
            2025,
        )],
        "2027-03-01",
    );
    assert_eq!(r.unresolved_option_lots, 0);
    assert_eq!(r.open_cost_basis, amt("80.00"));
    assert_eq!(r.open_lots.len(), 1);
}

/// Over seeded books spanning three captures (2025 as history, 2026 as the
/// year, January 2027 as replacements), under both identity readings: the
/// pairs are the year's sales only and sum to the figure; the open lots sum
/// to the carried basis; and every disallowed cent of the year, plus what
/// earlier years carried in, lands on a sale of the year or on basis carried
/// past its end.
#[test]
fn the_history_replay_always_reconciles() {
    let mut seed: u64 = 0x10ad;
    let mut next = |n: u64| {
        seed ^= seed << 13;
        seed ^= seed >> 7;
        seed ^= seed << 17;
        seed % n
    };
    const SYMBOLS: [&str; 3] = ["AAA", "BBB", "AAA 2027-06-18 call 50.00"];
    let (mut carried, mut next_year, mut prior, mut long, mut held) = (0, 0, 0, 0, 0);
    let mut phantoms = 0;
    for _ in 0..500 {
        let mut providers = Vec::new();
        for provider in ["p1", "p2"] {
            let (mut earlier, mut year, mut later) = (Vec::new(), Vec::new(), Vec::new());
            for _ in 0..next(30) {
                // Clustered around the boundaries, so washes cross them.
                let (y, m, d) = match next(5) {
                    0 => (2025, 1 + next(12), 1 + next(28)),
                    1 => (2025, 12, 1 + next(31)),
                    2 => (2026, 1, 1 + next(31)),
                    3 => (2026, 2 + next(11), 1 + next(28)),
                    _ => match next(2) {
                        0 => (2026, 12, 1 + next(31)),
                        _ => (2027, 1, 1 + next(31)),
                    },
                };
                let qty = 1 + next(9) as i64;
                let buy = next(2) == 0;
                let cash = qty * (50 + next(100) as i64) * 100 + next(99) as i64;
                let symbol = SYMBOLS[next(3) as usize];
                let t = Trade {
                    date: format!("{y}-{m:02}-{d:02}"),
                    time: None,
                    symbol: symbol.into(),
                    quantity: if buy { qty } else { -qty } * 1_000_000,
                    net_amount: Amount::from_cents(if buy { -cash } else { cash }),
                    effect: [Effect::Opening, Effect::Closing, Effect::Infer][next(3) as usize],
                    valid: true,
                    expires: symbol.contains("call").then(|| "2027-06-18".to_string()),
                    signing: CashSigning::Raw,
                    delivery: None,
                    account: None,
                    transfer: None,
                    split: None,
                    restated: None,
                    lot: None,
                };
                match y {
                    2025 => earlier.push(t),
                    2026 => year.push(t),
                    _ => later.push(t),
                }
            }
            let mut pt = year_of(2026, earlier, year, later, 2024);
            pt.provider = provider.into();
            // Holdings evidence on two books in three, on a day either side
            // of the year start, so phantom closes mix into the replay.
            if next(3) > 0 {
                let as_of = if next(2) == 0 {
                    format!("2025-12-{:02}", 1 + next(31))
                } else {
                    format!("2026-{:02}-{:02}", 1 + next(12), 1 + next(28))
                };
                let (a, b, c) = (next(12) as i64, next(12) as i64, next(5) as i64);
                let with_options = next(2) == 0;
                let no_options = UnverifiedReason::NoOptionFeed {
                    as_of: as_of.clone(),
                };
                hist(&mut pt).holdings = Holdings::Snapshot(HeldBook {
                    as_of,
                    equities: [
                        ("AAA".to_string(), a * 1_000_000),
                        ("BBB".to_string(), b * 1_000_000),
                    ]
                    .into(),
                    options: if with_options {
                        Ok([(SYMBOLS[2].to_string(), c * 1_000_000)].into())
                    } else {
                        Err(no_options)
                    },
                    unknown: Default::default(),
                    accounts: Default::default(),
                    tagged: false,
                    default_accounts: Default::default(),
                });
            }
            providers.push(pt);
        }
        for identity in [WashIdentity::Exact, WashIdentity::Broad] {
            let r = compute_with(&providers, "2027-02-01", identity);
            assert!(r.pairs.iter().all(|p| p.closed.starts_with("2026")));
            let sum: Amount = r.pairs.iter().map(Pair::gain).sum();
            assert_eq!(sum, r.short_term + r.long_term);
            let open: Amount = r.open_lots.iter().map(|l| l.cost + l.wash_basis).sum();
            assert_eq!(open, r.open_cost_basis, "{providers:?}");
            let w = &r.wash_sales;
            let open_wash: Amount = r.open_lots.iter().map(|l| l.wash_basis).sum();
            assert_eq!(
                open_wash,
                w.deferred_into_open_basis + w.carried_into_open_basis
            );
            let disallowed: Amount = r.pairs.iter().map(|p| p.wash_disallowed).sum();
            let basis: Amount = r.pairs.iter().map(|p| p.wash_basis).sum();
            assert_eq!(disallowed, w.disallowed_total);
            assert_eq!(
                disallowed + w.carried_in,
                basis + w.deferred_into_open_basis + w.deferred_into_next_year,
                "{providers:?}"
            );
            for p in &r.pairs {
                assert_eq!(p.term, Term::of(&p.acquired(), &p.closed));
            }
            for h in &r.history {
                // The closed lots; an option expired before the year is
                // listed, not closed.
                let mine = r
                    .phantom_lots
                    .iter()
                    .filter(|l| l.provider == h.provider && l.class.asks());
                let (qty, basis) =
                    mine.fold((0, Amount::ZERO), |(q, b), l| (q + l.quantity, b + l.basis));
                assert_eq!((qty, basis), (h.phantom.quantity, h.phantom.basis));
            }
            phantoms += r.phantom_lots.len();
            if identity == WashIdentity::Broad {
                continue;
            }
            carried += usize::from(w.carried_in.is_positive());
            next_year += usize::from(w.deferred_into_next_year.is_positive());
            held += usize::from(w.carried_into_open_basis.is_positive());
            prior += r.history.iter().map(|h| h.prior_lots_closed).sum::<usize>();
            long += r.pairs.iter().filter(|p| p.term == Term::Long).count();
        }
    }
    // The generator must reach every cross-year path.
    assert!(carried > 20, "{carried}");
    assert!(next_year > 20, "{next_year}");
    assert!(held > 5, "{held}");
    assert!(prior > 100, "{prior}");
    assert!(long > 10, "{long}");
    assert!(phantoms > 100, "{phantoms}");
}

/// Holdings evidence: a positions capture on `as_of` holding `equities`
/// (symbol, quantity), with option positions when `options` is given.
fn held(as_of: &str, equities: &[(&str, &str)], options: Option<&[(&str, &str)]>) -> Holdings {
    let map = |rows: &[(&str, &str)]| {
        rows.iter()
            .map(|(s, q)| (s.to_string(), parse_qty(q).unwrap()))
            .collect()
    };
    Holdings::Snapshot(HeldBook {
        as_of: as_of.into(),
        equities: map(equities),
        options: options.map(map).ok_or(UnverifiedReason::NoOptionFeed {
            as_of: as_of.into(),
        }),
        unknown: Default::default(),
        accounts: Default::default(),
        tagged: false,
        default_accounts: Default::default(),
    })
}

/// The defect the reconciliation exists for: an earlier year's feed nets +10
/// shares of one symbol (they left by an assignment the order feed does not
/// record), the year's own buy and sell net to zero, and the positions
/// capture holds none. Another symbol's carried lot is really held.
fn phantom_book(holdings: Holdings) -> ProviderTrades {
    let earlier = vec![
        trade("2025-03-03", "XYZ", "10", "-1000.00", Effect::Infer),
        trade("2025-05-01", "QQQ", "4", "-400.00", Effect::Infer),
    ];
    let year = vec![
        trade("2026-02-02", "XYZ", "5", "-600.00", Effect::Infer),
        trade("2026-04-01", "XYZ", "-5", "700.00", Effect::Infer),
    ];
    let mut pt = year_of(2026, earlier, year, vec![], 2024);
    hist(&mut pt).holdings = holdings;
    pt
}

/// The 10 carried shares the capture rules out are closed at the boundary
/// as an unknown disposition, so the year's sale matches the year's own buy
/// (short-term, no long-term) and nothing phantom is left open.
#[test]
fn carried_lots_the_holdings_rule_out_are_closed_at_the_boundary() {
    let book = || phantom_book(held("2026-06-01", &[("QQQ", "4")], None));
    let r = compute(&[book()], "2026-12-31");
    assert_eq!(r.short_term, amt("100.00"), "the year's own round trip");
    assert_eq!(r.long_term, Amount::ZERO, "no sale matches a phantom lot");
    assert_eq!(r.pairs.len(), 1);
    assert_eq!(r.pairs[0].opened, "2026-02-02");
    // The held lot stays open; the year's buy is consumed.
    assert_eq!(r.open_lots.len(), 1);
    assert_eq!(r.open_lots[0].symbol, "QQQ");
    assert_eq!(r.open_cost_basis, amt("400.00"));
    assert_eq!(
        r.phantom_lots,
        vec![PhantomLot {
            provider: "schw".into(),
            symbol: "XYZ".into(),
            short: false,
            opened: "2025-03-03".into(),
            quantity: 10_000_000,
            basis: amt("1000.00"),
            expires: None,
            class: PhantomClass::Unrecorded,
            feed_gap_years: Vec::new(),
        }]
    );
    let h = &r.history[0];
    assert_eq!(h.holdings_as_of.as_deref(), Some("2026-06-01"));
    assert_eq!(
        h.phantom,
        PhantomTotals {
            symbols: 1,
            quantity: 10_000_000,
            basis: amt("1000.00"),
        }
    );
    assert_eq!(h.prior_lots_closed, 0);
    let msg = warning(&r, "realized_phantom_lots").expect("named");
    assert!(
        msg.contains(
            "schw: 1 lot(s) in 1 symbol(s), 10 share(s) or contract(s), $1000.00 of cost on \
             long lots (positions capture of 2026-06-01)"
        ) && msg.contains("By symbol, largest basis first: XYZ: 10 long, $1000.00 of cost, 1 lot(s) opened 2025-03-03.")
            && msg.contains("1 long lot(s) in 1 symbol(s), $1000.00 of cost, are shares")
            && msg.contains("a transfer out, a corporate action, or an exercise or assignment")
            && msg.contains("UNKNOWN DISPOSITION")
            && msg.contains("no captured row records these dispositions")
            && msg.contains("Find each one in the broker's records"),
        "{msg}"
    );
    assert!(!msg.contains("short lot(s)"), "{msg}");
    assert!(warning(&r, "realized_phantom_lots_expired").is_none());
    assert!(warning(&r, "realized_carried_lots_unverified").is_none());
    // The Form 8949 rows reconcile with the engine to the cent.
    let rows = crate::export::rows::build(&[book()], "2026-12-31");
    assert!(rows.agrees(), "{}", rows.reconciliation());
    assert_eq!(rows.rows.len(), 1);
    assert_eq!(rows.rows_gain, amt("100.00"));
}

/// A carried lot the capture shows held is real: the year's sale still
/// closes it first (FIFO), long-term.
#[test]
fn a_carried_lot_the_capture_holds_still_yields_long_term() {
    let r = compute(
        &[phantom_book(held(
            "2026-06-01",
            &[("XYZ", "10"), ("QQQ", "4")],
            None,
        ))],
        "2026-12-31",
    );
    assert_eq!(r.long_term, amt("200.00"), "700 less 5/10 of 1000");
    assert_eq!(r.short_term, Amount::ZERO);
    assert!(r.phantom_lots.is_empty());
    assert_eq!(r.history[0].prior_lots_closed, 1);
    assert!(warning(&r, "realized_phantom_lots").is_none());
    assert!(warning(&r, "realized_carried_lots_unverified").is_none());
}

/// Part of a carried position is real: only the excess is closed, oldest
/// first, and the rest still sells long-term.
#[test]
fn only_the_excess_over_the_held_quantity_is_phantom() {
    let earlier = vec![
        trade("2025-01-06", "XYZ", "6", "-600.00", Effect::Infer),
        trade("2025-02-03", "XYZ", "4", "-480.00", Effect::Infer),
    ];
    let year = vec![trade("2026-05-01", "XYZ", "-4", "600.00", Effect::Infer)];
    let mut pt = year_of(2026, earlier, year, vec![], 2024);
    // Held 0 after selling 4 on May 1: 4 were carried, not 10.
    hist(&mut pt).holdings = held("2026-07-01", &[], None);
    let r = compute(&[pt], "2026-12-31");
    assert_eq!(r.phantom_lots.len(), 1);
    assert_eq!(r.phantom_lots[0].quantity, 6_000_000);
    assert_eq!(r.phantom_lots[0].opened, "2025-01-06");
    assert_eq!(
        r.long_term,
        amt("120.00"),
        "600 less the 2025-02-03 lot's 480"
    );
    assert!(r.open_lots.is_empty());
}

/// With no positions capture the carried lots are used as they are (the
/// figure is what it was before the reconciliation) and named unverified.
#[test]
fn without_holdings_evidence_the_carried_lots_are_kept_and_named() {
    let r = compute(
        &[phantom_book(Holdings::Unverified(
            UnverifiedReason::NoCapture,
        ))],
        "2026-12-31",
    );
    assert_eq!(r.long_term, amt("200.00"));
    assert_eq!(r.short_term, Amount::ZERO);
    assert!(r.phantom_lots.is_empty());
    assert_eq!(r.open_lots.len(), 3, "XYZ's rest, the year's buy, QQQ");
    let msg = warning(&r, "realized_carried_lots_unverified").expect("named");
    assert!(
        msg.contains("schw: 2 carried symbol(s) — no positions capture"),
        "{msg}"
    );
    assert!(warning(&r, "realized_phantom_lots").is_none());
}

/// A phantom lot is no replacement: an earlier year's loss whose only
/// replacement is a lot the capture rules out finds no shares to defer
/// into, so no basis rides shares that are gone.
#[test]
fn a_phantom_lot_is_not_a_wash_replacement() {
    let earlier = vec![
        trade("2025-11-03", "XYZ", "10", "-1000.00", Effect::Infer),
        trade("2025-11-20", "XYZ", "-10", "800.00", Effect::Infer),
        trade("2025-11-28", "XYZ", "10", "-900.00", Effect::Infer),
    ];
    let mut pt = year_of(2026, earlier.clone(), vec![], vec![], 2024);
    hist(&mut pt).holdings = held("2026-03-02", &[], None);
    let r = compute(&[pt], "2026-12-31");
    assert_eq!(r.wash_sales.carried_into_open_basis, Amount::ZERO);
    assert_eq!(r.phantom_lots.len(), 1);
    assert_eq!(r.phantom_lots[0].basis, amt("900.00"));
    assert!(r.open_lots.is_empty());
    assert_eq!(r.open_cost_basis, Amount::ZERO);
    // Held, the same lot carries the deferral.
    let mut pt = year_of(2026, earlier, vec![], vec![], 2024);
    hist(&mut pt).holdings = held("2026-03-02", &[("XYZ", "10")], None);
    let r = compute(&[pt], "2026-12-31");
    assert_eq!(r.wash_sales.carried_into_open_basis, amt("200.00"));
    assert_eq!(r.open_cost_basis, amt("1100.00"));
}

/// Option lots are reconciled only where the capture carries option
/// positions; otherwise they stay and are named unverified.
#[test]
fn option_lots_are_reconciled_only_against_an_option_feed() {
    let contract = "UND 2026-09-18 call 50.00";
    let book = |holdings| {
        let earlier = vec![option_trade(
            "2025-10-01",
            contract,
            "2",
            "-300.00",
            Effect::Opening,
            "2026-09-18",
        )];
        let mut pt = year_of(2026, earlier, vec![], vec![], 2024);
        hist(&mut pt).holdings = holdings;
        pt
    };
    let r = compute(&[book(held("2026-02-02", &[], None))], "2026-06-30");
    assert!(r.phantom_lots.is_empty());
    assert_eq!(r.open_lots.len(), 1);
    let msg = warning(&r, "realized_carried_lots_unverified").expect("named");
    assert!(msg.contains("no option positions"), "{msg}");
    let r = compute(&[book(held("2026-02-02", &[], Some(&[])))], "2026-06-30");
    assert_eq!(r.phantom_lots.len(), 1);
    assert_eq!(r.phantom_lots[0].basis, amt("300.00"));
    assert!(r.open_lots.is_empty());
    let r = compute(
        &[book(held("2026-02-02", &[], Some(&[(contract, "2")])))],
        "2026-06-30",
    );
    assert!(r.phantom_lots.is_empty());
    assert!(warning(&r, "realized_carried_lots_unverified").is_none());
}

/// A carried lot gone by the year start is classed by its expiry against
/// the year: before it, during it (both ends included), after it, or none.
/// Only the expired-before class asks nothing.
#[test]
fn a_phantom_lot_is_classed_by_its_expiry_against_the_year() {
    use PhantomClass::{ExpiredBefore, ExpiresInYear, Unrecorded};
    for (expires, class) in [
        (Some("2025-12-31"), ExpiredBefore),
        (Some("2026-01-01"), ExpiresInYear),
        (Some("2026-12-31"), ExpiresInYear),
        (Some("2027-01-01"), Unrecorded),
        (Some(""), Unrecorded),
        (None, Unrecorded),
    ] {
        assert_eq!(PhantomClass::of(expires, 2026), class, "{expires:?}");
    }
    assert!(!ExpiredBefore.asks());
    assert!(ExpiresInYear.asks() && Unrecorded.asks());
}

/// (a) A call written in 2025 that expired in 2025 with no closing or
/// event row is listed as expired before the year, information only: it
/// asks nothing, moves no figure, is not closed (no phantom totals, the
/// replay keeps it as it was), and needs no holdings evidence to be gone.
/// The shares the capture holds are no phantom and still sell long-term.
#[test]
fn a_prior_year_expired_option_is_listed_as_information_only() {
    let call = "XYZ 2025-06-20 call 50.00";
    let book = |holdings| {
        let earlier = vec![
            trade("2025-03-03", "XYZ", "100", "-4000.00", Effect::Infer),
            option_trade(
                "2025-03-04",
                call,
                "-1",
                "200.00",
                Effect::Opening,
                "2025-06-20",
            ),
        ];
        let year = vec![trade("2026-05-01", "XYZ", "-100", "4500.00", Effect::Infer)];
        let mut pt = year_of(2026, earlier, year, vec![], 2024);
        hist(&mut pt).holdings = holdings;
        pt
    };
    for holdings in [
        held("2026-03-02", &[("XYZ", "100")], Some(&[])),
        Holdings::Unverified(UnverifiedReason::NoCapture),
    ] {
        let r = compute(&[book(holdings)], "2026-12-31");
        assert_eq!(r.long_term, amt("500.00"), "the carried shares sell");
        assert_eq!(r.short_term, Amount::ZERO);
        assert_eq!(r.unresolved_option_lots, 0, "2025's to resolve");
        assert_eq!(
            r.phantom_lots,
            vec![PhantomLot {
                provider: "schw".into(),
                symbol: call.into(),
                short: true,
                opened: "2025-03-04".into(),
                quantity: 1_000_000,
                basis: amt("-200.00"),
                expires: Some("2025-06-20".into()),
                class: PhantomClass::ExpiredBefore,
                feed_gap_years: Vec::new(),
            }]
        );
        assert_eq!(r.history[0].phantom, PhantomTotals::default(), "not closed");
        assert!(warning(&r, "realized_phantom_lots").is_none(), "no ask");
        let msg = warning(&r, "realized_phantom_lots_expired").expect("information");
        assert!(
            msg.contains(
                "1 option lot(s) in 1 contract(s) carried in from earlier years' captures \
                 expired before 2026"
            ) && msg.contains(
                "XYZ 2025-06-20 call 50.00: 1 short, $200.00 of proceeds, 1 lot(s) opened \
                 2025-03-04"
            ) && msg.contains("no figure of 2026 moves"),
            "{msg}"
        );
    }
}

/// (b) Puts written in 2025 that expire in 2026, gone at the positions
/// capture with no expiration, exercise or assignment row: closed at the
/// boundary and asked about, and the warning says they can change this
/// year's figure, with their premium under the worthless-expiry reading.
#[test]
fn an_option_expiring_in_the_year_without_an_event_row_asks_about_the_year() {
    let put = "XYZ 2026-03-20 put 40.00";
    let earlier = vec![option_trade(
        "2025-11-03",
        put,
        "-2",
        "300.00",
        Effect::Opening,
        "2026-03-20",
    )];
    let mut pt = year_of(2026, earlier, vec![], vec![], 2024);
    hist(&mut pt).holdings = held("2026-06-01", &[], Some(&[]));
    let r = compute(&[pt], "2026-12-31");
    assert_eq!(r.phantom_lots.len(), 1, "{:?}", r.phantom_lots);
    let lot = &r.phantom_lots[0];
    assert_eq!(
        (lot.class, lot.short, lot.basis),
        (PhantomClass::ExpiresInYear, true, amt("-300.00"))
    );
    assert_eq!(r.unresolved_option_lots, 0, "closed at the boundary");
    assert_eq!(r.short_term, Amount::ZERO);
    let msg = warning(&r, "realized_phantom_lots").expect("asked");
    assert!(
        msg.contains("$300.00 of proceeds on short lots (positions capture of 2026-06-01)")
            && msg.contains(
                "1 option lot(s) in 1 contract(s) expire during 2026 with no expiration, \
                 exercise or assignment row"
            )
            && msg.contains("CAN change the figure")
            && msg.contains("they would realize $300.00"),
        "{msg}"
    );
    assert!(!msg.contains("lot(s) in 1 symbol(s), $"), "{msg}");
    assert!(warning(&r, "realized_phantom_lots_expired").is_none());
}

/// (c) A sale with no lot before it opens a short in the replay: the
/// shares arrived by a route the order feed does not record, or before the
/// history starts. The capture holds no short, so it is phantom, named
/// apart from the long lots by its proceeds; the larger basis is named
/// first.
#[test]
fn a_phantom_short_is_named_by_its_proceeds_apart_from_the_longs() {
    let earlier = vec![
        trade("2025-02-03", "ABC", "-5", "500.00", Effect::Infer),
        trade("2025-03-03", "XYZ", "10", "-1000.00", Effect::Infer),
    ];
    let mut pt = year_of(2026, earlier, vec![], vec![], 2024);
    hist(&mut pt).holdings = held("2026-06-01", &[], None);
    let r = compute(&[pt], "2026-12-31");
    let classes: Vec<(&str, bool, PhantomClass)> = r
        .phantom_lots
        .iter()
        .map(|l| (l.symbol.as_str(), l.short, l.class))
        .collect();
    assert_eq!(
        classes,
        [
            ("ABC", true, PhantomClass::Unrecorded),
            ("XYZ", false, PhantomClass::Unrecorded)
        ]
    );
    let msg = warning(&r, "realized_phantom_lots").expect("asked");
    assert!(
        msg.contains(
            "schw: 2 lot(s) in 2 symbol(s), 15 share(s) or contract(s), $1000.00 of cost on \
             long lots and $500.00 of proceeds on short lots"
        ) && msg.contains(
            "By symbol, largest basis first: XYZ: 10 long, $1000.00 of cost, 1 lot(s) opened \
             2025-03-03; ABC: 5 short, $500.00 of proceeds, 1 lot(s) opened 2025-02-03."
        ) && msg.contains(
            "1 short lot(s) in 1 symbol(s), $500.00 of proceeds, are sales the replay booked as \
             opening a short"
        ) && msg.contains("before the lot history starts"),
        "{msg}"
    );
}

/// A covered call written in 2025 and assigned at its 2025 expiry, in a
/// capture with no event feed: the call is listed as expired before the
/// year, the called-away shares are phantom, and the warning names the
/// call as their likeliest route. The years whose capture predates a feed
/// are named with the re-pull that fills them: only those the lot spans,
/// and the year itself only when the positions capture sits inside it.
#[test]
fn feed_gaps_and_expired_contracts_point_at_the_route() {
    let call = "XYZ 2025-06-20 call 50.00";
    let gaps = |years: &[u16]| -> Vec<FeedGap> {
        years
            .iter()
            .map(|&year| FeedGap {
                year,
                feeds: vec![
                    "acats-transfer-list/v1".into(),
                    "option-event-list/v1".into(),
                ],
            })
            .collect()
    };
    let book = |holdings, feed_gaps| {
        let earlier = vec![
            trade("2025-03-03", "XYZ", "100", "-4000.00", Effect::Infer),
            option_trade(
                "2025-03-04",
                call,
                "-1",
                "200.00",
                Effect::Opening,
                "2025-06-20",
            ),
        ];
        let mut pt = year_of(2026, earlier, vec![], vec![], 2023);
        hist(&mut pt).holdings = holdings;
        hist(&mut pt).feed_gaps = feed_gaps;
        pt
    };
    // No feed gaps: nothing captured records the route.
    let r = compute(
        &[book(held("2026-06-01", &[], Some(&[])), vec![])],
        "2026-12-31",
    );
    let msg = warning(&r, "realized_phantom_lots").expect("asked");
    assert!(
        msg.contains(
            "The same book holds option contracts that expired before 2026 with no event row \
             (`realized_phantom_lots_expired`) on 1 of these symbol(s): XYZ."
        ) && msg.contains("no captured row records these dispositions"),
        "{msg}"
    );
    assert!(warning(&r, "realized_phantom_lots_expired").is_some());

    // The 2024 capture predates the feeds too, but the lots opened in 2025.
    let r = compute(
        &[book(
            held("2026-06-01", &[], Some(&[])),
            gaps(&[2024, 2025, 2026]),
        )],
        "2026-12-31",
    );
    let years: Vec<(PhantomClass, Vec<u16>)> = r
        .phantom_lots
        .iter()
        .map(|l| (l.class, l.feed_gap_years.clone()))
        .collect();
    assert_eq!(
        years,
        [
            (PhantomClass::ExpiredBefore, vec![2025]),
            (PhantomClass::Unrecorded, vec![2025, 2026])
        ]
    );
    assert_eq!(r.history[0].feed_gaps, gaps(&[2024, 2025, 2026]));
    let msg = warning(&r, "realized_phantom_lots").expect("asked");
    assert!(
        msg.contains(
            "the `schw` trades capture(s) of 2025–2026 predate its acats-transfer-list/v1 and \
             option-event-list/v1 feed(s)"
        ) && msg.contains("`tax pull --year <year> --only trades --provider schw --force`")
            && msg.contains("Re-pull those years first"),
        "{msg}"
    );
    let expired = warning(&r, "realized_phantom_lots_expired").expect("information");
    assert!(
        expired.contains("the `schw` trades capture(s) of 2025 predate its"),
        "{expired}"
    );

    // A positions capture before the year bounds the lots at its start, so
    // the year's own capture is no route.
    let r = compute(
        &[book(
            held("2025-12-10", &[], Some(&[])),
            gaps(&[2025, 2026]),
        )],
        "2026-12-31",
    );
    let lot = r
        .phantom_lots
        .iter()
        .find(|l| l.class == PhantomClass::Unrecorded)
        .expect("the shares");
    assert_eq!(lot.feed_gap_years, [2025]);
}

/// The warning names the largest bases first and counts the rest.
#[test]
fn the_phantom_warning_names_the_largest_bases_and_counts_the_rest() {
    let earlier: Vec<Trade> = (1..=10)
        .map(|i| {
            trade(
                "2025-03-03",
                &format!("S{i:02}"),
                "1",
                &format!("-{}.00", i * 100),
                Effect::Infer,
            )
        })
        .collect();
    let mut pt = year_of(2026, earlier, vec![], vec![], 2024);
    hist(&mut pt).holdings = held("2026-06-01", &[], None);
    let r = compute(&[pt], "2026-12-31");
    assert_eq!(r.phantom_lots.len(), 10);
    let msg = warning(&r, "realized_phantom_lots").expect("asked");
    let named = msg
        .split("largest basis first: ")
        .nth(1)
        .and_then(|rest| rest.split(". ").next())
        .expect("the symbols");
    let symbols: Vec<&str> = named
        .split("; ")
        .map(|g| g.split(':').next().unwrap_or(""))
        .collect();
    assert_eq!(
        symbols,
        [
            "S10",
            "S09",
            "S08",
            "S07",
            "S06",
            "S05",
            "S04",
            "S03",
            "and 2 more (`phantom_lots.by_symbol`)"
        ],
        "{msg}"
    );
}

/// The flat-account cash check: a provider that carries no lot into the
/// year and holds none at the clock has realized exactly its trades' net
/// cash. A covered round trip and a written call bought back agree, so
/// the check is silent; a written call that expired with no event visible
/// leaves its premium unresolved, so cash and realized part by it and the
/// check names the gap and the unresolved count.
#[test]
fn a_flat_account_realizes_its_net_trading_cash() {
    let call = "UND 2026-05-15 call 20.00";
    let year = |closed: bool| {
        let mut trades = vec![
            trade("2026-02-02", "XYZ", "10", "-1000.00", Effect::Infer),
            trade("2026-03-02", "XYZ", "-10", "1100.00", Effect::Infer),
            option_trade(
                "2026-04-01",
                call,
                "-1",
                "150.00",
                Effect::Opening,
                "2026-05-15",
            ),
        ];
        if closed {
            trades.push(option_trade(
                "2026-05-01",
                call,
                "1",
                "-40.00",
                Effect::Closing,
                "2026-05-15",
            ));
        }
        year_of(2026, vec![], trades, vec![], 2025)
    };
    let r = compute(&[year(true)], "2026-12-31");
    let check = r.history[0].cash_check.expect("flat at both ends");
    assert_eq!(
        (check.realized, check.net_cash),
        (amt("210.00"), amt("210.00"))
    );
    assert!(!check.fires());
    assert!(warning(&r, "realized_cash_check").is_none());

    let r = compute(&[year(false)], "2026-12-31");
    let check = r.history[0].cash_check.expect("flat at both ends");
    assert_eq!(check.difference(), amt("-150.00"));
    assert_eq!((check.unresolved_lots, check.unmatched_closes), (1, 0));
    let msg = warning(&r, "realized_cash_check").expect("the gap is named");
    assert!(
        msg.contains("schw: realized $100.00 against net trading cash $250.00, a difference of $-150.00, with 1 unresolved option position(s) and 0 unmatched close(s)"),
        "{msg}"
    );
    assert!(msg.contains("more than $50.00"), "{msg}");
}

/// The cash check on an account holding lots at either end: a sold
/// carried-in lot adds its basis to the expected figure's draw, and a lot
/// the year opened and still holds keeps its cash out of it. Each case,
/// and both together, ties to the cent and stays silent; a carried lot that
/// expired before the year began is no holding, so that account stays flat.
/// With no history read there is no check.
#[test]
fn the_cash_check_counts_carried_and_open_lots() {
    let round_trip = || {
        vec![
            trade("2026-02-02", "XYZ", "10", "-1000.00", Effect::Infer),
            trade("2026-03-02", "XYZ", "-10", "1100.00", Effect::Infer),
        ]
    };
    let carried = || vec![trade("2025-03-03", "OLD", "5", "-500.00", Effect::Infer)];
    let sold_carried = || trade("2026-04-01", "OLD", "-5", "650.00", Effect::Infer);
    let still_open = || trade("2026-06-01", "NEW", "2", "-300.00", Effect::Infer);
    let check_of = |earlier: Vec<Trade>, trades: Vec<Trade>| {
        let r = compute(
            &[year_of(2026, earlier, trades, vec![], 2024)],
            "2026-12-31",
        );
        assert!(
            warning(&r, "realized_cash_check").is_none(),
            "{:?}",
            r.warnings
        );
        r.history[0].cash_check.expect("history read")
    };

    // A carried lot sold this year: $250.00 realized on $750.00 of cash.
    let mut trades = round_trip();
    trades.push(sold_carried());
    let check = check_of(carried(), trades);
    assert!(!check.flat);
    assert_eq!(
        (check.realized, check.net_cash, check.carried, check.held),
        (amt("250.00"), amt("750.00"), amt("-500.00"), Amount::ZERO)
    );
    assert_eq!(check.expected(), amt("250.00"));
    assert_eq!(check.difference(), Amount::ZERO);

    // A lot the year opened and still holds: its $300.00 is in the cash.
    let mut trades = round_trip();
    trades.push(still_open());
    let check = check_of(vec![], trades);
    assert!(!check.flat);
    assert_eq!(
        (check.realized, check.net_cash, check.carried, check.held),
        (amt("100.00"), amt("-200.00"), Amount::ZERO, amt("-300.00"))
    );
    assert_eq!(check.difference(), Amount::ZERO);

    // Both, with a carried lot partly sold: what it still holds stays
    // carried, not drawn.
    let mut earlier = carried();
    earlier.push(trade("2025-05-05", "KEPT", "4", "-400.00", Effect::Infer));
    let mut trades = round_trip();
    trades.push(sold_carried());
    trades.push(still_open());
    trades.push(trade("2026-07-01", "KEPT", "-1", "130.00", Effect::Infer));
    let check = check_of(earlier, trades);
    assert_eq!(
        (check.realized, check.net_cash, check.carried, check.held),
        (amt("280.00"), amt("580.00"), amt("-600.00"), amt("-300.00"))
    );
    assert_eq!(check.expected(), amt("280.00"));

    // A contract that expired in an earlier year is no holding.
    let lapsed = vec![option_trade(
        "2025-03-03",
        "OLD 2025-04-17 call 10.00",
        "1",
        "-80.00",
        Effect::Opening,
        "2025-04-17",
    )];
    let check = check_of(lapsed, round_trip());
    assert!(check.flat);
    assert_eq!(check.carried, Amount::ZERO);

    // No history read.
    let r = compute(&[super::tests::of(round_trip())], "2026-12-31");
    assert!(r.history[0].cash_check.is_none());
}

/// Within the tolerance a gap is silent, on a flat account and on one that
/// holds lots: a $50.00 written call left unresolved parts realized from
/// expected by exactly $50.00.
#[test]
fn a_cash_gap_within_fifty_dollars_is_silent() {
    let unresolved = || {
        option_trade(
            "2026-04-01",
            "UND 2026-05-15 call 20.00",
            "-1",
            "50.00",
            Effect::Opening,
            "2026-05-15",
        )
    };
    for held in [false, true] {
        let mut trades = vec![
            trade("2026-02-02", "XYZ", "10", "-1000.00", Effect::Infer),
            trade("2026-03-02", "XYZ", "-10", "1100.00", Effect::Infer),
            unresolved(),
        ];
        if held {
            trades.push(trade("2026-06-01", "NEW", "2", "-300.00", Effect::Infer));
        }
        let r = compute(&[year_of(2026, vec![], trades, vec![], 2025)], "2026-12-31");
        let check = r.history[0].cash_check.expect("history read");
        assert_eq!(check.flat, !held);
        assert_eq!(check.difference(), amt("-50.00"));
        assert!(warning(&r, "realized_cash_check").is_none());
    }
}

/// On an account that is not flat the warning names every term: realized,
/// the expected figure, net trading cash, the carried basis closed, the
/// cash still held, the difference, and the unresolved and unmatched cash.
/// A sale with no lot behind it is $400.00 of cash the year realized none
/// of.
#[test]
fn the_general_cash_check_names_each_component() {
    let earlier = vec![trade("2025-03-03", "OLD", "5", "-500.00", Effect::Infer)];
    let trades = vec![
        trade("2026-04-01", "OLD", "-5", "650.00", Effect::Infer),
        trade("2026-06-01", "NEW", "2", "-300.00", Effect::Infer),
        trade("2026-07-01", "GONE", "-4", "400.00", Effect::Closing),
    ];
    let r = compute(
        &[year_of(2026, earlier, trades, vec![], 2024)],
        "2026-12-31",
    );
    let check = r.history[0].cash_check.expect("history read");
    assert_eq!(check.difference(), amt("-400.00"));
    assert_eq!(
        (check.unmatched_closes, check.unmatched_cash),
        (1, amt("400.00"))
    );
    let msg = warning(&r, "realized_cash_check").expect("the gap is named");
    assert!(
        msg.contains(
            "schw: realized $150.00 against an expected $550.00 (net trading cash $750.00, \
             less the basis of carried-in lots the year closed $500.00, plus the cash in lots \
             the year opened and still holds $300.00), a difference of $-400.00, with 0 \
             unresolved option position(s) holding $0.00 and 1 unmatched close(s) carrying \
             $400.00"
        ),
        "{msg}"
    );
    assert!(msg.starts_with("an account's realized P/L"), "{msg}");
    assert!(msg.contains("more than $50.00"), "{msg}");
}

/// The cash check's arithmetic on its own: an exercise's share-leg cash
/// counts with the trade it rides, and only the year's sales count as
/// realized — an earlier year's replayed pair and an exercise's transfer
/// slice are no sale of the year.
#[test]
fn trading_cash_counts_share_legs_and_only_the_years_sales() {
    let mut exercise = option_trade(
        "2026-05-15",
        "UND 2026-05-15 call 20.00",
        "-1",
        "0.00",
        Effect::Closing,
        "2026-05-15",
    );
    exercise.delivery = Some(Delivery {
        symbol: "UND".into(),
        quantity: parse_qty("100").unwrap(),
        net_amount: amt("-2000.00"),
    });
    let trades = vec![
        trade("2026-02-02", "XYZ", "10", "-1000.00", Effect::Infer),
        trade("2026-03-02", "XYZ", "-10", "1100.00", Effect::Infer),
        exercise,
    ];
    let pair = |span: Span, transfer: bool, open: &str, close: &str| Pair {
        provider: "schw".into(),
        symbol: "XYZ".into(),
        opened: "2026-02-02".into(),
        closed: "2026-03-02".into(),
        quantity: parse_qty("10").unwrap(),
        open_cash: amt(open),
        close_cash: amt(close),
        short_sale: false,
        term: Term::Unknown,
        section_1256: None,
        wash_disallowed: Amount::ZERO,
        wash_basis: Amount::ZERO,
        wash_tacked_days: 0,
        span,
        transfer,
        restated: None,
    };
    let pairs = vec![
        pair(Span::Year, false, "-1000.00", "1100.00"),
        pair(Span::Earlier, false, "-500.00", "900.00"),
        pair(Span::Year, true, "-80.00", "80.00"),
    ];
    let (realized, net_cash) = trading_cash(&trades, &pairs);
    assert_eq!(realized, amt("100.00"));
    assert_eq!(net_cash, amt("-1900.00"), "the share leg's cash counts");
}

/// The identity on its own terms: the lots' cash at either end turns the
/// trading figures into the expected one, and the account is flat only
/// with nothing live carried in and nothing open at the clock.
#[test]
fn lot_cash_turns_trading_cash_into_the_expected_figure() {
    let check = LotCash::default().check(amt("100.00"), amt("100.00"), 0, Amount::ZERO);
    assert!(check.flat);
    assert_eq!(check.difference(), Amount::ZERO);

    let lots = LotCash {
        carried_live: true,
        carried_in: amt("-900.00"),
        open_lots: 2,
        carried_open: amt("-300.00"),
        held: amt("-300.00"),
        unresolved_lots: 1,
        unresolved_cash: amt("-80.00"),
        ..LotCash::default()
    };
    let check = lots.check(amt("200.00"), amt("580.00"), 1, amt("40.00"));
    assert!(!check.flat);
    assert_eq!(
        (check.carried, check.held),
        (amt("-600.00"), amt("-300.00"))
    );
    assert_eq!(check.expected(), amt("280.00"));
    assert_eq!(check.difference(), amt("-80.00"));
    assert_eq!(
        (
            check.unresolved_lots,
            check.unresolved_cash,
            check.unmatched_closes,
            check.unmatched_cash
        ),
        (1, amt("-80.00"), 1, amt("40.00"))
    );
    assert!(check.fires());
}
