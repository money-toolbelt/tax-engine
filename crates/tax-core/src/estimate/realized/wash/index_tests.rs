use super::*;

/// xorshift64: deterministic, no dependency.
fn rng(mut seed: u64) -> impl FnMut(u64) -> u64 {
    move |n| {
        seed ^= seed << 13;
        seed ^= seed >> 7;
        seed ^= seed << 17;
        seed % n
    }
}

/// A sale's candidates are exactly the openings from its window's first
/// day on that [`replaces`] accepts, in the order the pass visits them,
/// each once.
#[test]
fn a_sales_candidates_are_every_replacement_in_visiting_order() {
    let symbols: [(&str, bool); 9] = [
        ("AAA", false),
        ("BBB", false),
        ("AAA 2026-05-15 call 10.00", true),
        ("AAA 2026-06-19 call 12.50", true),
        ("AAA 2026-05-15 put 10.00", true),
        ("BBB 2026-05-15 call 10.00", true),
        ("AAA [2026-05-15 call 10.00, 2026-05-15 put 10.00]", true),
        ("AAA", true),
        ("BBB 2026-05-15", true),
    ];
    let mut next = rng(0x1d3);
    for _ in 0..200 {
        let opens = (0..next(60))
            .map(|lot| {
                let (symbol, option) = symbols[next(9) as usize];
                OpenEvent {
                    symbol: symbol.into(),
                    option,
                    day: next(90) as i64,
                    direction: 1,
                    lot: lot as usize,
                }
            })
            .collect();
        let log = WashLog {
            opens,
            ..WashLog::default()
        };
        let index = Openings::new(&log);
        for (symbol, option) in symbols {
            let sold = Security::of(symbol, option);
            for (long, identity) in [
                (true, WashIdentity::Exact),
                (false, WashIdentity::Exact),
                (true, WashIdentity::Broad),
                (false, WashIdentity::Broad),
            ] {
                let from_day = next(90) as i64;
                let accepts =
                    |at: &usize| replaces(sold, long, index.security[*at], identity).is_some();
                let first = index.sorted.partition_point(|o| o.day < from_day);
                let want: Vec<usize> = (first..index.sorted.len()).filter(accepts).collect();
                let got: Vec<usize> = index.candidates(sold, long, from_day, identity).collect();
                assert_eq!(got, want, "{symbol} long={long} {identity:?}");
            }
        }
    }
}

/// The identity rules, case by case: the same symbol always; a call
/// bought on stock sold long under both readings; under Broad, the same
/// root and type, and the stock bought after a call sold long.
#[test]
fn the_identity_rules_pair_each_class_as_stated() {
    let stock = ("AAA", false);
    let call = ("AAA 2026-05-15 call 10.00", true);
    let other_call = ("AAA 2026-06-19 call 12.50", true);
    let put = ("AAA 2026-05-15 put 10.00", true);
    let other_put = ("AAA 2026-06-19 put 12.50", true);
    let other_root = ("BBB 2026-05-15 call 10.00", true);
    let strategy = ("AAA [2026-05-15 call 10.00, 2026-05-15 put 10.00]", true);
    let c = SHARES_PER_CONTRACT;
    // (sold, bought, long, exact, broad)
    let cases = [
        (stock, stock, false, Some((1, 1)), Some((1, 1))),
        (strategy, strategy, true, Some((1, 1)), Some((1, 1))),
        (stock, call, true, Some((1, c)), Some((1, c))),
        (stock, call, false, None, None),
        (stock, put, true, None, None),
        (stock, other_root, true, None, None),
        (call, other_call, true, None, Some((1, 1))),
        (put, other_put, false, None, Some((1, 1))),
        (call, put, true, None, None),
        (call, other_root, true, None, None),
        (call, stock, true, None, Some((c, 1))),
        (call, stock, false, None, None),
        (put, stock, true, None, None),
        (strategy, call, true, None, None),
        (call, strategy, true, None, None),
    ];
    for (sold, bought, long, exact, broad) in cases {
        let (sold, bought) = (
            Security::of(sold.0, sold.1),
            Security::of(bought.0, bought.1),
        );
        let label = format!("{} <- {} long={long}", sold.symbol, bought.symbol);
        assert_eq!(
            replaces(sold, long, bought, WashIdentity::Exact),
            exact,
            "{label}"
        );
        assert_eq!(
            replaces(sold, long, bought, WashIdentity::Broad),
            broad,
            "{label}"
        );
    }
}

/// The free shares as the pass computed them before the claims were
/// merged: each owner's range, less every claim, one claim at a time.
fn held_free_by_subtraction(
    lot: &LotState,
    lot_pairs: &[(usize, i64)],
    claimed: &[(i64, i64)],
    pair_rank: &[usize],
    rank: usize,
) -> Vec<HeldRange> {
    let mut owners: Vec<HeldRange> = Vec::new();
    let mut at = 0i64;
    for &(p, q) in lot_pairs {
        if pair_rank[p] > rank {
            owners.push((at, at + q, Some((p, at))));
        }
        at += q;
    }
    if !lot.unresolved && lot.open_remaining > 0 {
        owners.push((at, at + lot.open_remaining, None));
    }
    let mut free = Vec::new();
    for (start, end, owner) in owners {
        let mut pieces = vec![(start, end)];
        for &(cs, ce) in claimed {
            pieces = pieces
                .into_iter()
                .flat_map(|(s, e)| {
                    if cs >= e || ce <= s {
                        vec![(s, e)]
                    } else {
                        [(s, cs), (ce, e)]
                            .into_iter()
                            .filter(|(a, b)| a < b)
                            .collect()
                    }
                })
                .collect();
        }
        free.extend(pieces.into_iter().map(|(s, e)| (s, e, owner)));
    }
    free
}

/// [`held_free`] over the ranges [`claim`] merges returns exactly what
/// subtracting each claim in the order it was made returns: the same
/// ranges, owners and order.
#[test]
fn the_claim_sweep_matches_subtracting_claim_by_claim() {
    let mut next = rng(0xc1a1);
    for _ in 0..2_000 {
        let lot_pairs: Vec<(usize, i64)> = (0..next(8))
            .map(|p| (p as usize, 1 + next(20) as i64))
            .collect();
        let pair_rank: Vec<usize> = lot_pairs.iter().map(|_| next(6) as usize).collect();
        let lot = LotState {
            open_remaining: next(15) as i64,
            unresolved: next(5) == 0,
            span: Span::Year,
            pairs: Vec::new(),
            held: Held::Taxable,
            purchase: None,
        };
        let total = lot_pairs.iter().map(|p| p.1).sum::<i64>() + lot.open_remaining;
        // Disjoint claims, as the pass makes them, in random order.
        let (mut made, mut merged) = (Vec::new(), Vec::new());
        for _ in 0..next(10) {
            let start = next(total as u64 + 1) as i64;
            let end = start + 1 + next(6) as i64;
            if made.iter().any(|&(s, e)| start < e && s < end) {
                continue;
            }
            made.push((start, end));
            claim(&mut merged, start, end);
        }
        assert!(merged.windows(2).all(|w| w[0].1 < w[1].0), "{merged:?}");
        for rank in 0..6 {
            assert_eq!(
                held_free(&lot, &lot_pairs, &merged, &pair_rank, rank),
                held_free_by_subtraction(&lot, &lot_pairs, &made, &pair_rank, rank),
                "{lot_pairs:?} {pair_rank:?} {made:?} rank {rank}"
            );
        }
    }
}
