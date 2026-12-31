use super::*;
use crate::estimate::realized::{parse_qty, CashSigning, Effect, Trade};

pub(crate) fn amt(s: &str) -> Amount {
    Amount::parse(s).unwrap()
}

pub(crate) fn trade(date: &str, symbol: &str, qty: &str, net: &str, effect: Effect) -> Trade {
    Trade {
        date: date.into(),
        time: None,
        symbol: symbol.into(),
        quantity: parse_qty(qty).unwrap(),
        net_amount: amt(net),
        effect,
        valid: true,
        expires: None,
        signing: CashSigning::Raw,
        delivery: None,
        account: None,
        transfer: None,
        split: None,
        restated: None,
        lot: None,
    }
}

pub(crate) fn of(provider: &str, trades: Vec<Trade>) -> ProviderTrades {
    ProviderTrades {
        provider: provider.into(),
        trades,
        ..ProviderTrades::default()
    }
}

pub(crate) const EOY: &str = "2026-12-31";

/// The golden book: every row shape the export writes, all dummy
/// figures, hand-computed below.
///
/// - XYZ: buy 10 for 1000.00, sell 10 for 1250.00 → +250.00.
/// - ABC: buy 10 for 1000.00, sell 4 for 480.00 → basis 400.00, +80.00;
///   6 stay open.
/// - LMN: two lots (5 for 500.00 on 04-01, 5 for 550.00 on 04-02), one
///   sale of 10 for 1100.00 on 04-10 → two rows, 550.00 each:
///   +50.00 and 0.00.
/// - DEF: buy 10 for 1000.00 on 06-01, sell 10 for 900.00 on 06-10
///   (−100.00), buy 10 again for 950.00 on 06-20 (the replacement),
///   sell those 10 for 1000.00 on 07-15. The 100.00 loss is disallowed
///   (W) and moves into the replacement's basis: 950.00 + 100.00 =
///   1050.00, so the second sale shows −50.00. Net −50.00, the same as
///   the plain cash flows.
/// - SPY OPT: write 1 contract for 300.00 on 08-03, buy it back for
///   120.00 on 08-17 → a short sale, +180.00, both dates 08-17.
/// - OLD: a close with no opening in the year → no row.
///
/// Σ = 250 + 80 + 50 + 0 − 50 + 180 = 510.00 = the engine's short_term.
pub(crate) fn golden_book() -> Book {
    let schw = of(
        "schw",
        vec![
            trade("2026-02-02", "OLD", "-5", "700.00", Effect::Closing),
            trade("2026-03-02", "XYZ", "10", "-1000.00", Effect::Opening),
            trade("2026-03-09", "XYZ", "-10", "1250.00", Effect::Closing),
            trade("2026-04-01", "LMN", "5", "-500.00", Effect::Opening),
            trade("2026-04-02", "LMN", "5", "-550.00", Effect::Opening),
            trade("2026-04-10", "LMN", "-10", "1100.00", Effect::Closing),
            trade("2026-05-01", "ABC", "10", "-1000.00", Effect::Opening),
            trade("2026-05-03", "ABC", "-4", "480.00", Effect::Closing),
            trade(
                "2026-08-03",
                "SPY   261218C00500000",
                "-1",
                "300.00",
                Effect::Opening,
            ),
            trade(
                "2026-08-17",
                "SPY   261218C00500000",
                "1",
                "-120.00",
                Effect::Closing,
            ),
        ],
    );
    let rhd = of(
        "rhd",
        vec![
            trade("2026-06-01", "DEF", "10", "-1000.00", Effect::Infer),
            trade("2026-06-10", "DEF", "-10", "900.00", Effect::Infer),
            trade("2026-06-20", "DEF", "10", "-950.00", Effect::Infer),
            trade("2026-07-15", "DEF", "-10", "1000.00", Effect::Infer),
        ],
    );
    build(&[rhd, schw], EOY)
}

#[test]
fn golden_rows_reconcile_with_the_engine() {
    let book = golden_book();
    assert!(book.warnings.is_empty(), "{:?}", book.warnings);
    assert!(book.agrees());
    assert_eq!(book.rows_gain, amt("510.00"));
    assert_eq!(book.realized.short_term, amt("510.00"));
    assert_eq!(book.deferred_into_open_basis, Amount::ZERO);
    assert_eq!(book.rows.len(), 7, "OLD has no row");
    let def: Vec<_> = book.rows.iter().filter(|r| r.symbol == "DEF").collect();
    assert_eq!(def[0].wash_disallowed, amt("100.00"));
    assert_eq!(def[0].gain(), Amount::ZERO);
    assert_eq!(def[1].basis, amt("1050.00"));
    assert_eq!(def[1].gain(), amt("-50.00"));
    let spy = book.rows.iter().find(|r| r.short_sale).unwrap();
    assert_eq!(
        (spy.acquired.as_str(), spy.sold.as_str()),
        ("2026-08-17", "2026-08-17")
    );
    assert_eq!((spy.proceeds, spy.basis), (amt("300.00"), amt("120.00")));
}

/// A date-only feed listing same-day closes before their openings
/// still writes one row per round trip, and the rows reconcile with the
/// engine to the cent: proceeds 1300.00 + 100.00, basis 1000.00 +
/// 40.00 (the bought-back call), gain 300.00 + 60.00.
#[test]
fn same_day_closes_listed_first_reconcile_to_the_cent() {
    let book = build(
        &[of(
            "schw",
            vec![
                trade("2026-04-01", "XYZ", "-10", "1300.00", Effect::Closing),
                trade("2026-04-01", "XYZ", "10", "-1000.00", Effect::Opening),
                trade(
                    "2026-04-01",
                    "SPY   261218C00500000",
                    "1",
                    "-40.00",
                    Effect::Closing,
                ),
                trade(
                    "2026-04-01",
                    "SPY   261218C00500000",
                    "-1",
                    "100.00",
                    Effect::Opening,
                ),
            ],
        )],
        EOY,
    );
    assert!(book.agrees(), "{}", book.reconciliation());
    assert_eq!(book.rows.len(), 2);
    assert_eq!(book.rows_gain, amt("360.00"));
    assert_eq!(book.realized.short_term, amt("360.00"));
    assert_eq!(book.realized.unmatched_closes, 0);
    assert!(book.realized.open_lots.is_empty());
    let t = totals(&book.rows, Basis::Reported);
    assert_eq!(
        (t[0].proceeds, t[0].basis),
        (amt("1400.00"), amt("1040.00"))
    );
}

#[test]
fn totals_sum_per_box() {
    let book = golden_book();
    let t = totals(&book.rows, Basis::Reported);
    assert_eq!(t.len(), 1);
    assert_eq!(t[0].letter, 'A');
    assert_eq!(t[0].rows, 7);
    assert_eq!(t[0].proceeds, amt("5030.00"));
    assert_eq!(t[0].basis, amt("4620.00"));
    assert_eq!(t[0].adjustments, amt("100.00"));
    assert_eq!(t[0].gain, amt("510.00"));
    let b = totals(&book.rows, Basis::NoForm);
    assert_eq!(b[0].letter, 'C');
}

#[test]
fn basis_picks_the_box() {
    assert_eq!(Basis::NotReported.letter(Term::Short), 'B');
    assert_eq!(Basis::NotReported.letter(Term::Long), 'E');
    assert_eq!(Basis::NoForm.letter(Term::Unknown), '?');
    assert_eq!(Basis::NotReported.name(), "not-reported");
}

/// A pair held more than a year: the row takes the engine's Long term
/// (box D), and the long-term part reconciles with the engine's
/// `long_term`, not only the total.
#[test]
fn a_long_term_pair_is_a_long_term_row() {
    let book = build(
        &[of(
            "schw",
            vec![
                trade("2025-03-02", "XYZ", "10", "-1000.00", Effect::Opening),
                trade("2026-03-09", "XYZ", "-10", "1250.00", Effect::Closing),
                trade("2026-03-02", "ABC", "10", "-1000.00", Effect::Opening),
                trade("2026-03-09", "ABC", "-10", "1100.00", Effect::Closing),
            ],
        )],
        EOY,
    );
    let xyz = book.rows.iter().find(|r| r.symbol == "XYZ").unwrap();
    assert_eq!(xyz.term, Term::Long);
    assert_eq!(book.rows_long_gain, amt("250.00"));
    assert_eq!(book.section_1256_long_gain, Amount::ZERO);
    assert_eq!(book.realized.long_term, amt("250.00"));
    assert_eq!(book.realized.short_term, amt("100.00"));
    assert!(book.agrees());
    assert_eq!(book.unfilable(), None);
    let letters: Vec<char> = totals(&book.rows, Basis::Reported)
        .iter()
        .map(|t| t.letter)
        .collect();
    assert_eq!(letters, ['A', 'D']);

    // The same total split differently between the terms is a divergence.
    let mut split = book.clone();
    split.rows_long_gain = Amount::ZERO;
    assert!(matches!(
        split.unfilable(),
        Some(Unfilable::EngineDivergence { .. })
    ));
}

/// A wash replacement's row (§ 1223(3)): column (b) is the tacked
/// date and the box follows it. The replacement bought 2025-09-15 takes
/// on 184 days, so it reads acquired 2025-03-15 and, sold 2026-03-16,
/// lands in box D with its W-carried basis; the washed sale stays in A.
#[test]
fn a_wash_replacement_row_carries_the_tacked_date_and_box() {
    let book = build(
        &[of(
            "schw",
            vec![
                trade("2025-03-01", "TCK", "10", "-1000.00", Effect::Opening),
                trade("2025-09-01", "TCK", "-10", "600.00", Effect::Closing),
                trade("2025-09-15", "TCK", "10", "-650.00", Effect::Opening),
                trade("2026-03-16", "TCK", "-10", "700.00", Effect::Closing),
            ],
        )],
        EOY,
    );
    let rows: Vec<(&str, &str, char, Amount, Amount)> = book
        .rows
        .iter()
        .map(|r| {
            (
                r.acquired.as_str(),
                r.sold.as_str(),
                Basis::Reported.letter(r.term),
                r.basis,
                r.gain(),
            )
        })
        .collect();
    assert_eq!(
        rows,
        vec![
            (
                "2025-03-01",
                "2025-09-01",
                'A',
                amt("1000.00"),
                Amount::ZERO
            ),
            (
                "2025-03-15",
                "2026-03-16",
                'D',
                amt("1050.00"),
                amt("-350.00")
            ),
        ]
    );
    assert_eq!(book.rows_long_gain, amt("-350.00"));
    assert!(book.agrees());
}

#[test]
fn a_divergent_or_undated_book_is_unfilable() {
    let mut book = golden_book();
    assert_eq!(book.unfilable(), None);
    book.rows_gain += Amount::from_cents(1);
    let divergence = book.unfilable().unwrap();
    assert!(matches!(
        divergence,
        Unfilable::EngineDivergence { rows, engine, .. }
            if rows == amt("510.01") && engine == amt("510.00")
    ));
    assert_eq!(divergence.code(), "export_engine_divergence");
    let mut book = golden_book();
    book.undated_rows = 2;
    assert_eq!(book.unfilable(), Some(Unfilable::UndatedRows(2)));
}

/// A replacement still OPEN at the end keeps the deferred loss out of
/// every row, exactly as the engine keeps it out of short_term's pairs
/// and adds it back.
#[test]
fn a_loss_washed_into_an_open_lot_is_carried() {
    let book = build(
        &[of(
            "schw",
            vec![
                trade("2026-06-01", "DEF", "10", "-1000.00", Effect::Opening),
                trade("2026-06-10", "DEF", "-10", "900.00", Effect::Closing),
                trade("2026-06-20", "DEF", "10", "-950.00", Effect::Opening),
            ],
        )],
        EOY,
    );
    assert_eq!(book.rows.len(), 1);
    assert_eq!(book.rows[0].wash_disallowed, amt("100.00"));
    assert_eq!(book.rows[0].gain(), Amount::ZERO);
    assert_eq!(book.deferred_into_open_basis, amt("100.00"));
    assert!(book.agrees());
    assert!(book.warnings.is_empty());
    let c = caveats(&book, Basis::Reported, &[]);
    let w = c
        .iter()
        .find(|w| w.code == "export_wash_carried")
        .expect("the open deferral is named");
    assert!(
        w.message.starts_with("$100.00 of the W adjustments")
            && w.message
                .contains("and $0.00 into shares bought in the next year"),
        "{}",
        w.message
    );
}

/// One provider's `year`, with the adjacent years' trades attached.
fn year_of(
    year: u16,
    earlier: Vec<Trade>,
    trades: Vec<Trade>,
    later: Vec<Trade>,
) -> ProviderTrades {
    use crate::estimate::realized::{
        GapCause, HistoryGap, Holdings, LotHistory, NextYear, UnverifiedReason,
    };
    ProviderTrades {
        history: Some(LotHistory {
            year,
            earlier,
            gap: HistoryGap {
                year: year - 2,
                cause: GapCause::Missing,
            },
            next_year: if later.is_empty() {
                NextYear::Missing
            } else {
                NextYear::Read
            },
            later,
            holdings: Holdings::Unverified(UnverifiedReason::NoCapture),
            feed_gaps: Vec::new(),
            earlier_wash_only: Vec::new(),
            later_wash_only: Vec::new(),
        }),
        ..of("schw", trades)
    }
}

fn december_loss() -> Vec<Trade> {
    vec![
        trade("2026-11-02", "DEC", "10", "-1000.00", Effect::Opening),
        trade("2026-12-20", "DEC", "-10", "600.00", Effect::Closing),
    ]
}

fn january_rebuy() -> Vec<Trade> {
    vec![
        trade("2027-01-05", "DEC", "10", "-620.00", Effect::Opening),
        trade("2027-01-12", "DEC", "-10", "640.00", Effect::Closing),
    ]
}

/// A December loss washed by a January buy: no row of this year takes it
/// back, and the caveat names the part carried into the next year.
#[test]
fn a_loss_washed_into_the_next_year_is_named_as_carried() {
    let book = build(
        &[year_of(2026, vec![], december_loss(), january_rebuy())],
        "2027-03-01",
    );
    assert_eq!(book.rows.len(), 1);
    assert_eq!(
        book.realized.wash_sales.deferred_into_next_year,
        amt("400.00")
    );
    assert!(book.agrees(), "{}", book.reconciliation());
    let c = caveats(&book, Basis::Reported, &[]);
    let w = c
        .iter()
        .find(|w| w.code == "export_wash_carried")
        .expect("the next-year deferral is named");
    assert!(
        w.message.starts_with("$0.00 of the W adjustments")
            && w.message
                .contains("and $400.00 into shares bought in the next year"),
        "{}",
        w.message
    );
}

/// The next year: its January lot's row carries the earlier year's
/// disallowed loss in its basis, and the caveat says so.
#[test]
fn an_earlier_years_wash_carried_into_a_row_is_named() {
    let book = build(
        &[year_of(2027, december_loss(), january_rebuy(), vec![])],
        "2027-12-31",
    );
    assert_eq!(book.rows.len(), 1);
    assert_eq!(book.rows[0].basis, amt("1020.00"));
    assert!(book.agrees(), "{}", book.reconciliation());
    let c = caveats(&book, Basis::Reported, &[]);
    let w = c
        .iter()
        .find(|w| w.code == "export_wash_carried_in")
        .expect("the carried-in loss is named");
    assert!(
        w.message.starts_with("$400.00 of the rows' basis"),
        "{}",
        w.message
    );
    assert!(!c.iter().any(|w| w.code == "export_wash_carried"));
}

/// A row that sold shares held through a return of capital is named, in
/// the shares it traded; a row sold before the payment is not.
#[test]
fn a_row_sold_across_a_return_of_capital_is_named() {
    let book = build(
        &[of(
            "fid",
            vec![
                trade("2026-01-05", "FND", "10", "-1000.00", Effect::Opening),
                trade("2026-02-01", "FND", "-4", "420.00", Effect::Closing),
                trade("2026-05-01", "FND", "-6", "650.00", Effect::Closing),
            ],
        )],
        EOY,
    );
    let paid = [Payment {
        provider: "fid".into(),
        symbol: "FND".into(),
        amount: amt("30.00"),
        dates: vec!["2026-03-15".into()],
    }];
    let c = caveats(&book, Basis::Reported, &paid);
    let w = c
        .iter()
        .find(|w| w.code == "export_return_of_capital")
        .expect("named");
    assert!(
        w.message
            .contains("FND 6 shares at fid bought 2026-01-05 and sold 2026-05-01"),
        "{}",
        w.message
    );
    assert!(!w.message.contains("sold 2026-02-01"), "{}", w.message);
    assert!(
        w.message
            .contains("keep its basis in column (e) and enter the reduction as a positive"),
        "{}",
        w.message
    );
    let unreported = caveats(&book, Basis::NotReported, &paid);
    let w = unreported
        .iter()
        .find(|w| w.code == "export_return_of_capital")
        .expect("named");
    assert!(
        w.message
            .contains("enter the basis less what the shares received in column (e)"),
        "{}",
        w.message
    );
    assert!(!caveats(&book, Basis::Reported, &[])
        .iter()
        .any(|w| w.code == "export_return_of_capital"));
}

/// A loss washed by a purchase in a retirement account: the losing row
/// carries code W with the disallowed loss in column (g), no row and no
/// open lot takes it back, and a caveat says the broker's 1099-B will
/// not show it (the replacement is in another account; Rev. Rul.
/// 2008-5). The rows still agree with the engine.
#[test]
fn a_loss_washed_by_an_ira_purchase_carries_code_w() {
    let mut schw = of(
        "schw",
        vec![
            trade("2026-06-01", "DEF", "10", "-1000.00", Effect::Opening),
            trade("2026-06-10", "DEF", "-10", "900.00", Effect::Closing),
        ],
    );
    let mut bought = trade("2026-06-20", "DEF", "10", "-950.00", Effect::Opening);
    bought.account = Some("SAMPLE09".into());
    schw.wash_only = vec![realized::WashOnlyTrade {
        trade: bought,
        retirement: true,
        owner: crate::estimate::account_tax::WashOwner::Household,
    }];
    let book = build(&[schw], EOY);
    assert_eq!(book.rows.len(), 1);
    assert_eq!(book.rows[0].wash_disallowed, amt("100.00"));
    assert_eq!(book.rows[0].gain(), Amount::ZERO);
    assert_eq!(book.deferred_into_open_basis, Amount::ZERO);
    assert!(book.realized.open_lots.is_empty());
    assert!(book.agrees(), "{}", book.reconciliation());
    let csv = super::super::csv::csv(&book, Basis::Reported).expect("filable");
    let row = csv.lines().nth(1).expect("one row");
    assert!(row.contains(",W,W,100.00,"), "{row}");
    let warnings = caveats(&book, Basis::Reported, &[]);
    let w = warnings
        .iter()
        .find(|w| w.code == "export_wash_retirement")
        .expect("the retirement wash is named");
    assert!(w.message.contains("$100.00"), "{}", w.message);
    assert!(
        w.message.contains("1099-B will not show it"),
        "{}",
        w.message
    );
    assert!(!warnings.iter().any(|w| w.code == "export_wash_carried"));
}

/// Half the replacement closes within the year: half the deferred loss
/// raises that row's basis, half stays carried.
#[test]
fn a_partly_closed_replacement_splits_the_deferral() {
    let book = build(
        &[of(
            "schw",
            vec![
                trade("2026-06-01", "DEF", "10", "-1000.00", Effect::Opening),
                trade("2026-06-10", "DEF", "-10", "900.00", Effect::Closing),
                trade("2026-06-20", "DEF", "10", "-950.00", Effect::Opening),
                trade("2026-07-15", "DEF", "-5", "500.00", Effect::Closing),
            ],
        )],
        EOY,
    );
    assert_eq!(book.rows[1].basis, amt("525.00"), "475.00 + 50.00");
    assert_eq!(book.deferred_into_open_basis, amt("50.00"));
    assert!(book.agrees());
    assert!(book.warnings.is_empty());
}

/// The broad reading reaches the rows: a call sold at a loss and another
/// strike's call bought and sold after it. Exact leaves both rows
/// unadjusted; broad puts the W on the first and the basis on the second,
/// and both books reconcile with their own engine run.
#[test]
fn the_broad_reading_moves_the_w_adjustment_onto_the_rows() {
    let option = |date: &str, symbol: &str, qty: &str, net: &str, effect: Effect| {
        let mut t = trade(date, symbol, qty, net, effect);
        t.expires = Some("2026-12-18".into());
        t
    };
    let book = |identity: WashIdentity| {
        build_with(
            &[of(
                "schw",
                vec![
                    option(
                        "2026-06-01",
                        "OPT 2026-12-18 call 50.00",
                        "1",
                        "-500.00",
                        Effect::Opening,
                    ),
                    option(
                        "2026-06-10",
                        "OPT 2026-12-18 call 50.00",
                        "-1",
                        "300.00",
                        Effect::Closing,
                    ),
                    option(
                        "2026-06-20",
                        "OPT 2026-12-18 call 55.00",
                        "1",
                        "-200.00",
                        Effect::Opening,
                    ),
                    option(
                        "2026-07-15",
                        "OPT 2026-12-18 call 55.00",
                        "-1",
                        "250.00",
                        Effect::Closing,
                    ),
                ],
            )],
            EOY,
            identity,
        )
    };
    let exact = book(WashIdentity::Exact);
    assert_eq!(exact.rows[0].wash_disallowed, Amount::ZERO);
    assert_eq!(exact.rows[1].basis, amt("200.00"));
    assert!(exact.agrees());
    let broad = book(WashIdentity::Broad);
    assert_eq!(broad.rows[0].wash_disallowed, amt("200.00"));
    assert_eq!(broad.rows[1].basis, amt("400.00"), "200.00 + 200.00");
    assert_eq!(
        broad.rows_gain, exact.rows_gain,
        "an intra-year wash nets out"
    );
    assert!(broad.agrees());
}

/// A close that nets to a loss across a gaining and a losing lot: the W
/// adjustment lands on the losing row only, and it is that row's WHOLE
/// loss — § 1091 tests each lot sold, so the gaining lot neither offsets
/// the loss nor uses up replacement shares (Pub 550, "Wash Sales").
#[test]
fn the_wash_adjustment_skips_a_gaining_slice() {
    let book = build(
        &[of(
            "schw",
            vec![
                trade("2026-06-01", "DEF", "5", "-400.00", Effect::Opening),
                trade("2026-06-02", "DEF", "5", "-700.00", Effect::Opening),
                trade("2026-06-10", "DEF", "-10", "1000.00", Effect::Closing),
                trade("2026-06-20", "DEF", "10", "-950.00", Effect::Opening),
                trade("2026-07-15", "DEF", "-10", "1000.00", Effect::Closing),
            ],
        )],
        EOY,
    );
    // Slices: +100.00 and −200.00. The losing 5 shares are replaced by
    // the first 5 of the 06-20 shares, so all 200.00 is disallowed and
    // rides those 5: the 07-15 sale splits into their row (basis and
    // holding period carried, acquired 06-20 less the 8 days held) and
    // a plain row for the other 5.
    assert_eq!(book.rows[0].wash_disallowed, Amount::ZERO);
    assert_eq!(book.rows[1].wash_disallowed, amt("200.00"));
    let sale: Vec<(i64, &str, Amount)> = book.rows[2..]
        .iter()
        .map(|r| (r.quantity, r.acquired.as_str(), r.basis))
        .collect();
    assert_eq!(
        sale,
        vec![
            (5_000_000, "2026-06-12", amt("675.00")), // 475.00 + 200.00
            (5_000_000, "2026-06-20", amt("475.00")),
        ]
    );
    assert!(book.agrees());
    assert!(book.warnings.is_empty());
}

/// An option lot past expiry with no close is unresolved: no row.
#[test]
fn an_expired_option_lot_has_no_row() {
    let mut open = trade("2026-03-02", "XYZ C", "1", "-200.00", Effect::Opening);
    open.expires = Some("2026-03-20".into());
    let book = build(&[of("schw", vec![open])], EOY);
    assert!(book.rows.is_empty());
    assert!(book.agrees());
}

/// A § 1256 contract (an SPX option) pairs in the engine but has no
/// Form 8949 row: it is counted, its gain named, and the rows plus it
/// still equal the engine's figure.
#[test]
fn a_section_1256_pair_has_no_row() {
    let mut open = trade(
        "2026-03-02",
        "SPX 2026-12-18 call 5000.00",
        "1",
        "-900.00",
        Effect::Opening,
    );
    let mut close = trade(
        "2026-03-09",
        "SPX 2026-12-18 call 5000.00",
        "-1",
        "1200.00",
        Effect::Closing,
    );
    open.expires = Some("2026-12-18".into());
    close.expires = Some("2026-12-18".into());
    let book = build(
        &[of(
            "schw",
            vec![
                open,
                close,
                trade("2026-03-02", "XYZ", "10", "-1000.00", Effect::Opening),
                trade("2026-03-09", "XYZ", "-10", "1250.00", Effect::Closing),
            ],
        )],
        EOY,
    );
    assert_eq!(book.rows.len(), 1);
    assert_eq!(book.rows[0].symbol, "XYZ");
    assert_eq!(book.section_1256_pairs, 1);
    assert_eq!(book.section_1256_gain, amt("300.00"));
    assert_eq!(book.engine_gain(), amt("550.00"));
    assert!(book.agrees());
    assert_eq!(book.warnings[0].code, "export_section_1256_excluded");
    // The words name the § 1256 term that joins the two figures: held a
    // week, the SPX gain is still 60% long-term.
    assert_eq!(
        book.reconciliation(),
        "the rows sum to $250.00 ($0.00 long-term) plus $300.00 of § 1256 pairs left \
             out ($180.00 long-term); the realized-gains engine computes $550.00 ($180.00 \
             long-term) from the same trades"
    );
}

/// A § 1256 pair held over a year: its gain is in neither `rows_gain`
/// nor `rows_long_gain`, and the long-term check adds back its 60%
/// beside them — the holding period does not make it all long-term.
#[test]
fn a_long_term_section_1256_pair_reconciles_beside_the_rows() {
    let open = trade("2025-03-02", "/ESH27", "1", "-900.00", Effect::Opening);
    let close = trade("2026-03-09", "/ESH27", "-1", "1200.00", Effect::Closing);
    let book = build(&[of("schw", vec![open, close])], EOY);
    assert!(book.rows.is_empty());
    assert_eq!(book.rows_long_gain, Amount::ZERO);
    assert_eq!(book.section_1256_long_gain, amt("180.00"));
    assert_eq!(book.realized.long_term, amt("180.00"));
    assert_eq!(book.realized.short_term, amt("120.00"));
    assert!(book.agrees());
}

/// A trade whose date does not parse still pairs (the engine counts its
/// P/L), but its row is Unknown: box `?`, counted and named.
#[test]
fn an_undated_row_is_counted_and_named() {
    let book = build(
        &[of(
            "schw",
            vec![
                trade("2026-03-02", "XYZ", "10", "-1000.00", Effect::Opening),
                trade("2026-13-45", "XYZ", "-10", "1250.00", Effect::Closing),
            ],
        )],
        EOY,
    );
    assert_eq!(book.rows.len(), 1);
    assert_eq!(book.undated_rows, 1);
    assert_eq!(book.rows[0].term, Term::Unknown);
    assert!(book.agrees());
    assert_eq!(book.unfilable(), Some(Unfilable::UndatedRows(1)));
    assert_eq!(book.warnings[0].code, "export_undated_rows");
    let t = totals(&book.rows, Basis::Reported);
    assert_eq!(
        t[0].letter, '?',
        "an undated row is never folded into box A"
    );
}

fn round_trips(n: usize) -> Book {
    let mut trades = Vec::new();
    for i in 0..n {
        let symbol = format!("S{i}");
        trades.push(trade(
            "2026-03-02",
            &symbol,
            "1",
            "-100.00",
            Effect::Opening,
        ));
        trades.push(trade(
            "2026-03-09",
            &symbol,
            "-1",
            "110.00",
            Effect::Closing,
        ));
    }
    build(&[of("p", trades)], EOY)
}

fn codes(w: &[Warning]) -> Vec<&str> {
    w.iter().map(|w| w.code.as_str()).collect()
}

#[test]
fn more_rows_than_the_importers_take_is_named() {
    let at = round_trips(IMPORT_ROW_LIMIT);
    assert!(!codes(&caveats(&at, Basis::Reported, &[])).contains(&"export_row_limit"));
    let over = round_trips(IMPORT_ROW_LIMIT + 1);
    assert!(codes(&caveats(&over, Basis::Reported, &[])).contains(&"export_row_limit"));
}

#[test]
fn caveats_follow_the_basis_and_end_with_the_engine_warnings() {
    let book = golden_book();
    let c = caveats(&book, Basis::NotReported, &[]);
    assert!(c[0].message.contains("box B (short-term) or E (long-term)"));
    assert!(c[0].message.contains("not-reported"));
    let tail = &c[c.len() - book.realized.warnings.len()..];
    assert_eq!(codes(tail), codes(&book.realized.warnings));
}

#[test]
fn quantities_render_exactly() {
    assert_eq!(qty_text(10_000_000), "10");
    assert_eq!(qty_text(500_000), "0.5");
    assert_eq!(qty_text(1_000_001), "1.000001");
}
