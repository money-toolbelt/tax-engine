//! § 1256 contracts in the realized figure: the net of their closes is 60%
//! long-term / 40% short-term whatever the holding period (IRC
//! § 1256(a)(3)), they are outside the § 1091 scan (§ 1256(f)(5)), and lots
//! open at the year end stay untaxed basis (no year-end mark is captured).
//! Synthetic trades only.

use super::tests::{amt, of, option_trade, trade, EOY};
use super::*;

const XSP: &str = "XSP 2027-03-19 call 500.00";
const XSP_EXP: &str = "2027-03-19";
const SPY: &str = "SPY 2027-03-19 call 500.00";

fn statement(r: &RealizedYtd) -> &str {
    r.warnings
        .iter()
        .find(|w| w.code == "realized_section_1256")
        .map(|w| w.message.as_str())
        .expect("the § 1256 statement")
}

/// A round trip on `symbol`, opened and closed ten days apart.
fn ten_day_round_trip(symbol: &str, cost: &str, proceeds: &str) -> Vec<Trade> {
    vec![
        option_trade("2026-03-02", symbol, "1", cost, Effect::Opening, XSP_EXP),
        option_trade(
            "2026-03-12",
            symbol,
            "-1",
            proceeds,
            Effect::Closing,
            XSP_EXP,
        ),
    ]
}

/// An XSP option held ten days and closed at a gain is still 60%
/// long-term: the holding period does not decide its character.
#[test]
fn an_xsp_gain_held_ten_days_is_split_60_40() {
    let r = compute(&[of(ten_day_round_trip(XSP, "-200.00", "700.00"))], EOY);
    assert_eq!(r.long_term, amt("300.00"));
    assert_eq!(r.short_term, amt("200.00"));
    let s = &r.section_1256;
    assert_eq!((s.matched_pl, s.pairs), (amt("500.00"), 1));
    assert_eq!((s.long_term, s.short_term), (amt("300.00"), amt("200.00")));
    assert_eq!(
        r.pairs[0].term,
        Term::Short,
        "the pair keeps its holding period"
    );
    assert_eq!(r.pairs[0].section_1256, Some(Section1256Kind::IndexOption));
    let text = statement(&r);
    assert!(
        text.contains("XSP (broad-based index option, schw: 2 trade row(s); net $500.00"),
        "{text}"
    );
    assert!(
        text.contains("60% long-term ($300.00) / 40% short-term ($200.00)"),
        "{text}"
    );
    assert!(!text.contains("open at capture end"), "{text}");
}

/// A loss splits the same way, and an odd cent rounds into the 60% half
/// away from zero with the 40% taking the rest, so the halves sum to the net.
#[test]
fn an_xsp_loss_is_split_60_40() {
    let r = compute(&[of(ten_day_round_trip(XSP, "-500.00", "166.67"))], EOY);
    assert_eq!(r.section_1256.matched_pl, amt("-333.33"));
    assert_eq!(r.long_term, amt("-200.00"));
    assert_eq!(r.short_term, amt("-133.33"));
    assert_eq!(r.long_term + r.short_term, r.section_1256.matched_pl);
}

/// A futures contract and an index option expiring worthless are § 1256
/// too: the expiry's loss is a close like any other (§ 1256(c)(1)), and the
/// split runs over the net of every § 1256 close, beside an equity's
/// holding-period figure.
#[test]
fn futures_and_expiries_join_the_net_and_equities_keep_their_term() {
    let put = "SPX 2026-04-17 put 4000.00";
    let r = compute(
        &[of(vec![
            trade("2026-02-02", "/ESM26", "1", "-50.00", Effect::Opening),
            trade("2026-02-20", "/ESM26", "-1", "1050.00", Effect::Closing),
            option_trade(
                "2026-04-01",
                put,
                "1",
                "-500.00",
                Effect::Opening,
                "2026-04-17",
            ),
            option_trade(
                "2026-04-17",
                put,
                "1",
                "0",
                Effect::Expiration,
                "2026-04-17",
            ),
            trade("2026-05-01", "AAPL", "10", "-1000.00", Effect::Opening),
            trade("2026-05-08", "AAPL", "-10", "1100.00", Effect::Closing),
        ])],
        EOY,
    );
    let s = &r.section_1256;
    assert_eq!(s.matched_pl, amt("500.00"), "1,000 future less the 500 put");
    assert_eq!(r.long_term, amt("300.00"));
    assert_eq!(r.short_term, amt("300.00"), "40% of 500 + the 100 AAPL");
    let kinds: Vec<(&str, Section1256Kind, Amount)> = s
        .instruments
        .iter()
        .map(|i| (i.root.as_str(), i.kind, i.pl))
        .collect();
    assert_eq!(
        kinds,
        vec![
            ("/ESM26", Section1256Kind::Future, amt("1000.00")),
            ("SPX", Section1256Kind::IndexOption, amt("-500.00")),
        ]
    );
}

/// An ETF option (SPY) is an equity option: held ten days its gain is all
/// short-term, and no § 1256 statement fires.
#[test]
fn an_spy_option_is_unchanged() {
    let r = compute(&[of(ten_day_round_trip(SPY, "-200.00", "700.00"))], EOY);
    assert_eq!(r.short_term, amt("500.00"));
    assert_eq!(r.long_term, Amount::ZERO);
    assert!(r.section_1256.instruments.is_empty());
    assert!(!r.warnings.iter().any(|w| w.code == "realized_section_1256"));
}

/// A § 1256 loss followed by a repurchase of the same contract is not a
/// wash (§ 1256(f)(5)): the loss stays in the year, split 60/40, and the
/// repurchased lot carries only its own cost. The same trades on an SPY
/// option wash in full.
#[test]
fn a_section_1256_loss_then_repurchase_is_not_a_wash() {
    let trades = |symbol: &str| {
        let mut t = ten_day_round_trip(symbol, "-800.00", "300.00");
        t.push(option_trade(
            "2026-03-13",
            symbol,
            "1",
            "-350.00",
            Effect::Opening,
            XSP_EXP,
        ));
        t
    };
    let r = compute(&[of(trades(XSP))], EOY);
    assert_eq!(r.wash_sales.disallowed_total, Amount::ZERO);
    assert_eq!(r.wash_sales.pairs_affected, 0);
    assert_eq!(r.pairs[0].wash_disallowed, Amount::ZERO);
    assert_eq!(r.long_term, amt("-300.00"));
    assert_eq!(r.short_term, amt("-200.00"));
    assert_eq!(
        r.open_cost_basis,
        amt("350.00"),
        "no deferred loss rides it"
    );
    assert_eq!(r.open_lots[0].wash_basis, Amount::ZERO);

    let spy = compute(&[of(trades(SPY))], EOY);
    assert_eq!(spy.wash_sales.disallowed_total, amt("500.00"));
    assert_eq!(
        spy.short_term,
        Amount::ZERO,
        "the loss moved into the new lot"
    );
    assert_eq!(spy.open_cost_basis, amt("850.00"));
}

/// A December § 1256 loss with the same contract bought back in January
/// is not deferred into the next year either.
#[test]
fn a_december_section_1256_loss_is_not_washed_by_a_january_buy() {
    let year = |symbol: &str| ProviderTrades {
        provider: "schw".into(),
        trades: vec![
            option_trade(
                "2026-12-01",
                symbol,
                "1",
                "-800.00",
                Effect::Opening,
                XSP_EXP,
            ),
            option_trade(
                "2026-12-20",
                symbol,
                "-1",
                "300.00",
                Effect::Closing,
                XSP_EXP,
            ),
        ],
        history: Some(LotHistory {
            year: 2026,
            earlier: vec![],
            gap: HistoryGap {
                year: 2025,
                cause: GapCause::Missing,
            },
            later: vec![option_trade(
                "2027-01-05",
                symbol,
                "1",
                "-350.00",
                Effect::Opening,
                XSP_EXP,
            )],
            next_year: NextYear::Read,
            holdings: Holdings::Unverified(UnverifiedReason::NoCapture),
            feed_gaps: Vec::new(),
            earlier_wash_only: Vec::new(),
            later_wash_only: Vec::new(),
        }),
        ..ProviderTrades::default()
    };
    let r = compute(&[year(XSP)], EOY);
    assert_eq!(r.wash_sales.deferred_into_next_year, Amount::ZERO);
    assert_eq!(r.long_term + r.short_term, amt("-500.00"));
    let spy = compute(&[year(SPY)], EOY);
    assert_eq!(spy.wash_sales.deferred_into_next_year, amt("500.00"));
}

/// A § 1256 lot still open at the year end stays untaxed basis: no capture
/// holds its last-business-day value, so the mark-to-market is named as
/// not modeled rather than guessed.
#[test]
fn an_open_section_1256_lot_stays_untaxed_with_the_statement() {
    let r = compute(
        &[of(vec![option_trade(
            "2026-11-02",
            XSP,
            "2",
            "-250.00",
            Effect::Opening,
            XSP_EXP,
        )])],
        EOY,
    );
    assert_eq!((r.short_term, r.long_term), (Amount::ZERO, Amount::ZERO));
    assert_eq!(r.open_cost_basis, amt("250.00"));
    let s = &r.section_1256;
    assert_eq!((s.open_lots, s.open_basis), (1, amt("250.00")));
    assert_eq!((s.pairs, s.matched_pl), (0, Amount::ZERO));
    let text = statement(&r);
    for needle in [
        "XSP (broad-based index option, schw: 1 trade row(s))",
        "1 § 1256 lot(s) are open at capture end, carried as untaxed basis ($250.00)",
        "§ 1256(a)(1)",
        "NOT modeled",
    ] {
        assert!(text.contains(needle), "{needle}: {text}");
    }
}

/// A § 1256 lot opened in an earlier year and closed this year: its net
/// is split 60/40 like any close, and the statement names it, since the
/// earlier year's mark (§ 1256(a)(2)) is not captured.
#[test]
fn a_carried_section_1256_lot_is_split_and_named() {
    let src = ProviderTrades {
        provider: "schw".into(),
        trades: vec![option_trade(
            "2026-02-02",
            XSP,
            "-1",
            "900.00",
            Effect::Closing,
            XSP_EXP,
        )],
        history: Some(LotHistory {
            year: 2026,
            earlier: vec![option_trade(
                "2025-11-03",
                XSP,
                "1",
                "-400.00",
                Effect::Opening,
                XSP_EXP,
            )],
            gap: HistoryGap {
                year: 2024,
                cause: GapCause::Missing,
            },
            later: vec![],
            next_year: NextYear::Missing,
            holdings: Holdings::Unverified(UnverifiedReason::NoCapture),
            feed_gaps: Vec::new(),
            earlier_wash_only: Vec::new(),
            later_wash_only: Vec::new(),
        }),
        ..ProviderTrades::default()
    };
    let r = compute(&[src], EOY);
    assert_eq!((r.long_term, r.short_term), (amt("300.00"), amt("200.00")));
    let s = &r.section_1256;
    assert_eq!((s.carried_pairs, s.carried_pl), (1, amt("500.00")));
    let text = statement(&r);
    assert!(
        text.contains("1 closed slice(s) ($500.00 net) close a lot opened before the year"),
        "{text}"
    );
    assert!(text.contains("§ 1256(a)(2)"), "{text}");
}

/// The MA residency slicing reads the same character: a window's § 1256
/// net is split 60/40, an equity's gain goes by its holding period.
#[test]
fn closed_within_splits_a_windows_section_1256_net() {
    let r = compute(
        &[of(vec![
            option_trade("2026-02-02", XSP, "1", "-200.00", Effect::Opening, XSP_EXP),
            option_trade("2026-02-12", XSP, "-1", "700.00", Effect::Closing, XSP_EXP),
            trade("2026-05-01", "AAPL", "10", "-1000.00", Effect::Opening),
            trade("2026-05-08", "AAPL", "-10", "1100.00", Effect::Closing),
        ])],
        EOY,
    );
    let before = r.closed_within("2026-01-01", "2026-03-31");
    let after = r.closed_within("2026-04-01", "2026-12-31");
    assert_eq!(before, (amt("200.00"), amt("300.00")));
    assert_eq!(after, (amt("100.00"), Amount::ZERO));
    assert_eq!(before.0 + after.0, r.short_term);
    assert_eq!(before.1 + after.1, r.long_term);
}

/// The character split over any set of pairs: the § 1256 pairs' net goes
/// 60/40 as one sum (Form 6781 nets them before splitting), the rest by
/// holding period.
#[test]
fn split_by_character_nets_section_1256_pairs_before_splitting() {
    let pair = |gain: &str, term: Term, s1256: bool| Pair {
        provider: "schw".into(),
        symbol: "X".into(),
        opened: "2026-01-02".into(),
        closed: "2026-02-02".into(),
        quantity: 1,
        open_cash: Amount::ZERO,
        close_cash: amt(gain),
        short_sale: false,
        term,
        section_1256: s1256.then_some(Section1256Kind::IndexOption),
        wash_disallowed: Amount::ZERO,
        wash_basis: Amount::ZERO,
        wash_tacked_days: 0,
        span: Span::Year,
        transfer: false,
        restated: None,
    };
    let pairs = [
        pair("0.01", Term::Short, true),
        pair("0.01", Term::Short, true),
        pair("100.00", Term::Long, false),
        pair("40.00", Term::Unknown, false),
    ];
    // 0.02 of § 1256 net: 0.012 rounds to 0.01 long, 0.01 short.
    assert_eq!(split_by_character(&pairs), (amt("40.01"), amt("100.01")));
}
