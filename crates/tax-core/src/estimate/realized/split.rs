//! Stock splits and reverse splits, applied to each book before the replay.
//!
//! **A split is not a disposition.** A stock split or reverse split changes
//! how many shares stand for the same investment. The holder's total basis
//! is spread over the shares held after it, and the new shares' holding
//! period includes the old shares' (Pub 550, chapter 4, on the basis of
//! stock after a split and the holding period of the new shares; a reverse
//! split is a recapitalization, whose shares take the old ones' basis and
//! holding period, IRC §§ 358(a)(1), 1223(1)). Cash paid in lieu of a fractional
//! share is a sale of that fraction (Rev. Rul. 66-365): proceeds the cash,
//! basis the fraction's pro-rata share.
//!
//! **The book is restated, not rewritten at the split.** Each lot the
//! replay holds is a quantity of one instrument, and the § 1091 pass
//! counts a lot's shares one by one across the whole history. So instead of
//! rescaling lots mid-replay, every row of the instrument the book traded
//! before the split is restated in the new shares here, before the replay
//! runs: a lot then opens at its scaled quantity with its own cash and date,
//! and a sale, a wash or a transfer before the split counts in the same
//! shares as one after it. Each restated row keeps the ratio
//! ([`Trade::restated`]) so a sale before the split still reports the
//! shares it traded ([`Pair::traded_quantity`]).
//!
//! The rounding is cumulative: a row's restated quantity is the change in
//! the book's restated running position, so rows that net to zero before
//! the split still net to zero after it and the position at the split is
//! the old position times the ratio, rounded once.
//!
//! **The rows.** A split arrives as `split` rows of one action (a shared id,
//! else one day): a leg removing the old shares (negative), a leg adding the
//! new whole shares (positive), and a `cash_in_lieu` row with the cash for
//! the fraction. A forward split some brokers post as one leg adding only
//! the extra shares. The ratio is the rows' when they state it, else
//! derived from the two legs. The old instrument is the removing leg's
//! symbol; a removing leg with none (fid names the old shares by CUSIP) is
//! read as the new leg's symbol when the book holds that symbol before the
//! split, and named otherwise.
//!
//! [`Pair::traded_quantity`]: super::Pair::traded_quantity

use super::{Amount, CashSigning, Effect, Holdings, ProviderTrades, Ratio, Span, Trade, Warning};

/// Most new or old shares a derived ratio may have: a ratio is read from
/// two legs only when a small one explains them.
const DERIVED_RATIO_MAX: i64 = 1000;

/// One split as the engine applied it, or why it could not.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SplitRecord {
    /// The book (`provider` or `provider:account`).
    pub book: String,
    pub date: String,
    /// The instrument's symbol after the split.
    pub symbol: String,
    /// The symbol before it, when it changed.
    pub from_symbol: Option<String>,
    /// `None` when no ratio was stated or could be derived: the split was
    /// not applied.
    pub ratio: Option<Ratio>,
    /// The ratio was derived from the legs, not stated.
    pub derived: bool,
    /// The book's own position before the split, in the old shares
    /// (millionths).
    pub held_before: i64,
    /// The broker's old shares removed, when a leg says (millionths).
    pub removed: Option<i64>,
    /// The fractional share the cash in lieu paid for (millionths, zero
    /// when none).
    pub fraction: i64,
    pub cash_in_lieu: Amount,
    /// What did not add up, each named in the `realized_splits` warning.
    pub problems: Vec<String>,
}

/// Where a row sits: the capture it came from and its index there.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
struct At {
    span: Span,
    index: usize,
}

const SPANS: [Span; 3] = [Span::Earlier, Span::Year, Span::Later];

fn rows(book: &ProviderTrades, span: Span) -> &[Trade] {
    match span {
        Span::Year => &book.trades,
        Span::Earlier => book.history.as_ref().map_or(&[][..], |h| &h.earlier),
        Span::Later => book.history.as_ref().map_or(&[][..], |h| &h.later),
    }
}

fn rows_mut(book: &mut ProviderTrades, span: Span) -> Option<&mut Vec<Trade>> {
    match span {
        Span::Year => Some(&mut book.trades),
        Span::Earlier => book.history.as_mut().map(|h| &mut h.earlier),
        Span::Later => book.history.as_mut().map(|h| &mut h.later),
    }
}

/// One action's rows.
struct Action {
    date: String,
    legs: Vec<At>,
}

/// A split applied to a taxable book, for restating its provider's rows
/// kept off the taxable books.
struct Applied {
    provider: String,
    old: String,
    new: String,
    date: String,
    ratio: Ratio,
}

/// Apply every split each book's rows carry: restate the book's earlier
/// rows of the instrument, book the fraction sold for cash, and take the
/// split rows out. Then restate the provider's rows kept off the taxable
/// books ([`ProviderTrades::wash_only`]) by the same splits, so § 1091
/// matches a replacement bought there in the same shares as the sale. Run
/// once the books are split per account.
pub(super) fn restate(books: &mut [ProviderTrades]) -> Vec<SplitRecord> {
    let mut records = Vec::new();
    let mut applied: Vec<Applied> = Vec::new();
    for book in books.iter_mut() {
        let actions = actions(book);
        if actions.is_empty() {
            continue;
        }
        let name = super::book_name(book);
        let provider = crate::accounts::split(&book.provider).0.to_string();
        let mut replaced: Vec<At> = Vec::new();
        for action in &actions {
            let (record, fraction_sale, done) = apply(book, action, &name);
            // The fraction's sale goes in at once, where the action's first
            // row stood, so a later split of the instrument restates it and
            // counts it in the shares held.
            if let Some(sale) = fraction_sale {
                let at = action.legs[0];
                if let Some(rows) = rows_mut(book, at.span) {
                    rows[at.index] = sale;
                    replaced.push(at);
                }
            }
            if let Some((old, new, ratio)) = done {
                let seen = applied
                    .iter()
                    .any(|a| a.provider == provider && a.old == old && a.date == action.date);
                if !seen {
                    applied.push(Applied {
                        provider: provider.clone(),
                        old,
                        new,
                        date: action.date.clone(),
                        ratio,
                    });
                }
            }
            records.push(record);
        }
        // Out with the split rows (a fraction's sale took the place of its
        // action's first).
        let mut gone: Vec<At> = actions
            .iter()
            .flat_map(|a| a.legs.iter().copied())
            .filter(|at| !replaced.contains(at))
            .collect();
        gone.sort();
        for at in gone.iter().rev() {
            if let Some(rows) = rows_mut(book, at.span) {
                rows.remove(at.index);
            }
        }
    }
    applied.sort_by(|a, b| a.date.cmp(&b.date));
    for split in &applied {
        let mut unreduced = 0usize;
        for book in books
            .iter_mut()
            .filter(|b| crate::accounts::split(&b.provider).0 == split.provider)
        {
            unreduced += restate_wash_only(book, split);
        }
        if unreduced > 0 {
            if let Some(r) = records
                .iter_mut()
                .find(|r| r.date == split.date && r.symbol == split.new)
            {
                r.problems.push(unreduced_problem(unreduced));
            }
        }
    }
    records
}

/// The provider's rows kept off the taxable books, restated like
/// [`restate_rows`] with a running position per account: the number of rows
/// whose earlier ratio could not be composed with this one.
fn restate_wash_only(book: &mut ProviderTrades, split: &Applied) -> usize {
    let mut positions: Vec<(Option<String>, i64, i64)> = Vec::new();
    let mut unreduced = 0;
    let hist = book.history.as_mut();
    let (earlier, later) = match hist {
        Some(h) => (Some(&mut h.earlier_wash_only), Some(&mut h.later_wash_only)),
        None => (None, None),
    };
    let lists = earlier
        .into_iter()
        .chain(std::iter::once(&mut book.wash_only))
        .chain(later);
    for list in lists {
        for w in list.iter_mut() {
            let t = &mut w.trade;
            let i = match positions.iter().position(|(a, _, _)| *a == t.account) {
                Some(i) => i,
                None => {
                    positions.push((t.account.clone(), 0, 0));
                    positions.len() - 1
                }
            };
            let (_, before, after) = &mut positions[i];
            if !restate_row(
                t,
                &split.old,
                &split.new,
                &split.date,
                split.ratio,
                before,
                after,
            ) {
                unreduced += 1;
            }
        }
    }
    unreduced
}

fn unreduced_problem(rows: usize) -> String {
    format!(
        "{rows} row(s) split before could not take this ratio as well, so their Form 8949 \
         quantity shows only this split's"
    )
}

/// The book's split actions, in date order: its split rows grouped by the
/// provider's id, else by day.
fn actions(book: &ProviderTrades) -> Vec<Action> {
    let mut out: Vec<(String, Action)> = Vec::new();
    for span in SPANS {
        for (index, t) in rows(book, span).iter().enumerate() {
            let Some(leg) = t.split.as_ref().filter(|_| t.effect == Effect::Split) else {
                continue;
            };
            let key = format!(
                "{}\u{1f}{}",
                t.date,
                leg.action.as_deref().unwrap_or_default()
            );
            let at = At { span, index };
            match out.iter_mut().find(|(k, _)| *k == key) {
                Some((_, a)) => a.legs.push(at),
                None => out.push((
                    key,
                    Action {
                        date: t.date.clone(),
                        legs: vec![at],
                    },
                )),
            }
        }
    }
    let mut out: Vec<Action> = out.into_iter().map(|(_, a)| a).collect();
    out.sort_by(|a, b| a.date.cmp(&b.date));
    out
}

/// Apply one action to the book: the record, and the fraction's sale when
/// cash was paid for one.
fn apply(
    book: &mut ProviderTrades,
    action: &Action,
    name: &str,
) -> (SplitRecord, Option<Trade>, Option<(String, String, Ratio)>) {
    let legs: Vec<Trade> = action
        .legs
        .iter()
        .map(|at| rows(book, at.span)[at.index].clone())
        .collect();
    let is_cash = |t: &Trade| t.split.as_ref().is_some_and(|s| s.cash_in_lieu);
    let removing: Vec<&Trade> = legs
        .iter()
        .filter(|t| !is_cash(t) && t.quantity < 0)
        .collect();
    let adding: Vec<&Trade> = legs
        .iter()
        .filter(|t| !is_cash(t) && t.quantity > 0)
        .collect();
    let cash: Amount = legs
        .iter()
        .filter(|t| is_cash(t))
        .fold(Amount::ZERO, |sum, t| sum + t.net_amount);
    let named = |t: &&Trade| (!t.symbol.is_empty()).then(|| t.symbol.clone());
    let new_symbol = adding
        .iter()
        .find_map(named)
        .or_else(|| removing.iter().find_map(named))
        .or_else(|| legs.iter().filter(|t| is_cash(t)).find_map(|t| named(&t)))
        .unwrap_or_default();
    let mut problems = Vec::new();
    let old_symbol = match removing.iter().find_map(named) {
        Some(s) => s,
        None => {
            if !removing.is_empty() && held(book, &new_symbol, &action.date) == 0 {
                let cusip = removing
                    .iter()
                    .find_map(|t| t.split.as_ref().and_then(|s| s.cusip.clone()))
                    .unwrap_or_else(|| "no CUSIP".to_string());
                problems.push(format!(
                    "the old shares are named only by their CUSIP ({cusip}) and the book holds \
                     no {new_symbol} before the split, so the lots it applies to are unknown"
                ));
            }
            new_symbol.clone()
        }
    };
    let removed: i64 = removing.iter().map(|t| -t.quantity).sum();
    let added: i64 = adding.iter().map(|t| t.quantity).sum();
    let stated = legs
        .iter()
        .find_map(|t| t.split.as_ref().and_then(|s| s.ratio));
    let derived = match stated {
        Some(_) => None,
        None if removed > 0 && added > 0 => derive_ratio(removed, added, cash.is_positive()),
        None => None,
    };
    let mut record = SplitRecord {
        book: name.to_string(),
        date: action.date.clone(),
        symbol: new_symbol.clone(),
        from_symbol: (old_symbol != new_symbol).then(|| old_symbol.clone()),
        ratio: stated.or(derived),
        derived: derived.is_some(),
        held_before: 0,
        removed: (removed > 0).then_some(removed),
        fraction: 0,
        cash_in_lieu: cash,
        problems,
    };
    let Some(ratio) = record.ratio else {
        record
            .problems
            .push("no ratio is stated and the legs do not give one, so it was not applied".into());
        return (record, None, None);
    };
    if new_symbol.is_empty() {
        record
            .problems
            .push("no row names the instrument, so it was not applied".into());
        return (record, None, None);
    }
    let (held_before, held_after, unreduced) =
        restate_rows(book, &old_symbol, &new_symbol, &action.date, ratio);
    let done = Some((old_symbol.clone(), new_symbol.clone(), ratio));
    record.held_before = held_before;
    if unreduced > 0 {
        record.problems.push(unreduced_problem(unreduced));
    }
    scale_holdings(book, &old_symbol, &new_symbol, &action.date, ratio);
    if removed > 0 && removed != held_before {
        record.problems.push(format!(
            "the broker removed {} old shares and the book held {}",
            super::fmt_qty(removed),
            super::fmt_qty(held_before)
        ));
    }
    // The new shares the split gives, before any fraction is paid out: the
    // broker's old shares when a leg says, else the book's.
    let entitled = if removed > 0 {
        ratio.apply(removed)
    } else {
        held_after
    };
    let fraction = match (removing.is_empty(), adding.is_empty()) {
        // The old shares out and the new in: what was not delivered.
        (false, false) => entitled - added,
        // Only the old shares out: all of it paid in cash.
        (false, true) => entitled,
        // Only the extra shares in (a forward split posted as its
        // increase): what the book's own shares were owed beyond them.
        (true, false) => entitled - held_before - added,
        (true, true) => 0,
    };
    if fraction < 0 {
        record.problems.push(format!(
            "the broker delivered {} more new shares than the ratio gives",
            super::fmt_qty(-fraction)
        ));
        return (record, None, done);
    }
    record.fraction = fraction;
    if fraction == 0 {
        if !cash.is_zero() {
            record.problems.push(format!(
                "{} was paid in lieu of no fractional share",
                cash.money()
            ));
        }
        return (record, None, done);
    }
    if cash.is_zero() {
        record.problems.push(format!(
            "{} of a share was not delivered and no cash in lieu of it was read, so it is \
             closed at no proceeds",
            super::fmt_qty(fraction)
        ));
    }
    let template = &legs[0];
    let sale = Trade {
        date: action.date.clone(),
        time: template.time.clone(),
        symbol: new_symbol,
        quantity: -fraction,
        net_amount: cash,
        effect: Effect::Closing,
        valid: true,
        expires: None,
        signing: CashSigning::DerivedAtLift,
        delivery: None,
        account: template.account.clone(),
        transfer: None,
        // Marks the fraction's sale: the replay takes it from every lot
        // pro rata.
        split: Some(super::SplitLeg {
            cash_in_lieu: true,
            ..super::SplitLeg::default()
        }),
        restated: None,
    };
    (record, Some(sale), done)
}

/// The book's position in `symbol` from the rows dated before `date`.
fn held(book: &ProviderTrades, symbol: &str, date: &str) -> i64 {
    SPANS
        .iter()
        .flat_map(|&span| rows(book, span))
        .filter(|t| t.date.as_str() < date && t.effect != Effect::Split)
        .map(|t| flow(t, symbol))
        .sum()
}

/// What a row moves of `symbol`: its own quantity, or its share leg's.
fn flow(t: &Trade, symbol: &str) -> i64 {
    let own = if t.symbol == symbol && t.effect != Effect::Expiration {
        t.quantity
    } else {
        0
    };
    let leg = t
        .delivery
        .as_ref()
        .filter(|d| d.symbol == symbol)
        .map_or(0, |d| d.quantity);
    own + leg
}

/// Restate every row of `old` dated before `date` in the new shares, under
/// `new`: the book's position before the split (old shares), after the
/// restatement (new shares), and the rows whose earlier ratio could not be
/// composed with this one.
fn restate_rows(
    book: &mut ProviderTrades,
    old: &str,
    new: &str,
    date: &str,
    ratio: Ratio,
) -> (i64, i64, usize) {
    let (mut before, mut after, mut unreduced) = (0i64, 0i64, 0usize);
    for span in SPANS {
        let Some(rows) = rows_mut(book, span) else {
            continue;
        };
        for t in rows.iter_mut() {
            if !restate_row(t, old, new, date, ratio, &mut before, &mut after) {
                unreduced += 1;
            }
        }
    }
    (before, after, unreduced)
}

/// Restate one row of `old` dated before `date`, and its share leg, in the
/// new shares with cumulative rounding over the running position `before`
/// (old shares) and `after` (new). `false` when the row had been restated
/// by an earlier split and the two ratios do not compose (an overflow): it
/// then keeps this split's ratio alone.
fn restate_row(
    t: &mut Trade,
    old: &str,
    new: &str,
    date: &str,
    ratio: Ratio,
    before: &mut i64,
    after: &mut i64,
) -> bool {
    if t.effect == Effect::Split || t.date.as_str() >= date || t.date.is_empty() {
        return true;
    }
    let mut touched = false;
    if t.symbol == old && t.effect != Effect::Expiration {
        *before += t.quantity;
        let next = ratio.apply(*before);
        t.quantity = next - *after;
        *after = next;
        t.symbol = new.to_string();
        touched = true;
    }
    if let Some(d) = t.delivery.as_mut().filter(|d| d.symbol == old) {
        *before += d.quantity;
        let next = ratio.apply(*before);
        d.quantity = next - *after;
        *after = next;
        d.symbol = new.to_string();
        touched = true;
    }
    if !touched {
        return true;
    }
    match t.restated {
        None => {
            t.restated = Some(ratio);
            true
        }
        Some(r) => match r.then(ratio) {
            Some(both) => {
                t.restated = Some(both);
                true
            }
            None => {
                t.restated = Some(ratio);
                false
            }
        },
    }
}

/// A positions capture taken before the split counts the old shares:
/// restate them too, so the carried book is checked in one unit.
fn scale_holdings(book: &mut ProviderTrades, old: &str, new: &str, date: &str, ratio: Ratio) {
    let Some(Holdings::Snapshot(held)) = book.history.as_mut().map(|h| &mut h.holdings) else {
        return;
    };
    if held.as_of.as_str() >= date {
        return;
    }
    if let Some(q) = held.equities.remove(old) {
        *held.equities.entry(new.to_string()).or_default() += ratio.apply(q);
    }
}

/// The smallest ratio that turns `removed` old shares into `added` new ones:
/// exactly, or, when cash was paid in lieu, with a fraction of a share left
/// over. `None` when no ratio of at most [`DERIVED_RATIO_MAX`] shares a side
/// does.
fn derive_ratio(removed: i64, added: i64, cash_paid: bool) -> Option<Ratio> {
    let mut best: Option<Ratio> = None;
    for new in 1..=DERIVED_RATIO_MAX {
        for old in 1..=DERIVED_RATIO_MAX {
            if best.is_some_and(|b| b.new + b.old <= new + old) {
                break;
            }
            let Some(r) = Ratio::of(new * 1_000_000, old * 1_000_000) else {
                continue;
            };
            if r.new != new || r.old != old {
                continue; // not reduced: a smaller one was tried
            }
            let exact = i128::from(removed) * i128::from(new);
            let whole = exact / i128::from(old);
            let fits = if cash_paid {
                // The whole new shares delivered, under a share left over.
                let leftover = whole - i128::from(added);
                (0..1_000_000).contains(&leftover) && whole >= i128::from(added)
            } else {
                exact % i128::from(old) == 0 && whole == i128::from(added)
            };
            if fits {
                best = Some(r);
            }
        }
    }
    best
}

/// The `realized_splits` warning: each split that did not add up, and
/// what did not. A split that did says nothing.
pub(super) fn warning(records: &[SplitRecord]) -> Option<Warning> {
    let lines: Vec<String> = records
        .iter()
        .filter(|r| !r.problems.is_empty())
        .map(|r| {
            let ratio = r.ratio.map_or_else(
                || "ratio unknown".to_string(),
                |q| format!("{} for {}", q.new, q.old),
            );
            format!(
                "{} {} on {} ({ratio}): {}",
                r.book,
                r.symbol,
                r.date,
                r.problems.join("; ")
            )
        })
        .collect();
    (!lines.is_empty()).then(|| Warning {
        code: "realized_splits".into(),
        message: format!(
            "{} split(s) did not add up, so the lots they apply to may be off: {}. A split \
             restates the book's earlier rows of the instrument in the new shares and books \
             the fraction paid in cash as its sale; check the broker's split rows and the \
             trades capture of the years before",
            lines.len(),
            lines.join("; ")
        ),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_ratio_is_derived_from_the_legs_when_none_is_stated() {
        // 2,100 old shares into 52 whole new ones and cash: 1-for-40.
        assert_eq!(
            derive_ratio(2_100_000_000, 52_000_000, true),
            Ratio::of(1, 40)
        );
        // 100 into 300, no cash: 3-for-1.
        assert_eq!(
            derive_ratio(100_000_000, 300_000_000, false),
            Ratio::of(3, 1)
        );
        // 10 into 15: 3-for-2.
        assert_eq!(derive_ratio(10_000_000, 15_000_000, false), Ratio::of(3, 2));
        // Nothing small explains 7 into 1,000,003 exactly.
        assert_eq!(derive_ratio(7_000_000, 1_000_003_000_000, false), None);
    }

    #[test]
    fn a_ratio_rounds_half_away_from_zero_and_composes() {
        let r = Ratio::of(1, 3).unwrap();
        assert_eq!(r.apply(1_000_000), 333_333);
        assert_eq!(r.apply(2_000_000), 666_667);
        assert_eq!(r.apply(-2_000_000), -666_667);
        let two = Ratio::of(2, 1).unwrap();
        assert_eq!(r.then(two), Ratio::of(2, 3));
        assert_eq!(Ratio::of(1, 40).unwrap().undo(52_500_000), 2_100_000_000);
    }
}
