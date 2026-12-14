//! Reconciling the lots carried in from earlier years against what the
//! provider's positions capture says it held, at the year boundary.
//!
//! The order feed records buys and sells. Shares also leave an account by
//! routes it does not record: an option exercise or assignment (shares
//! called away or delivered), a transfer out, a corporate action. The
//! replay keeps such shares as open lots, and FIFO then matches the year's
//! sales against them instead of the year's own buys — a spurious long-term
//! gain, and the year's buys left as phantom open lots.
//!
//! A positions capture bounds what can be carried. With `H` held on the
//! capture's day `S` and the year starting on `Y`, the quantity held at `Y`
//! is `H` less the trades dated in `[Y, S)` (a capture inside or after the
//! year), or `H` plus the trades dated in `(S, Y)` (a capture before it).
//! Trade dates have no time, so a trade dated `S` may sit on either side of
//! the capture: both readings are computed and the one allowing more is
//! kept, so a legitimately held lot is never dropped on the ambiguity. Any
//! carried quantity beyond the allowed one is phantom, and is closed
//! oldest-first (the lots FIFO would sell first).

use super::{
    prorate, Amount, BTreeMap, FeedGap, HeldBook, Holdings, Lot, Pair, PhantomClass, PhantomLot,
    ProviderHistory, ProviderTrades, RealizedYtd, Span, Term, Trade, Unverified, UnverifiedReason,
    VecDeque, WashLog,
};
use crate::core::time::iso_days;

/// Close the carried shares the holdings evidence rules out, at the year
/// boundary. `lots` holds only lots opened in the earlier years' captures
/// (the replay calls this before the year's first trade). A phantom slice
/// enters the pairs and the wash log as a disposition of the lot (so the
/// lot's share order stays exact) and leaves with the earlier years' pairs;
/// the wash pass never reads it as replacement capacity. The options that
/// expired before the year are listed as phantom lots too, but left in the
/// book as they are.
pub(super) fn close_phantoms(
    lots: &mut BTreeMap<String, VecDeque<Lot>>,
    source: &ProviderTrades,
    out: &mut RealizedYtd,
    log: &mut WashLog,
    history: &mut ProviderHistory,
) {
    let Some(hist) = source.history.as_ref() else {
        return;
    };
    let year_start = format!("{}-01-01", hist.year);
    // An option that expired before the year with no closing row was its
    // own year's to resolve (the unresolved-options rail), not a carried
    // position: it needs no holdings evidence to be gone, so it is listed
    // whatever the capture says, and the replay keeps it as it was.
    for (symbol, queue) in lots.iter() {
        for lot in queue.iter().filter(|l| l.qty_remaining > 0) {
            let Some(expiry) = lot
                .expires
                .as_deref()
                .filter(|e| !e.is_empty() && *e < year_start.as_str())
            else {
                continue;
            };
            out.phantom_lots.push(PhantomLot {
                provider: source.provider.clone(),
                symbol: symbol.clone(),
                short: lot.direction < 0,
                opened: lot.date.clone(),
                quantity: lot.qty_remaining,
                basis: -lot.net_remaining,
                expires: lot.expires.clone(),
                class: PhantomClass::ExpiredBefore,
                feed_gap_years: gap_years(&hist.feed_gaps, &lot.date, year_of(expiry)),
            });
        }
    }
    // symbol → (signed carried quantity, is an option).
    let carried: Vec<(String, i64, bool)> = lots
        .iter()
        .filter_map(|(symbol, queue)| {
            let open: i64 = queue
                .iter()
                .map(|l| i64::from(l.direction) * l.qty_remaining)
                .sum();
            let option = queue.iter().any(|l| l.expires.is_some());
            // An option that expired before the year was its own year's to
            // resolve (the unresolved-options rail), not a carried position.
            let expired = queue.iter().all(|l| {
                l.expires
                    .as_deref()
                    .is_some_and(|e| !e.is_empty() && e < year_start.as_str())
            });
            (open != 0 && !(option && expired)).then(|| (symbol.to_string(), open, option))
        })
        .collect();
    if carried.is_empty() {
        return;
    }
    let book = match &hist.holdings {
        Holdings::Snapshot(book) => book,
        Holdings::Unverified(reason) => {
            history.unverified = Some(Unverified {
                symbols: carried.len(),
                reasons: vec![reason.clone()],
            });
            return;
        }
    };
    history.holdings_as_of = Some(book.as_of.clone());
    let trades = hist
        .earlier
        .iter()
        .chain(&source.trades)
        .chain(&hist.later)
        .filter(|t| t.valid && t.quantity != 0);
    let check = excess(&carried, book, trades, &year_start);
    // A lot gone by the year start left before it — or, with the capture
    // inside the year, between the two by a row the year's capture lacks.
    let last_year = if book.as_of.as_str() >= year_start.as_str() {
        hist.year
    } else {
        hist.year.saturating_sub(1)
    };
    if check.unchecked > 0 {
        history.unverified = Some(Unverified {
            symbols: check.unchecked,
            reasons: check.reasons,
        });
    }
    for (symbol, direction, mut left) in check.excess {
        let Some(queue) = lots.get_mut(symbol.as_str()) else {
            continue;
        };
        history.phantom.symbols += 1;
        // Oldest first, skipping a lot opened the other way.
        let mut i = 0;
        while left > 0 && i < queue.len() {
            let lot = &mut queue[i];
            if lot.direction != direction {
                i += 1;
                continue;
            }
            let take = lot.qty_remaining.min(left);
            let share = if take == lot.qty_remaining {
                lot.net_remaining
            } else {
                prorate(lot.net_total, take, lot.qty_total)
            };
            lot.net_remaining = lot.net_remaining - share;
            lot.qty_remaining -= take;
            left -= take;
            let id = out.pairs.len();
            out.pairs.push(Pair {
                provider: source.provider.clone(),
                symbol: symbol.clone(),
                opened: lot.date.clone(),
                closed: year_start.clone(),
                quantity: take,
                open_cash: share,
                close_cash: Amount::ZERO,
                short_sale: direction < 0,
                term: Term::Unknown,
                section_1256: None,
                wash_disallowed: Amount::ZERO,
                wash_basis: Amount::ZERO,
                wash_tacked_days: 0,
                span: Span::Earlier,
                transfer: false,
                restated: None,
            });
            log.pair_lot.push(lot.id);
            log.lots[lot.id].pairs.push((id, take));
            log.disposed.push(id);
            history.phantom.quantity += take;
            history.phantom.basis += -share;
            out.phantom_lots.push(PhantomLot {
                provider: source.provider.clone(),
                symbol: symbol.clone(),
                short: direction < 0,
                opened: lot.date.clone(),
                quantity: take,
                basis: -share,
                expires: lot.expires.clone(),
                class: PhantomClass::of(lot.expires.as_deref(), hist.year),
                feed_gap_years: gap_years(&hist.feed_gaps, &lot.date, last_year),
            });
            if lot.qty_remaining == 0 {
                queue.remove(i);
            } else {
                i += 1;
            }
        }
    }
}

/// The year of an ISO date (0 when it has none, so a range from it starts
/// at the first year).
fn year_of(date: &str) -> u16 {
    date.get(..4).and_then(|y| y.parse().ok()).unwrap_or(0)
}

/// The years from `opened`'s through `through` whose capture predates a
/// feed: where a lot opened on `opened` and gone by `through` may have left
/// by a row the replay never saw.
fn gap_years(gaps: &[FeedGap], opened: &str, through: u16) -> Vec<u16> {
    let from = year_of(opened);
    gaps.iter()
        .map(|g| g.year)
        .filter(|y| (from..=through).contains(y))
        .collect()
}

/// What the evidence rules out, per carried symbol.
#[derive(Debug, Default, PartialEq, Eq)]
struct Check {
    /// (symbol, the carried direction, phantom quantity in millionths).
    excess: Vec<(String, i8, i64)>,
    /// Carried symbols the evidence could not check.
    unchecked: usize,
    /// Why, once per cause, sorted.
    reasons: Vec<UnverifiedReason>,
}

/// The phantom quantity of each carried symbol, from the capture `book`
/// and every trade the engine reads (any capture; the dates place them).
fn excess<'a>(
    carried: &[(String, i64, bool)],
    book: &HeldBook,
    trades: impl Iterator<Item = &'a Trade>,
    year_start: &str,
) -> Check {
    let snapshot = book.as_of.as_str();
    let after = snapshot >= year_start;
    // symbol → (flow strictly between the year start and the capture, flow
    // on the capture's day, an undated trade seen).
    let mut flows: BTreeMap<&str, (i64, i64, bool)> = carried
        .iter()
        .map(|(s, _, _)| (s.as_str(), (0, 0, false)))
        .collect();
    // The carried side of each symbol: an expiration closes it, whichever
    // it is (the provider's expiration row does not say).
    let side: BTreeMap<&str, i8> = carried
        .iter()
        .map(|(s, open, _)| (s.as_str(), open.signum() as i8))
        .collect();
    for t in trades {
        // A symbol not carried has no flow to keep, so its side is moot.
        let open_side = side.get(t.symbol.as_str()).copied().unwrap_or(1);
        // An exercise or assignment also moves its shares.
        for (symbol, quantity) in t.flows(open_side) {
            let Some(flow) = flows.get_mut(symbol) else {
                continue;
            };
            if iso_days(&t.date).is_none() {
                flow.2 = true;
                continue;
            }
            let day = &t.date[..10];
            if day == snapshot {
                flow.1 += quantity;
            } else if (after && day >= year_start && day < snapshot)
                || (!after && day > snapshot && day < year_start)
            {
                flow.0 += quantity;
            }
        }
    }
    let mut check = Check::default();
    for (symbol, open, option) in carried {
        let (between, same_day, undated) = flows[symbol.as_str()];
        let held = if book.unknown.contains(symbol) {
            Err(UnverifiedReason::UnparsedQuantity {
                as_of: book.as_of.clone(),
            })
        } else if undated {
            Err(UnverifiedReason::UndatedTrade)
        } else if *option {
            match &book.options {
                Ok(options) => Ok(options.get(symbol).copied().unwrap_or(0)),
                Err(reason) => Err(reason.clone()),
            }
        } else {
            Ok(book.equities.get(symbol.as_str()).copied().unwrap_or(0))
        };
        let held = match held {
            Ok(held) => held,
            Err(reason) => {
                check.unchecked += 1;
                if let Err(at) = check.reasons.binary_search(&reason) {
                    check.reasons.insert(at, reason);
                }
                continue;
            }
        };
        // The quantity held at the year start, under both placements of the
        // capture day's trades.
        let first = if after {
            held - between
        } else {
            held + between
        };
        let second = if after {
            first - same_day
        } else {
            first + same_day
        };
        let (direction, carried_abs, allowed) = if *open > 0 {
            (1, *open, first.max(second).max(0))
        } else {
            (-1, -open, (-first.min(second)).max(0))
        };
        let phantom = carried_abs - allowed.min(carried_abs);
        if phantom > 0 {
            check.excess.push((symbol.clone(), direction, phantom));
        }
    }
    check
}

#[cfg(test)]
mod tests {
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
}
