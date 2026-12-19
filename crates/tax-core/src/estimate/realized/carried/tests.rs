use super::super::tests::trade;
use super::super::Effect;
use super::*;

fn book(as_of: &str, held: &[(&str, &str)]) -> HeldBook {
    HeldBook {
        as_of: as_of.into(),
        equities: held
            .iter()
            .map(|(s, q)| (s.to_string(), super::super::parse_qty(q).unwrap()))
            .collect(),
        options: Err(UnverifiedReason::NoOptionFeed {
            as_of: as_of.into(),
        }),
        unknown: Default::default(),
        accounts: Default::default(),
        tagged: false,
        default_accounts: Default::default(),
    }
}

const SHARE: i64 = 1_000_000;

#[test]
fn a_capture_inside_the_year_subtracts_the_trades_before_it() {
    // 10 carried; 4 bought and 4 sold before the capture, which holds
    // 0: all 10 were gone at the year start.
    let trades = [
        trade("2026-02-01", "AAA", "4", "-40", Effect::Infer),
        trade("2026-03-01", "AAA", "-4", "48", Effect::Infer),
    ];
    let check = excess(
        &[("AAA".into(), 10 * SHARE, false)],
        &book("2026-06-01", &[]),
        trades.iter(),
        "2026-01-01",
    );
    assert_eq!(check.excess, vec![("AAA".into(), 1, 10 * SHARE)]);
    // Held 6 on the capture day after a 2-share buy: 4 carried were real.
    let trades = [trade("2026-02-01", "AAA", "2", "-20", Effect::Infer)];
    let check = excess(
        &[("AAA".into(), 10 * SHARE, false)],
        &book("2026-06-01", &[("AAA", "6")]),
        trades.iter(),
        "2026-01-01",
    );
    assert_eq!(check.excess, vec![("AAA".into(), 1, 6 * SHARE)]);
}

#[test]
fn a_trade_on_the_capture_day_is_read_in_the_carried_lots_favour() {
    // Sold 10 on the capture day; the capture holds 0. Before the sale
    // it held 10, so the 10 carried may be real: nothing is dropped.
    let trades = [trade("2026-06-01", "AAA", "-10", "100", Effect::Infer)];
    let check = excess(
        &[("AAA".into(), 10 * SHARE, false)],
        &book("2026-06-01", &[]),
        trades.iter(),
        "2026-01-01",
    );
    assert_eq!(check, Check::default());
}

#[test]
fn a_capture_before_the_year_adds_the_trades_after_it() {
    // Held 3 in December, bought 2 after: 5 can be carried, not 8.
    let trades = [trade("2025-12-20", "AAA", "2", "-20", Effect::Infer)];
    let check = excess(
        &[("AAA".into(), 8 * SHARE, false)],
        &book("2025-12-10", &[("AAA", "3")]),
        trades.iter(),
        "2026-01-01",
    );
    assert_eq!(check.excess, vec![("AAA".into(), 1, 3 * SHARE)]);
}

#[test]
fn a_carried_short_is_bounded_by_the_short_held() {
    let check = excess(
        &[("AAA".into(), -5 * SHARE, false)],
        &book("2026-06-01", &[("AAA", "-2")]),
        std::iter::empty(),
        "2026-01-01",
    );
    assert_eq!(check.excess, vec![("AAA".into(), -1, 3 * SHARE)]);
}

#[test]
fn options_without_an_option_feed_and_undated_trades_are_left_unchecked() {
    let mut undated = trade("2026-02-01", "BBB", "1", "-10", Effect::Infer);
    undated.date = "someday".into();
    let check = excess(
        &[
            ("AAA 2026-12-18 call 50.00".into(), SHARE, true),
            ("BBB".into(), SHARE, false),
        ],
        &book("2026-06-01", &[]),
        [undated].iter(),
        "2026-01-01",
    );
    assert!(check.excess.is_empty());
    assert_eq!(check.unchecked, 2);
    assert_eq!(
        check.reasons,
        [
            UnverifiedReason::NoOptionFeed {
                as_of: "2026-06-01".into()
            },
            UnverifiedReason::UndatedTrade,
        ]
    );
}
