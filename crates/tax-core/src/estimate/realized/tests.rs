use super::*;

#[test]
fn closed_within_slices_the_year_by_closing_date() {
    // Two short round trips either side of April 1, and a lot from the
    // prior year closed long-term in March.
    let r = compute(
        &[of(vec![
            trade("2025-01-10", "AAA", "10", "-1000", Effect::Opening),
            trade("2026-02-02", "BBB", "1", "-100", Effect::Opening),
            trade("2026-02-20", "BBB", "-1", "150", Effect::Closing),
            trade("2026-03-10", "AAA", "-10", "1300", Effect::Closing),
            trade("2026-05-01", "CCC", "1", "-200", Effect::Opening),
            trade("2026-06-01", "CCC", "-1", "180", Effect::Closing),
        ])],
        EOY,
    );
    let before = r.closed_within("2026-01-01", "2026-03-31");
    let after = r.closed_within("2026-04-01", "2026-12-31");
    assert_eq!(before, (amt("50"), amt("300")));
    assert_eq!(after, (amt("-20"), Amount::ZERO));
    assert_eq!(before.0 + after.0, r.short_term);
    assert_eq!(before.1 + after.1, r.long_term);
}

pub(super) fn amt(s: &str) -> Amount {
    Amount::parse(s).unwrap()
}

pub(super) fn trade(date: &str, symbol: &str, qty: &str, net: &str, effect: Effect) -> Trade {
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

/// Every test computes as of year-end, so no test lot reads as expired
/// unless a test sets an expiry deliberately.
pub(super) const EOY: &str = "2026-12-31";

pub(super) fn of(trades: Vec<Trade>) -> ProviderTrades {
    ProviderTrades {
        provider: "schw".into(),
        trades,
        ..ProviderTrades::default()
    }
}

#[test]
fn parse_qty_is_exact_signed_millionths() {
    assert_eq!(parse_qty("400"), Some(400_000_000));
    assert_eq!(parse_qty("-400"), Some(-400_000_000));
    assert_eq!(parse_qty("0.5"), Some(500_000));
    assert_eq!(parse_qty("-0.000001"), Some(-1));
    assert_eq!(parse_qty("+2"), Some(2_000_000));
    assert_eq!(parse_qty("0.0000001"), None, "seven decimals is a mistake");
    assert_eq!(parse_qty("abc"), None);
    assert_eq!(parse_qty(""), None);
}

#[test]
fn fmt_qty_is_the_signed_inverse_of_parse_qty() {
    for raw in ["400", "-400", "0.5", "-0.5", "2.5", "-0.000001", "0"] {
        assert_eq!(fmt_qty(parse_qty(raw).unwrap()), raw);
    }
}

// The iso_days date-grammar rails (impossible/garbled dates rejected,
// never normalized) are tested in `core::time` beside the primitive —
// shared now with the fund-catalog staleness check.

/// The pairs ARE the figure: over seeded pseudo-random books (two
/// providers, three tickers and two calls on one of them, two years,
/// longs and shorts, partial closes, inferred effects, washes into
/// closed and still-open replacements, chains), under both identity
/// readings: Σ pair gain equals `short_term + long_term` to the cent, Σ
/// long pair gain equals `long_term`, every disallowed cent lands on a
/// later slice's basis or on open shares, every W amount is
/// non-negative, and a washed slice is a loss after its carried basis
/// and is never disallowed past that loss. The Form 8949 export writes
/// one row per pair, so this is the export's reconciliation too.
#[test]
fn pairs_always_sum_to_the_figure() {
    let mut seed: u64 = 0x5eed;
    let mut next = |n: u64| {
        // xorshift64: small, deterministic, no dependency.
        seed ^= seed << 13;
        seed ^= seed >> 7;
        seed ^= seed << 17;
        seed % n
    };
    let (mut washed, mut carried, mut bumped, mut long) = (0, 0, 0, 0);
    let (mut chained, mut broader, mut tacked) = (0, 0, 0);
    // Equities plus calls on AAA at two strikes, so both readings and
    // the stock/call matching are exercised.
    const SYMBOLS: [&str; 5] = [
        "AAA",
        "BBB",
        "CCC",
        "AAA 2027-01-15 call 50.00",
        "AAA 2027-03-19 call 60.00",
    ];
    for _ in 0..600 {
        let mut providers = Vec::new();
        for provider in ["p1", "p2"] {
            let mut trades = Vec::new();
            for _ in 0..next(25) {
                let day = 1 + next(200) as i64;
                let (m, d) = ((day - 1) / 28 + 1, (day - 1) % 28 + 1);
                // Two years, so some pairs are held more than one.
                let year = if next(4) == 0 { 2025 } else { 2026 };
                let qty = 1 + next(9) as i64;
                let buy = next(2) == 0;
                let cash = qty * (50 + next(100) as i64) * 100 + next(99) as i64;
                let symbol = SYMBOLS[next(5) as usize];
                trades.push(Trade {
                    date: format!("{year}-{m:02}-{d:02}"),
                    time: None,
                    symbol: symbol.into(),
                    quantity: if buy { qty } else { -qty } * 1_000_000,
                    net_amount: Amount::from_cents(if buy { -cash } else { cash }),
                    effect: [Effect::Opening, Effect::Closing, Effect::Infer][next(3) as usize],
                    valid: next(20) != 0,
                    expires: symbol.contains("call").then(|| symbol[4..14].to_string()),
                    signing: CashSigning::Raw,
                    delivery: None,
                    account: None,
                    transfer: None,
                    split: None,
                    restated: None,
                    lot: None,
                });
            }
            providers.push(ProviderTrades {
                provider: provider.into(),
                trades,
                ..ProviderTrades::default()
            });
        }
        for identity in [WashIdentity::Exact, WashIdentity::Broad] {
            let r = compute_with(&providers, EOY, identity);
            let sum: Amount = r.pairs.iter().map(Pair::gain).sum();
            assert_eq!(sum, r.short_term + r.long_term, "{providers:?}");
            let long_sum: Amount = r
                .pairs
                .iter()
                .filter(|p| p.term == Term::Long)
                .map(Pair::gain)
                .sum();
            assert_eq!(long_sum, r.long_term);
            let open: Amount = r.open_lots.iter().map(|l| l.cost + l.wash_basis).sum();
            assert_eq!(open, r.open_cost_basis);
            // A deferral landing on part of a slice splits it, so there
            // can be more slices than match events, never fewer.
            assert!(r.pairs.len() >= r.matched_pairs);
            // Every disallowed cent lands somewhere: on a later slice's
            // basis or on shares still open.
            let disallowed: Amount = r.pairs.iter().map(|p| p.wash_disallowed).sum();
            let basis: Amount = r.pairs.iter().map(|p| p.wash_basis).sum();
            assert_eq!(disallowed, r.wash_sales.disallowed_total);
            assert_eq!(disallowed, basis + r.wash_sales.deferred_into_open_basis);
            assert!(r.wash_sales.chained_disallowed <= r.wash_sales.disallowed_total);
            for p in &r.pairs {
                assert!(!p.wash_disallowed.is_negative() && !p.wash_basis.is_negative());
                // A tacked holding period rides only a long replacement,
                // and the term is decided from the tacked date.
                assert!(p.wash_tacked_days >= 0 && (p.wash_tacked_days == 0 || !p.short_sale));
                assert_eq!(p.term, Term::of(&p.acquired(), &p.closed), "{p:?}");
                // Only a loss after carried basis washes, and never more
                // than that loss.
                if p.wash_disallowed.is_positive() {
                    assert!((p.pl() - p.wash_basis).is_negative(), "{p:?}");
                    assert!(!p.gain().is_positive(), "{p:?}");
                }
            }
            if identity == WashIdentity::Broad {
                assert_eq!(r.wash_sales.broad, r.wash_sales.totals());
                broader += usize::from(
                    r.wash_sales.disallowed_total
                        != compute(&providers, EOY).wash_sales.disallowed_total,
                );
                continue;
            }
            long += r.pairs.iter().filter(|p| p.term == Term::Long).count();
            tacked += r
                .pairs
                .iter()
                .filter(|p| {
                    p.wash_tacked_days > 0
                        && p.term == Term::Long
                        && Term::of(&p.opened, &p.closed) == Term::Short
                })
                .count();
            washed += r
                .pairs
                .iter()
                .filter(|p| p.wash_disallowed.is_positive())
                .count();
            bumped += r
                .pairs
                .iter()
                .filter(|p| p.wash_basis.is_positive())
                .count();
            carried += usize::from(r.wash_sales.deferred_into_open_basis.is_positive());
            chained += usize::from(r.wash_sales.chained_disallowed.is_positive());
        }
    }
    // The generator must reach every wash path, or the check proves little.
    assert!(washed > 50, "{washed}");
    assert!(bumped > 50, "{bumped}");
    assert!(carried > 10, "{carried}");
    assert!(long > 50, "{long}");
    assert!(chained > 10, "{chained}");
    assert!(broader > 10, "{broader}");
    assert!(
        tacked > 0,
        "no tacked holding period crossed a year: {tacked}"
    );
}

/// A full round trip: buy 10 for $1,000 out, sell 10 for $1,250 in.
/// P/L = 1250 + (−1000) = $250, all short-term; nothing carried.
#[test]
fn a_full_close_realizes_the_cash_flow_sum() {
    let r = compute(
        &[of(vec![
            trade("2026-03-02", "XYZ", "10", "-1000.00", Effect::Opening),
            trade("2026-03-09", "XYZ", "-10", "1250.00", Effect::Closing),
        ])],
        EOY,
    );
    assert_eq!(r.short_term, amt("250.00"));
    assert_eq!(r.long_term, Amount::ZERO);
    assert_eq!(r.trades, 2);
    assert_eq!(r.matched_pairs, 1);
    assert_eq!(r.unmatched_closes, 0);
    assert_eq!(r.excluded_cash_flow, Amount::ZERO);
    assert_eq!(r.open_cost_basis, Amount::ZERO);
}

/// A lot held more than a year inside the capture is long-term: the
/// engine decides it per pair and `long_term` carries it.
#[test]
fn a_pair_held_more_than_a_year_is_long_term() {
    let r = compute(
        &[of(vec![
            trade("2025-03-02", "XYZ", "10", "-1000.00", Effect::Opening),
            trade("2025-03-02", "ABC", "10", "-1000.00", Effect::Opening),
            trade("2026-03-02", "ABC", "-10", "1100.00", Effect::Closing),
            trade("2026-03-09", "XYZ", "-10", "1250.00", Effect::Closing),
        ])],
        EOY,
    );
    assert_eq!(r.long_term, amt("250.00"), "XYZ: past its anniversary");
    assert_eq!(r.short_term, amt("100.00"), "ABC: sold ON its anniversary");
    let terms: Vec<_> = r
        .pairs
        .iter()
        .map(|p| (p.symbol.as_str(), p.term))
        .collect();
    assert_eq!(terms, [("ABC", Term::Short), ("XYZ", Term::Long)]);

    // With a long-term figure, the scenario's long_term_gains is compared.
    let mut r = r;
    r.note_scenario_figure(amt("100.00"), amt("250.00"));
    assert!(!r
        .warnings
        .iter()
        .any(|w| w.code == "realized_scenario_divergence"));
    r.note_scenario_figure(amt("100.00"), Amount::ZERO);
    let w = r
        .warnings
        .iter()
        .find(|w| w.code == "realized_scenario_divergence")
        .expect("a missing long-term figure is named");
    assert!(w.message.contains("long_term_gains"), "{}", w.message);
}

/// More than one year: the anniversary day itself is still short-term.
/// A date `iso_days` rejects is Unknown, never short-term.
#[test]
fn long_term_starts_the_day_after_the_anniversary() {
    assert_eq!(Term::of("2025-03-10", "2026-03-10"), Term::Short);
    assert_eq!(Term::of("2025-03-10", "2026-03-11"), Term::Long);
    assert_eq!(Term::of("2024-02-29", "2025-02-28"), Term::Short);
    assert_eq!(Term::of("2024-02-29", "2025-03-01"), Term::Long);
    assert_eq!(Term::of("garbled", "2026-03-11"), Term::Unknown);
    assert_eq!(Term::of("2026-06-31", "2027-07-02"), Term::Unknown);
    assert_eq!(Term::of("2026-03-10", "2026-13-01"), Term::Unknown);
    // The first long-term day, as the harvest screen names it.
    assert_eq!(long_term_from("2025-03-10").as_deref(), Some("2026-03-11"));
    assert_eq!(long_term_from("2024-02-29").as_deref(), Some("2025-03-01"));
    assert_eq!(long_term_from("2025-12-31").as_deref(), Some("2027-01-01"));
    assert_eq!(long_term_from("garbled"), None);
}

/// A SHORT round trip works by the same cash-flow pairing: sell to open
/// (cash in), buy to close (cash out). +900 + (−750) = $150 gain.
#[test]
fn a_short_round_trip_pairs_by_direction() {
    let r = compute(
        &[of(vec![
            trade("2026-04-01", "OPT", "-3", "900.00", Effect::Opening),
            trade("2026-04-02", "OPT", "3", "-750.00", Effect::Closing),
        ])],
        EOY,
    );
    assert_eq!(r.short_term, amt("150.00"));
    assert_eq!(r.matched_pairs, 1);
    assert_eq!(r.open_cost_basis, Amount::ZERO);
}

/// Partial close, pro-rata: buy 10 for $1,000 (cost $100/unit), sell 4 for
/// $480. P/L = 480 + (−1000 × 4/10) = 480 − 400 = $80. The other 6 units
/// carry $600 of open cost basis.
#[test]
fn a_partial_close_takes_a_pro_rata_share_of_the_opening_cash() {
    let r = compute(
        &[of(vec![
            trade("2026-05-01", "ABC", "10", "-1000.00", Effect::Opening),
            trade("2026-05-03", "ABC", "-4", "480.00", Effect::Closing),
        ])],
        EOY,
    );
    assert_eq!(r.short_term, amt("80.00"));
    assert_eq!(r.matched_pairs, 1);
    assert_eq!(r.open_cost_basis, amt("600.00"));
}

/// FIFO across lots: two opens (10 @ $1,000; 10 @ $1,200), one close of 15.
/// Matched opening cash = −1000 (all of lot 1) + −1200×5/10 = −1600;
/// close cash +1,950 → P/L $350. Lot 2 keeps 5 units / $600 basis.
/// The close consumed two lots → two matched pairs.
#[test]
fn fifo_consumes_the_oldest_lot_first_across_lots() {
    let r = compute(
        &[of(vec![
            trade("2026-06-01", "FIF", "10", "-1000.00", Effect::Opening),
            trade("2026-06-02", "FIF", "10", "-1200.00", Effect::Opening),
            trade("2026-06-05", "FIF", "-15", "1950.00", Effect::Closing),
        ])],
        EOY,
    );
    assert_eq!(r.short_term, amt("350.00"));
    assert_eq!(r.matched_pairs, 2);
    assert_eq!(r.open_cost_basis, amt("600.00"));
}

/// Sub-cent pro-rata never drifts: 3 units for $1.00, closed one at a
/// time. Shares round to 33+33+34 cents (the remainder lands on the last
/// take because the final take uses the lot's remaining cash), so the
/// total P/L is exactly the full cash-flow sum.
#[test]
fn pro_rata_rounding_reconciles_exactly_over_a_consumed_lot() {
    let r = compute(
        &[of(vec![
            trade("2026-07-01", "PEN", "3", "-1.00", Effect::Opening),
            trade("2026-07-02", "PEN", "-1", "0.50", Effect::Closing),
            trade("2026-07-03", "PEN", "-1", "0.50", Effect::Closing),
            trade("2026-07-06", "PEN", "-1", "0.50", Effect::Closing),
        ])],
        EOY,
    );
    // 1.50 in − 1.00 out = 0.50, to the cent.
    assert_eq!(r.short_term, amt("0.50"));
    assert_eq!(r.open_cost_basis, Amount::ZERO);
}

/// A close with NO matched opening (position predates the year) is
/// excluded — its P/L is not computable — counted, and warned.
#[test]
fn an_unmatched_close_is_excluded_counted_and_warned() {
    let r = compute(
        &[of(vec![trade(
            "2026-02-02",
            "OLD",
            "-5",
            "700.00",
            Effect::Closing,
        )])],
        EOY,
    );
    assert_eq!(r.short_term, Amount::ZERO);
    assert_eq!(r.unmatched_closes, 1);
    assert_eq!(r.excluded_cash_flow, amt("700.00"));
    let w = r
        .warnings
        .iter()
        .find(|w| w.code == "realized_unmatched_closes")
        .expect("the exclusion is named");
    assert!(w.message.contains("$700.00"), "{}", w.message);
    assert!(w.message.contains("EXCLUDED"), "{}", w.message);
}

/// A PARTIALLY matched close realizes only the matched share; the
/// unmatched share of its cash is excluded and the close counts as
/// unmatched. Open 4 @ −400; close 10 for +1,500 → matched share
/// 1500×4/10 = 600, P/L = 600 − 400 = $200; $900 excluded.
#[test]
fn a_partially_matched_close_splits_matched_from_excluded() {
    let r = compute(
        &[of(vec![
            trade("2026-03-01", "MIX", "4", "-400.00", Effect::Opening),
            trade("2026-03-04", "MIX", "-10", "1500.00", Effect::Closing),
        ])],
        EOY,
    );
    assert_eq!(r.short_term, amt("200.00"));
    assert_eq!(r.unmatched_closes, 1);
    assert_eq!(r.excluded_cash_flow, amt("900.00"));
    assert_eq!(r.open_cost_basis, Amount::ZERO);
}

/// Sign-convention validation: a CLOSING row whose negative quantity comes
/// with NEGATIVE cash (a sell that somehow took cash away) contradicts the
/// convention — excluded and warned, never mis-signed into the total.
#[test]
fn a_sign_violation_is_excluded_and_warned_not_mis_signed() {
    let r = compute(
        &[of(vec![
            trade("2026-08-01", "BAD", "10", "-1000.00", Effect::Opening),
            trade("2026-08-02", "BAD", "-10", "-1250.00", Effect::Closing),
        ])],
        EOY,
    );
    assert_eq!(r.sign_violations, 1);
    // The violating close never matched, so the lot stays open.
    assert_eq!(r.short_term, Amount::ZERO);
    assert_eq!(r.open_cost_basis, amt("1000.00"));
    assert_eq!(r.excluded_cash_flow, amt("-1250.00"));
    assert!(r
        .warnings
        .iter()
        .any(|w| w.code == "realized_sign_violations"));
}

/// A worthless-expiration close (zero cash) passes the sign check and
/// realizes the full loss of its opening cost.
#[test]
fn a_zero_cash_close_is_a_valid_worthless_expiration() {
    let r = compute(
        &[of(vec![
            trade("2026-08-10", "EXP", "2", "-300.00", Effect::Opening),
            trade("2026-08-21", "EXP", "-2", "0.00", Effect::Closing),
        ])],
        EOY,
    );
    assert_eq!(r.short_term, amt("-300.00"));
    assert_eq!(r.sign_violations, 0);
}

/// Non-VALID rows are skipped and counted — a canceled trade must not
/// open a lot or realize anything.
#[test]
fn non_valid_rows_are_skipped_and_counted() {
    let mut canceled = trade("2026-09-01", "CXL", "10", "-1000.00", Effect::Opening);
    canceled.valid = false;
    let r = compute(
        &[of(vec![
            canceled,
            trade("2026-09-02", "CXL", "10", "-1000.00", Effect::Opening),
            trade("2026-09-03", "CXL", "-10", "1100.00", Effect::Closing),
        ])],
        EOY,
    );
    assert_eq!(r.skipped_invalid, 1);
    assert_eq!(r.trades, 2, "the skipped row is not a considered trade");
    assert_eq!(r.short_term, amt("100.00"));
    assert!(r.warnings.iter().any(|w| w.code == "realized_invalid_rows"));
}

/// Symbols never cross-match, and neither do providers: the same symbol at
/// two brokerages is two positions.
#[test]
fn matching_is_per_symbol_and_per_provider() {
    let a = of(vec![trade(
        "2026-10-01",
        "SPY",
        "1",
        "-500.00",
        Effect::Opening,
    )]);
    let mut b = of(vec![trade(
        "2026-10-02",
        "SPY",
        "-1",
        "520.00",
        Effect::Closing,
    )]);
    b.provider = "rhd".into();
    let r = compute(&[a, b], EOY);
    // The rhd close has no rhd lot — unmatched, not matched to schw's.
    assert_eq!(r.unmatched_closes, 1);
    assert_eq!(r.short_term, Amount::ZERO);
    assert_eq!(r.open_cost_basis, amt("500.00"));
    assert_eq!(r.providers, vec!["schw", "rhd"]);
}

/// Rows arrive date-sorted even when the input is shuffled (stable sort by
/// date), so a same-file ordering quirk cannot close before it opens.
#[test]
fn rows_are_ordered_by_date_before_matching() {
    let r = compute(
        &[of(vec![
            trade("2026-11-05", "ORD", "-10", "1100.00", Effect::Closing),
            trade("2026-11-02", "ORD", "10", "-1000.00", Effect::Opening),
        ])],
        EOY,
    );
    assert_eq!(r.short_term, amt("100.00"));
    assert_eq!(r.unmatched_closes, 0);
}

fn infer(date: &str, sym: &str, qty: &str, net: &str) -> Trade {
    Trade {
        effect: Effect::Infer,
        signing: CashSigning::DerivedAtLift,
        ..trade(date, sym, qty, net, Effect::Opening)
    }
}

fn flat_warning(r: &RealizedYtd) -> Option<&Warning> {
    r.warnings
        .iter()
        .find(|w| w.code == "realized_flat_open_lots")
}

/// A date-only feed can list a closing sell before the same-day buy it
/// closes (and a buy-to-close before the same-day write). The close
/// waits for its opening: no unmatched close, no open lot, and each
/// round trip realizes its own cash flows.
#[test]
fn a_same_day_close_listed_before_its_opening_waits_for_it() {
    let r = compute(
        &[of(vec![
            trade("2026-04-01", "LNG", "-2", "260.00", Effect::Closing),
            trade("2026-04-01", "LNG", "2", "-200.00", Effect::Opening),
            trade("2026-04-02", "SHT", "1", "-40.00", Effect::Closing),
            trade("2026-04-02", "SHT", "-1", "100.00", Effect::Opening),
        ])],
        EOY,
    );
    assert_eq!(r.unmatched_closes, 0);
    assert!(r.open_lots.is_empty(), "{:?}", r.open_lots);
    assert_eq!(r.open_cost_basis, Amount::ZERO);
    assert_eq!(r.short_term, amt("120.00"), "60 long + 60 short");
    let gains: Vec<(&str, bool, Amount)> = r
        .pairs
        .iter()
        .map(|p| (p.symbol.as_str(), p.short_sale, p.gain()))
        .collect();
    assert_eq!(
        gains,
        vec![("LNG", false, amt("60.00")), ("SHT", true, amt("60.00"))]
    );
    assert!(flat_warning(&r).is_none());
}

/// The wait's decision table, row by row: (effect, quantity,
/// available in the direction it would close) → waits.
#[test]
fn must_wait_decides_by_effect_and_cover() {
    const M: i64 = 1_000_000;
    let rows = [
        (Effect::Opening, -2 * M, 0, false),
        (Effect::Opening, 2 * M, 0, false),
        (Effect::Closing, -2 * M, 0, true),
        (Effect::Closing, -2 * M, M, true),
        (Effect::Closing, -2 * M, 2 * M, false),
        (Effect::Closing, 2 * M, 0, true),
        (Effect::Closing, 2 * M, 3 * M, false),
        (Effect::Infer, -2 * M, 0, true),
        (Effect::Infer, -2 * M, M, true),
        (Effect::Infer, -2 * M, 2 * M, false),
        (Effect::Infer, 2 * M, 0, false),
        (Effect::Infer, 2 * M, M, true),
        // An expiration, already signed against the side held, waits
        // like a declared close.
        (Effect::Expiration, -2 * M, 0, true),
        (Effect::Expiration, 2 * M, M, true),
        (Effect::Expiration, 2 * M, 2 * M, false),
    ];
    for (effect, quantity, available, waits) in rows {
        assert_eq!(
            must_wait(effect, quantity, available),
            waits,
            "{effect:?} {quantity} against {available}"
        );
    }
}

/// A later row the replay will exclude supplies no lot, so a close does
/// not wait for it: a raw buy whose cash has its own sign is a sign
/// violation, and the close before it stays in place and unmatched.
#[test]
fn an_excluded_row_supplies_no_lot() {
    let r = compute(
        &[of(vec![
            trade("2026-03-02", "SGN", "1", "-100.00", Effect::Opening),
            trade("2026-03-05", "SGN", "-2", "260.00", Effect::Closing),
            trade("2026-03-05", "SGN", "-1", "125.00", Effect::Closing),
            trade("2026-03-05", "SGN", "1", "100.00", Effect::Opening),
        ])],
        EOY,
    );
    assert_eq!(r.sign_violations, 1);
    // In feed order, the 2-share sale takes the only lot.
    assert_eq!(r.pairs.len(), 1);
    assert_eq!(r.pairs[0].close_cash, amt("130.00"));
    assert_eq!(r.unmatched_closes, 2);
}

/// A close the book can only partly cover waits too, and then takes the
/// older lot first: FIFO is unchanged by the wait.
#[test]
fn a_partly_covered_same_day_close_waits_and_stays_fifo() {
    let r = compute(
        &[of(vec![
            trade("2026-03-02", "ABC", "1", "-100.00", Effect::Opening),
            trade("2026-03-05", "ABC", "-3", "450.00", Effect::Closing),
            trade("2026-03-05", "ABC", "2", "-260.00", Effect::Opening),
        ])],
        EOY,
    );
    assert_eq!(r.unmatched_closes, 0);
    assert!(r.open_lots.is_empty());
    let opened: Vec<&str> = r.pairs.iter().map(|p| p.opened.as_str()).collect();
    assert_eq!(opened, vec!["2026-03-02", "2026-03-05"]);
    assert_eq!(r.short_term, amt("90.00"));
}

/// A day that flips a contract from long to short, listed with both
/// closes first: each close takes a lot of its own direction, though
/// the replay holds a long and a short lot at once on the way.
#[test]
fn a_same_day_flip_listed_out_of_order_pairs_by_direction() {
    let r = compute(
        &[of(vec![
            trade("2026-05-01", "FLP", "-1", "130.00", Effect::Closing),
            trade("2026-05-01", "FLP", "1", "-50.00", Effect::Closing),
            trade("2026-05-01", "FLP", "1", "-100.00", Effect::Opening),
            trade("2026-05-01", "FLP", "-1", "80.00", Effect::Opening),
        ])],
        EOY,
    );
    assert_eq!(r.unmatched_closes, 0);
    assert!(r.open_lots.is_empty(), "{:?}", r.open_lots);
    assert_eq!(r.short_term, amt("60.00"), "30 long + 30 short");
}

/// An undeclared sell listed before the same-day buy closes it rather
/// than opening a short beside a long.
#[test]
fn an_undeclared_sell_before_the_same_day_buy_does_not_open_a_short() {
    let r = compute(
        &[of(vec![
            infer("2026-06-01", "EQ", "-10", "1100.00"),
            infer("2026-06-01", "EQ", "10", "-1000.00"),
        ])],
        EOY,
    );
    assert!(r.open_lots.is_empty(), "{:?}", r.open_lots);
    assert_eq!(r.short_term, amt("100.00"));
    assert!(!r.pairs[0].short_sale, "a long round trip, not a short");
}

/// Genuine shorts still open: a declared opening sell with no long, and
/// an undeclared sell with no buy that day, each open a short that a
/// later buy covers; an undeclared sell with nothing held at the end of
/// its day stays an open short.
#[test]
fn genuine_short_sales_still_open_shorts() {
    let r = compute(
        &[of(vec![
            trade("2026-07-01", "WRT", "-1", "300.00", Effect::Opening),
            trade("2026-07-02", "WRT", "1", "-120.00", Effect::Closing),
            infer("2026-07-01", "SHS", "-5", "900.00"),
            infer("2026-07-03", "SHS", "5", "-750.00"),
            infer("2026-07-10", "OPN", "-2", "400.00"),
        ])],
        EOY,
    );
    assert_eq!(r.unmatched_closes, 0);
    assert!(r.pairs.iter().all(|p| p.short_sale));
    assert_eq!(r.short_term, amt("330.00"), "180 + 150");
    assert_eq!(r.open_lots.len(), 1);
    assert!(r.open_lots[0].short);
    assert_eq!(r.open_lots[0].symbol, "OPN");
    assert_eq!(r.open_lots[0].cost, amt("-400.00"));
    assert!(flat_warning(&r).is_none(), "OPN does not net to zero");
}

/// When every row of a day carries an execution time, the day follows
/// it rather than the feed's order: the sale takes the lot bought first.
#[test]
fn execution_times_order_the_day() {
    // Keys as the lifts write them: a later local time in another zone
    // can be the earlier instant.
    let at = |time: &str, mut t: Trade| {
        t.time = crate::core::time::utc_instant(&format!("{}T{time}", t.date));
        t
    };
    let r = compute(
        &[of(vec![
            at("10:00:00Z", infer("2026-08-03", "TMD", "1", "-200.00")),
            at(
                "05:30:00.5-04:00",
                infer("2026-08-03", "TMD", "1", "-100.00"),
            ),
            at("11:00:00Z", infer("2026-08-03", "TMD", "-1", "150.00")),
        ])],
        EOY,
    );
    assert_eq!(r.short_term, amt("50.00"), "sold the 100.00 lot");
    assert_eq!(r.open_lots[0].cost, amt("200.00"));
}

/// The year-end self-check: an instrument whose year nets to zero with
/// nothing carried in, yet holds a lot at the end, is counted per
/// provider in generic words. A close dated a day before its opening
/// is beyond the same-day wait, so it is what the check catches.
#[test]
fn a_flat_instrument_left_holding_lots_is_named() {
    let mut source = of(vec![
        trade("2026-09-01", "BAD", "-1", "120.00", Effect::Closing),
        trade("2026-09-02", "BAD", "1", "-100.00", Effect::Opening),
        trade("2026-09-03", "GUD", "1", "-100.00", Effect::Opening),
    ]);
    source.history = Some(LotHistory {
        year: 2026,
        earlier: Vec::new(),
        gap: HistoryGap {
            year: 2025,
            cause: GapCause::Missing,
        },
        later: Vec::new(),
        next_year: NextYear::Missing,
        holdings: Holdings::Unverified(UnverifiedReason::NoCapture),
        feed_gaps: Vec::new(),
        earlier_wash_only: Vec::new(),
        later_wash_only: Vec::new(),
    });
    let r = compute(&[source], EOY);
    assert_eq!(r.history[0].flat_with_open_lots, 1, "GUD is not flat");
    let w = flat_warning(&r).expect("named");
    assert!(w.message.contains("(schw: 1)"), "{}", w.message);
    assert!(!w.message.contains("BAD"), "generic text: {}", w.message);
}

/// The shuffled-day property: books of same-day round trips — longs and
/// shorts, declared and undeclared, partial closes, flips — give the
/// same figure, no unmatched close and an empty book however each day's
/// rows are ordered, and the pairs (the Form 8949 rows) sum to the
/// figure to the cent.
#[test]
fn shuffled_intraday_order_never_changes_the_result() {
    let mut seed: u64 = 0xda7e;
    let mut next = |n: u64| {
        seed ^= seed << 13;
        seed ^= seed >> 7;
        seed ^= seed << 17;
        seed % n
    };
    const SYMBOLS: [&str; 3] = ["AAA", "BBB", "AAA 2027-01-15 call 50.00"];
    let (mut reordered, mut flips, mut partials) = (0, 0, 0);
    for _ in 0..400 {
        // A provider declares effects or it does not, so each symbol is
        // one or the other for the whole book.
        let declares = [next(2) == 0, next(2) == 0, next(2) == 0];
        let mut days: Vec<Vec<Trade>> = Vec::new();
        let mut expected = Amount::ZERO;
        for day in 1..=1 + next(6) {
            let date = format!("2026-03-{day:02}");
            let mut rows = Vec::new();
            let mut dirs: BTreeMap<&str, BTreeSet<i64>> = BTreeMap::new();
            for _ in 0..1 + next(4) {
                let pick = next(3) as usize;
                let symbol = SYMBOLS[pick];
                // A declared round trip may run either way; an
                // undeclared one is long (its sell, with a buy that
                // day, never opens a short).
                let declared = declares[pick];
                let dir: i64 = if declared && next(2) == 0 { -1 } else { 1 };
                dirs.entry(symbol).or_default().insert(dir);
                let qty = 1 + next(5) as i64;
                let open_cash = (50 + next(100) as i64) * 100 * qty;
                let close_cash = (50 + next(100) as i64) * 100 * qty;
                expected += Amount::from_cents(dir * (close_cash - open_cash));
                let (open_effect, close_effect) = if declared {
                    (Effect::Opening, Effect::Closing)
                } else {
                    (Effect::Infer, Effect::Infer)
                };
                let row = |q: i64, cash: i64, effect: Effect| Trade {
                    date: date.clone(),
                    time: None,
                    symbol: symbol.into(),
                    quantity: q * 1_000_000,
                    net_amount: Amount::from_cents(cash),
                    effect,
                    valid: true,
                    expires: symbol.contains("call").then(|| "2027-01-15".to_string()),
                    signing: CashSigning::Raw,
                    delivery: None,
                    account: None,
                    transfer: None,
                    split: None,
                    restated: None,
                    lot: None,
                };
                rows.push(row(dir * qty, -dir * open_cash, open_effect));
                // Closed in one piece or two.
                let first = if qty > 1 && next(2) == 0 {
                    partials += 1;
                    1 + next(qty as u64 - 1) as i64
                } else {
                    qty
                };
                let first_cash = close_cash * first / qty;
                rows.push(row(-dir * first, dir * first_cash, close_effect));
                if first < qty {
                    rows.push(row(
                        -dir * (qty - first),
                        dir * (close_cash - first_cash),
                        close_effect,
                    ));
                }
            }
            flips += dirs.values().filter(|d| d.len() > 1).count();
            days.push(rows);
        }
        let in_order: Vec<Trade> = days.iter().flatten().cloned().collect();
        let baseline = compute(&[of(in_order.clone())], EOY);
        let mut shuffled = Vec::new();
        for mut rows in days {
            for i in (1..rows.len()).rev() {
                rows.swap(i, next(i as u64 + 1) as usize);
            }
            shuffled.extend(rows);
        }
        reordered += usize::from(
            shuffled
                .iter()
                .zip(&in_order)
                .any(|(a, b)| a.quantity != b.quantity || a.symbol != b.symbol),
        );
        for r in [&baseline, &compute(&[of(shuffled.clone())], EOY)] {
            let figure: Amount = r.pairs.iter().map(Pair::gain).sum();
            assert_eq!(figure, r.short_term + r.long_term, "{shuffled:?}");
            assert_eq!(r.short_term + r.long_term, expected, "{shuffled:?}");
            assert_eq!(r.unmatched_closes, 0, "{shuffled:?}");
            assert!(r.open_lots.is_empty(), "{shuffled:?}: {:?}", r.open_lots);
            assert_eq!(r.open_cost_basis, Amount::ZERO);
            assert!(flat_warning(r).is_none());
        }
    }
    // The generator must reach the cases the wait exists for.
    assert!(reordered > 300, "{reordered}");
    assert!(flips > 50, "{flips}");
    assert!(partials > 100, "{partials}");
}

/// The standing scope warnings are always present, and the parse-level
/// counts (non-TRADE, malformed, unreadable source payloads) surface as
/// warnings when non-zero.
#[test]
fn scope_and_parse_count_warnings_are_named() {
    let mut source = of(vec![
        trade("2026-03-02", "XYZ", "10", "-1000.00", Effect::Opening),
        trade("2026-03-09", "XYZ", "-10", "1250.00", Effect::Closing),
    ]);
    source.non_trade_rows = 3;
    source.malformed_rows = 2;
    source.unreadable_sources = 1;
    let r = compute(&[source], EOY);
    let codes: Vec<&str> = r.warnings.iter().map(|w| w.code.as_str()).collect();
    assert!(codes.contains(&"realized_wash_sales"));
    assert!(codes.contains(&"realized_scope"));
    assert!(codes.contains(&"realized_non_trade_rows"));
    assert!(codes.contains(&"realized_malformed_rows"));
    assert!(
        codes.contains(&"realized_unreadable_capture"),
        "a whole unreadable payload must be named, not silently absent"
    );
    let scope = r
        .warnings
        .iter()
        .find(|w| w.code == "realized_scope")
        .unwrap();
    assert!(scope.message.contains("schw"), "{}", scope.message);
    assert!(
        scope.message.contains("long-term when held more than"),
        "{}",
        scope.message
    );
}

/// The divergence rail: a scenario figure that disagrees with the computed
/// one is named; an agreeing one is not.
#[test]
fn scenario_divergence_is_warned_only_when_figures_differ() {
    let mut r = compute(
        &[of(vec![
            trade("2026-03-02", "XYZ", "10", "-1000.00", Effect::Opening),
            trade("2026-03-09", "XYZ", "-10", "1250.00", Effect::Closing),
        ])],
        EOY,
    );
    r.note_scenario_figure(amt("250.00"), amt("5000.00"));
    assert!(
        !r.warnings
            .iter()
            .any(|w| w.code == "realized_scenario_divergence"),
        "no long-term trades: a hand long_term_gains is not compared"
    );
    r.note_scenario_figure(amt("999.00"), Amount::ZERO);
    let w = r
        .warnings
        .iter()
        .find(|w| w.code == "realized_scenario_divergence")
        .expect("a diverging figure is named");
    assert!(w.message.contains("$999.00"), "{}", w.message);
    assert!(w.message.contains("$250.00"), "{}", w.message);
}

/// A trade with an expiry, provider-signed cash (the rhd option shape).
pub(super) fn option_trade(
    date: &str,
    symbol: &str,
    qty: &str,
    net: &str,
    effect: Effect,
    expires: &str,
) -> Trade {
    Trade {
        date: date.into(),
        time: None,
        symbol: symbol.into(),
        quantity: parse_qty(qty).unwrap(),
        net_amount: amt(net),
        effect,
        valid: true,
        expires: Some(expires.into()),
        signing: CashSigning::DerivedAtLift,
        delivery: None,
        account: None,
        transfer: None,
        split: None,
        restated: None,
        lot: None,
    }
}

/// Effect inference (rhd equities declare only buy/sell): a buy with no
/// open lot opens; a sell against it closes; a sell-first opens a short
/// that a later buy closes. Totals match the declared-effect equivalent.
#[test]
fn effect_is_inferred_from_the_running_position() {
    let infer = |date: &str, sym: &str, qty: &str, net: &str| Trade {
        effect: Effect::Infer,
        signing: CashSigning::DerivedAtLift,
        delivery: None,
        account: None,
        transfer: None,
        split: None,
        restated: None,
        lot: None,
        ..trade(date, sym, qty, net, Effect::Opening)
    };
    let r = compute(
        &[of(vec![
            infer("2026-03-02", "LNG", "10", "-1001.00"), // buy → opens
            infer("2026-03-09", "LNG", "-10", "1249.00"), // sell → closes
            infer("2026-04-01", "SHT", "-5", "900.00"),   // sell → opens short
            infer("2026-04-03", "SHT", "5", "-750.00"),   // buy → closes it
        ])],
        EOY,
    );
    assert_eq!(r.short_term, amt("398.00"), "248 long + 150 short");
    assert_eq!(r.matched_pairs, 2);
    assert_eq!(r.open_cost_basis, Amount::ZERO);
}

/// Provider-signed rows skip the raw quantity-opposes-cash check: a tiny
/// sell whose fees exceed its proceeds (negative cash on a sell) is NOT a
/// sign violation — the derivation was validated at lift time.
#[test]
fn provider_signed_rows_bypass_the_raw_sign_check() {
    let mut sell = trade("2026-05-02", "DUST", "-1", "-0.01", Effect::Infer);
    sell.signing = CashSigning::DerivedAtLift; // fees exceeded the proceeds
    let mut buy = trade("2026-05-01", "DUST", "1", "-1.00", Effect::Infer);
    buy.signing = CashSigning::DerivedAtLift;
    let r = compute(&[of(vec![buy, sell])], EOY);
    assert_eq!(r.sign_violations, 0);
    assert_eq!(r.short_term, amt("-1.01"));
}

/// The unresolved-options rail: an open option lot PAST expiry leaves
/// short_term and the carried basis, landing in unresolved_options (the
/// would-be worthless-expiry P/L — a gain for the short/credit lot) with
/// the events-feed gap named; an unexpired lot stays ordinary open basis.
#[test]
fn expired_open_option_lots_are_unresolved_not_realized() {
    let r = compute(
        &[of(vec![
            // Short call expired 02-20, never closed: +150 credit held.
            option_trade(
                "2026-02-01",
                "UND 2026-02-20 call 50.00",
                "-1",
                "150.00",
                Effect::Opening,
                "2026-02-20",
            ),
            // Long put still ALIVE at as_of: ordinary open basis.
            option_trade(
                "2026-08-01",
                "UND 2026-12-18 put 40.00",
                "1",
                "-80.00",
                Effect::Opening,
                "2026-12-18",
            ),
        ])],
        "2026-08-24",
    );
    assert_eq!(r.short_term, Amount::ZERO, "nothing realized");
    assert_eq!(r.unresolved_options, amt("150.00"));
    assert_eq!(r.unresolved_option_lots, 1);
    assert_eq!(r.open_cost_basis, amt("80.00"), "the live put only");
    let w = r
        .warnings
        .iter()
        .find(|w| w.code == "realized_unresolved_options")
        .expect("the resolution gap is named");
    // Data-worded: the ENGINE names the missing capability, never a
    // provider (the adapter's caveat channel carries provider specifics).
    assert!(
        w.message
            .contains("no expiration, exercise or assignment event"),
        "{}",
        w.message
    );
    assert!(w.message.contains("EXCLUDED"), "{}", w.message);
    assert!(w.message.contains("assignment"), "{}", w.message);
    assert!(
        !w.message.contains("robinhood"),
        "the pure engine stays provider-agnostic: {}",
        w.message
    );
}

/// Rule-apportioned multi-leg orders and unknown-state rows fold in from
/// the lift counts: each is named, and the estimate is not unresolved
/// premium (its legs trade on their contracts). The adapter's caveat
/// rides the unresolved warning.
#[test]
fn lift_level_estimate_and_unknown_state_counts_surface() {
    let mut source = of(vec![
        trade("2026-03-02", "XYZ", "10", "-1000.00", Effect::Opening),
        trade("2026-03-09", "XYZ", "-10", "1250.00", Effect::Closing),
        option_trade(
            "2026-04-01",
            "XYZ 2026-05-15 call 20.00",
            "-1",
            "150.00",
            Effect::Opening,
            "2026-05-15",
        ),
    ]);
    source.leg_estimates.insert(
        LegEstimateCause::NoFills,
        LegEstimateTally {
            orders: 2,
            premium: amt("65.00"),
        },
    );
    source.leg_estimates.insert(
        LegEstimateCause::OffPremium,
        LegEstimateTally {
            orders: 1,
            premium: amt("10.00"),
        },
    );
    source.leg_estimate_note = Some("provider-x splits by its rule".into());
    source.unknown_state_rows = 2;
    source.unexecuted_rows = 5; // legitimately empty; counted, not warned
    source.caveat = Some("provider-x lacks its events feed".into());
    let r = compute(&[source], EOY);
    assert_eq!(r.short_term, amt("250.00"));
    assert_eq!(r.unresolved_options, amt("150.00"), "the lapsed short only");
    assert_eq!(r.unresolved_option_lots, 1);
    let message = |code: &str| {
        r.warnings
            .iter()
            .find(|w| w.code == code)
            .unwrap_or_else(|| panic!("{code} is named"))
            .message
            .clone()
    };
    let estimated = message("realized_option_legs_estimated");
    assert!(
        estimated.contains(
            "schw: 3 order(s), $75.00 of net premium (no per-leg fills: 2, fills that \
                 miss the order's premium: 1) — provider-x splits by its rule"
        ),
        "per cause, with the adapter's own note: {estimated}"
    );
    assert!(estimated.contains("ESTIMATED"), "{estimated}");
    message("realized_unknown_state");
    let unresolved = message("realized_unresolved_options");
    assert!(!unresolved.contains("roll"), "{unresolved}");
    assert!(
        unresolved.contains("provider-x lacks its events feed"),
        "the adapter's caveat rides the warning: {unresolved}"
    );
}

/// The live-verified provider shape (synthetic figures): an intra-day
/// options round trip on an OCC-style symbol — a CLOSING sell with a
/// NEGATIVE quantity and a POSITIVE net_amount passes validation (opposite
/// signs), the documented convention.
#[test]
fn the_live_verified_provider_shape_passes_the_sign_check() {
    let r = compute(
        &[of(vec![
            trade(
                "2026-08-19",
                "QQQ  260819C00500000",
                "400",
                "-40000.00",
                Effect::Opening,
            ),
            trade(
                "2026-08-19",
                "QQQ  260819C00500000",
                "-400",
                "40400.00",
                Effect::Closing,
            ),
        ])],
        EOY,
    );
    assert_eq!(r.sign_violations, 0);
    assert_eq!(r.short_term, amt("400.00"));
}

/// The recognizer: index roots count only for options (an SPX-named
/// equity is not an index option), futures by the `/` convention, and
/// ETF / leveraged-ETF options stay equity options.
#[test]
fn section_1256_kind_recognizes_index_options_and_futures_only() {
    use Section1256Kind::*;
    let k = section_1256_kind;
    assert_eq!(k("SPX 2026-12-18 call 5000.00", true), Some(IndexOption));
    assert_eq!(k("SPXW 2026-10-02 put 4800.00", true), Some(IndexOption));
    assert_eq!(k("xsp 2026-10-02 put 480.00", true), Some(IndexOption));
    assert_eq!(
        k(
            "NDX [NDX 2026-10-16 call 100.00 x1 | NDX 2026-10-16 call 110.00 x1]",
            true
        ),
        Some(IndexOption),
        "a strategy key reads by its chain"
    );
    assert_eq!(
        k("SPX", false),
        None,
        "an index root is § 1256 only as an option"
    );
    assert_eq!(
        k("SPY 2026-12-18 call 500.00", true),
        None,
        "ETF options are equity"
    );
    assert_eq!(k("SPXL 2026-12-18 call 100.00", true), None);
    assert_eq!(k("UVIX 2026-12-18 call 10.00", true), None);
    assert_eq!(k("/ESZ26", false), Some(Future));
    assert_eq!(k("/ESZ26", true), Some(FutureOption));
    assert_eq!(k("./ESZ26C5000", false), Some(FutureOption));
    assert_eq!(k("/", false), None, "a bare slash is no contract");
    assert_eq!(k("AAPL", false), None);
    assert_eq!(k("", true), None);
}

/// § 1256 rows are named per (provider, root, kind) with their rows,
/// closed slices and net, and the net is split 60/40 in the figure.
#[test]
fn section_1256_rows_are_detected_and_split_60_40() {
    let exp = "2026-12-18";
    let spx = "SPX 2026-12-18 call 5000.00";
    let xsp = "XSP 2026-12-18 put 500.00";
    let src = ProviderTrades {
        provider: "rhd".into(),
        trades: vec![
            option_trade("2026-03-02", spx, "1", "-500.00", Effect::Opening, exp),
            option_trade("2026-03-09", spx, "-1", "800.00", Effect::Closing, exp),
            option_trade("2026-04-01", xsp, "-1", "120.00", Effect::Opening, exp),
            trade("2026-05-01", "AAPL", "10", "-1000.00", Effect::Opening),
            trade("2026-05-02", "AAPL", "-10", "1100.00", Effect::Closing),
        ],
        section_1256_non_trade: vec![Instrument {
            symbol: "SPXW 2026-02-20 put 4000.00".into(),
            is_option: true,
        }],
        ..ProviderTrades::default()
    };
    let r = compute(&[src], "2026-09-01");
    assert_eq!(r.short_term, amt("220.00"), "40% of 300 SPX + 100 AAPL");
    assert_eq!(r.long_term, amt("180.00"), "60% of 300 SPX");
    let s = &r.section_1256;
    assert_eq!(s.trade_rows, 3);
    assert_eq!(s.non_trade_rows, 1);
    assert_eq!(s.matched_pl, amt("300.00"));
    assert_eq!((s.long_term, s.short_term), (amt("180.00"), amt("120.00")));
    assert_eq!(s.open_lots, 1, "the XSP short is open, not yet expired");
    assert_eq!(s.open_basis, amt("-120.00"), "a written option's premium");
    let roots: Vec<(&str, usize, usize, usize, Amount)> = s
        .instruments
        .iter()
        .map(|i| {
            (
                i.root.as_str(),
                i.trade_rows,
                i.non_trade_rows,
                i.pairs,
                i.pl,
            )
        })
        .collect();
    assert_eq!(
        roots,
        vec![
            ("SPX", 2, 0, 1, amt("300.00")),
            ("SPXW", 0, 1, 0, Amount::ZERO),
            ("XSP", 1, 0, 0, Amount::ZERO)
        ]
    );
    let w = r
        .warnings
        .iter()
        .find(|w| w.code == "realized_section_1256")
        .expect("the § 1256 warning fires");
    for needle in [
        "SPX (broad-based index option, rhd: 2 trade row(s); net $300.00 on 1 closed \
             slice(s))",
        "XSP",
        "60% long-term ($180.00) / 40% short-term ($120.00)",
        "§ 1256(f)(5)",
        "1 § 1256 lot(s) are open at capture end, carried as untaxed basis ($-120.00)",
        "NOT modeled",
    ] {
        assert!(w.message.contains(needle), "{needle}: {}", w.message);
    }
    assert!(
        w.message.contains("1 expiry/assignment row(s)"),
        "{}",
        w.message
    );
    let scope = r
        .warnings
        .iter()
        .find(|w| w.code == "realized_scope")
        .unwrap();
    assert!(
        scope.message.contains("§ 1256 contracts DO appear"),
        "{}",
        scope.message
    );
}

/// No § 1256 instrument: no warning, and the scope says so — the negative
/// answer is stated, not implied by an absence.
#[test]
fn no_section_1256_rows_is_stated_in_the_scope() {
    let r = compute(
        &[of(vec![
            trade("2026-05-01", "SPY", "10", "-1000.00", Effect::Opening),
            trade("2026-05-02", "SPY", "-10", "1100.00", Effect::Closing),
        ])],
        EOY,
    );
    assert!(r.section_1256.instruments.is_empty());
    assert!(!r.warnings.iter().any(|w| w.code == "realized_section_1256"));
    let scope = r
        .warnings
        .iter()
        .find(|w| w.code == "realized_scope")
        .unwrap();
    assert!(
        scope.message.contains("no § 1256 contract"),
        "{}",
        scope.message
    );
}

/// A long-held lot's loss washes too, and the warning then says the figure
/// raised is the sale's own term, not the short-term one.
#[test]
fn a_washed_long_term_loss_names_its_own_term() {
    let r = compute(
        &[of(vec![
            trade("2025-01-02", "LTW", "10", "-1000.00", Effect::Opening),
            trade("2026-03-02", "LTW", "-10", "800.00", Effect::Closing),
            trade("2026-03-10", "LTW", "10", "-810.00", Effect::Opening),
        ])],
        EOY,
    );
    assert_eq!(r.pairs[0].term, Term::Long);
    assert!(!r.pairs[0].wash_disallowed.is_zero());
    let w = r
        .warnings
        .iter()
        .find(|w| w.code == "realized_wash_sales")
        .expect("the wash is named");
    assert!(
        w.message
            .contains("RAISED the figure of each disallowed sale's term"),
        "{}",
        w.message
    );
    // A short-term wash keeps the short-term wording.
    let r = compute(
        &[of(vec![
            trade("2026-01-02", "STW", "10", "-1000.00", Effect::Opening),
            trade("2026-03-02", "STW", "-10", "800.00", Effect::Closing),
            trade("2026-03-10", "STW", "10", "-810.00", Effect::Opening),
        ])],
        EOY,
    );
    let w = r
        .warnings
        .iter()
        .find(|w| w.code == "realized_wash_sales")
        .expect("the wash is named");
    assert!(
        w.message.contains("RAISED the short-term figure"),
        "{}",
        w.message
    );
}

/// A non-flat account's cash-check line names every term of the expected
/// figure, the lot cash transfers moved among them when any did.
#[test]
fn the_cash_check_line_names_the_transfer_term() {
    let mut check = CashCheck {
        realized: amt("100.00"),
        net_cash: amt("300.00"),
        carried: amt("-50.00"),
        held: amt("40.00"),
        transferred: amt("-20.00"),
        flat: false,
        unresolved_lots: 0,
        unresolved_cash: Amount::ZERO,
        unmatched_closes: 0,
        unmatched_cash: Amount::ZERO,
    };
    assert_eq!(check.expected(), amt("190.00"));
    let line = cash_check_line("schw", &check);
    assert!(line.contains("against an expected $190.00"), "{line}");
    assert!(
        line.contains("plus the lot cash transfers moved in, net of what they moved out, $-20.00"),
        "{line}"
    );
    check.transferred = Amount::ZERO;
    assert!(!cash_check_line("schw", &check).contains("transfers"));
}

/// The unmatched-closes warning names only their own excluded cash; a
/// sign-violating row's is excluded too, but is not theirs.
#[test]
fn the_unmatched_closes_name_only_their_own_cash() {
    let r = compute(
        &[of(vec![
            // A close with no lot: unmatched.
            trade("2026-03-02", "UNM", "-10", "700.00", Effect::Closing),
            // A sale whose cash has the buy's sign: a sign violation.
            trade("2026-03-03", "SGN", "-5", "-200.00", Effect::Closing),
        ])],
        EOY,
    );
    assert_eq!(r.unmatched_closes, 1);
    assert_eq!(r.sign_violations, 1);
    assert_eq!(r.unmatched_cash, amt("700.00"));
    assert_eq!(r.excluded_cash_flow, amt("500.00"));
    let w = r
        .warnings
        .iter()
        .find(|w| w.code == "realized_unmatched_closes")
        .expect("named");
    assert!(w.message.contains("$700.00 of closing"), "{}", w.message);
}

/// A provider's caveat rides every account book it splits into, and the
/// unresolved-options warning says it once.
#[test]
fn a_providers_caveat_is_said_once_across_its_books() {
    let mut second = option_trade(
        "2026-02-02",
        "XYZ 2026-03-20 call 50.00",
        "1",
        "-100.00",
        Effect::Opening,
        "2026-03-20",
    );
    second.account = Some("acct-sample-2".into());
    let mut source = of(vec![
        option_trade(
            "2026-02-02",
            "XYZ 2026-03-20 call 50.00",
            "1",
            "-100.00",
            Effect::Opening,
            "2026-03-20",
        ),
        second,
    ]);
    source.caveat = Some("the feed does not post expirations".into());
    let r = compute(&[source], EOY);
    let w = r
        .warnings
        .iter()
        .find(|w| w.code == "realized_unresolved_options")
        .expect("named");
    assert_eq!(
        w.message
            .matches("the feed does not post expirations")
            .count(),
        1,
        "{}",
        w.message
    );
}
