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
//! before the split (and on its day, when the broker's removed shares show
//! they were held at the split) is restated in the new shares here, before
//! the replay runs: a lot then opens at its scaled quantity with its own cash and date,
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
    /// The option contracts on the instrument open through the split, and
    /// the contract each became.
    pub options: Vec<OptionAdjustment>,
    /// What did not add up, each named in the `realized_splits` warning.
    pub problems: Vec<String>,
}

/// An option contract open through a split of its underlying, re-keyed to
/// the contract the split made of it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OptionAdjustment {
    pub from: String,
    pub to: String,
    /// New contracts for old: `n : 1` after a whole-number forward split
    /// (the strike divided by `n`), `1 : 1` for an adjusted contract (its
    /// deliverable changed, not its count).
    pub ratio: Ratio,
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
    /// The option contracts the split re-keyed.
    options: Vec<OptionAdjustment>,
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
    // Each book's splits, for the shares it received by transfer.
    let mut split_in: Vec<Reached> = Vec::new();
    for (index, book) in books.iter_mut().enumerate() {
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
            if let Some((old, new, ratio)) = &done {
                // The shares and the contracts it re-keyed, together.
                let mut moves = vec![Move {
                    old: old.clone(),
                    new: new.clone(),
                    ratio: *ratio,
                    shares: true,
                }];
                moves.extend(record.options.iter().map(|o| Move {
                    old: o.from.clone(),
                    new: o.to.clone(),
                    ratio: o.ratio,
                    shares: false,
                }));
                split_in.push(Reached {
                    book: index,
                    shares: old.clone(),
                    date: action.date.clone(),
                    moves,
                });
            }
            if let Some((old, new, ratio)) = done {
                let seen = applied
                    .iter_mut()
                    .find(|a| a.provider == provider && a.old == old && a.date == action.date);
                match seen {
                    // Another account's book re-keyed its own contracts.
                    Some(a) => {
                        for o in &record.options {
                            if !a.options.iter().any(|x| x.from == o.from) {
                                a.options.push(o.clone());
                            }
                        }
                    }
                    None => applied.push(Applied {
                        provider: provider.clone(),
                        old,
                        new,
                        date: action.date.clone(),
                        ratio,
                        options: record.options.clone(),
                    }),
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
    through_transfers(books, split_in);
    applied.sort_by(|a, b| a.date.cmp(&b.date));
    for split in &applied {
        let mut unreduced = 0usize;
        for book in books
            .iter_mut()
            .filter(|b| crate::accounts::split(&b.provider).0 == split.provider)
        {
            unreduced += restate_wash_only(book, &split.old, &split.new, &split.date, split.ratio);
            // The re-keyed contracts, parked first as in the books.
            let parked = |i: usize| format!("\u{1}split {i}");
            for (i, o) in split.options.iter().enumerate() {
                unreduced += restate_wash_only(book, &o.from, &parked(i), &split.date, o.ratio);
            }
            for (i, o) in split.options.iter().enumerate() {
                let key = parked(i);
                for w in wash_only_rows(book) {
                    if w.trade.symbol == key {
                        w.trade.symbol = o.to.clone();
                    }
                    if let Some(d) = w.trade.delivery.as_mut().filter(|d| d.symbol == key) {
                        d.symbol = o.to.clone();
                    }
                }
            }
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

/// One instrument a split restated: the shares, or a contract on them.
#[derive(Clone)]
struct Move {
    old: String,
    new: String,
    ratio: Ratio,
    /// The shares, not a contract on them.
    shares: bool,
}

/// A split applied to a book's rows dated before `date`: its shares and
/// the contracts it re-keyed.
struct Reached {
    book: usize,
    /// The shares the split was of, before it: two splits of different
    /// shares a few days apart are never gathered as one.
    shares: String,
    date: String,
    moves: Vec<Move>,
}

/// How far apart two brokers may date one split: one dates it by the
/// exchange's day, another by the payment's.
const SAME_SPLIT_DAYS: i64 = 7;

/// Shares or contracts a book received by a linked transfer before its
/// split arrive as the sending book's lots, which the split's rows never
/// reached. The sending book's rows of each instrument dated before the
/// split (its transfers out and any sale between them included) and its
/// positions capture are restated by the same split, once per sender, and
/// all of a split's instruments together, as [`adjust_options`] does, so
/// one contract's new key never takes in another's rows. A sender with its
/// own split of the instrument within [`SAME_SPLIT_DAYS`] restated them
/// already. The sender's own receipts before the split are followed the
/// same way.
fn through_transfers(books: &mut [ProviderTrades], reached: Vec<Reached>) {
    let near = |a: &str, b: &str| match (
        crate::core::time::iso_days(a),
        crate::core::time::iso_days(b),
    ) {
        (Some(x), Some(y)) => (x - y).abs() <= SAME_SPLIT_DAYS,
        _ => a == b,
    };
    // Every (book, instrument, split day) restated, its own splits first.
    let mut done: Vec<(usize, String, String)> = reached
        .iter()
        .flat_map(|r| {
            r.moves
                .iter()
                .map(|m| (r.book, m.old.clone(), r.date.clone()))
        })
        .collect();
    let link_of = |t: &Trade| t.transfer.as_ref().and_then(|l| l.link);
    // One split day at a time, the earliest first, so a later split of the
    // instrument finds the sender's rows under the earlier one's symbol.
    // Each day gathers, per sender, the moves of every book it sent to
    // before restating any, so two receivers of one sender's legs are
    // restated in one pass. A sender's own senders are followed on the
    // same day before any later one.
    let day = |r: &Reached| crate::core::time::iso_days(&r.date).unwrap_or(i64::MAX);
    let mut work = reached;
    while let Some(first) = work.iter().min_by_key(|r| day(r)).map(|r| r.date.clone()) {
        let (today, later): (Vec<Reached>, Vec<Reached>) = std::mem::take(&mut work)
            .into_iter()
            .partition(|r| near(&r.date, &first));
        work = later;
        let mut gathered: Vec<Reached> = Vec::new();
        for r in today {
            let links: Vec<usize> = SPANS
                .iter()
                .flat_map(|&span| rows(&books[r.book], span))
                .filter(|t| {
                    t.quantity > 0
                        && t.restated.is_some()
                        && t.date.as_str() <= r.date.as_str()
                        && r.moves.iter().any(|m| t.symbol == m.new)
                })
                .filter_map(link_of)
                .collect();
            for link in links {
                let sender = books.iter().enumerate().position(|(i, b)| {
                    i != r.book
                        && SPANS.iter().flat_map(|&span| rows(b, span)).any(|t| {
                            t.quantity < 0
                                && link_of(t) == Some(link)
                                && r.moves
                                    .iter()
                                    .any(|m| t.symbol == m.old || t.symbol == m.new)
                        })
                });
                let Some(s) = sender else {
                    continue;
                };
                let moves: Vec<Move> = r
                    .moves
                    .iter()
                    .filter(|m| {
                        !done
                            .iter()
                            .any(|(b, old, date)| *b == s && *old == m.old && near(date, &r.date))
                    })
                    .cloned()
                    .collect();
                let at = gathered
                    .iter()
                    .position(|g| g.book == s && g.shares == r.shares && near(&g.date, &r.date));
                let entry = match at {
                    Some(i) => &mut gathered[i],
                    None => {
                        gathered.push(Reached {
                            book: s,
                            shares: r.shares.clone(),
                            date: r.date.clone(),
                            moves: Vec::new(),
                        });
                        gathered.last_mut().expect("pushed")
                    }
                };
                for m in moves {
                    if !entry.moves.iter().any(|e| e.old == m.old) {
                        entry.moves.push(m);
                    }
                }
            }
        }
        for g in gathered {
            if g.moves.is_empty() {
                continue;
            }
            let s = g.book;
            // Parked first, then renamed, so each row is restated once.
            let parked = |i: usize| format!("\u{1}transfer split {i}");
            for (i, m) in g.moves.iter().enumerate() {
                restate_rows(&mut books[s], &m.old, &parked(i), &g.date, false, m.ratio);
            }
            for (i, m) in g.moves.iter().enumerate() {
                rename(&mut books[s], &parked(i), &m.new);
            }
            // The shares' holdings, then every contract's together, each
            // key out before any goes in.
            for m in g.moves.iter().filter(|m| m.shares) {
                scale_holdings(&mut books[s], &m.old, &m.new, &g.date, m.ratio);
            }
            let contracts: Vec<OptionAdjustment> = g
                .moves
                .iter()
                .filter(|m| !m.shares)
                .map(|m| OptionAdjustment {
                    from: m.old.clone(),
                    to: m.new.clone(),
                    ratio: m.ratio,
                })
                .collect();
            scale_held_options(&mut books[s], &g.date, &contracts);
            done.extend(g.moves.iter().map(|m| (s, m.old.clone(), g.date.clone())));
            work.push(g);
        }
    }
}

/// Every row of the book, and its share leg, under `from` renamed `to`.
fn rename(book: &mut ProviderTrades, from: &str, to: &str) {
    for span in SPANS {
        let Some(rows) = rows_mut(book, span) else {
            continue;
        };
        for t in rows.iter_mut() {
            if t.symbol == from {
                t.symbol = to.to_string();
            }
            if let Some(d) = t.delivery.as_mut().filter(|d| d.symbol == from) {
                d.symbol = to.to_string();
            }
        }
    }
}

/// The provider's rows kept off the taxable books, restated like
/// [`restate_rows`] with a running position per account: the number of rows
/// whose earlier ratio could not be composed with this one.
fn restate_wash_only(
    book: &mut ProviderTrades,
    old: &str,
    new: &str,
    date: &str,
    ratio: Ratio,
) -> usize {
    let mut positions: Vec<(Option<String>, i64, i64)> = Vec::new();
    let mut unreduced = 0;
    for w in wash_only_rows(book) {
        let t = &mut w.trade;
        let i = match positions.iter().position(|(a, _, _)| *a == t.account) {
            Some(i) => i,
            None => {
                positions.push((t.account.clone(), 0, 0));
                positions.len() - 1
            }
        };
        let (_, before, after) = &mut positions[i];
        let cut = Cut {
            date,
            with_day: false,
        };
        if !restate_row(t, old, new, cut, ratio, before, after) {
            unreduced += 1;
        }
    }
    unreduced
}

/// The provider's rows kept off the taxable books, earliest capture first.
fn wash_only_rows(book: &mut ProviderTrades) -> impl Iterator<Item = &mut super::WashOnlyTrade> {
    let (earlier, later) = match book.history.as_mut() {
        Some(h) => (Some(&mut h.earlier_wash_only), Some(&mut h.later_wash_only)),
        None => (None, None),
    };
    earlier
        .into_iter()
        .chain(std::iter::once(&mut book.wash_only))
        .chain(later)
        .flat_map(|list| list.iter_mut())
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
            // A row that is not VALID (a cancelled posting) is no split.
            let Some(leg) = t
                .split
                .as_ref()
                .filter(|_| t.effect == Effect::Split && t.valid)
            else {
                continue;
            };
            // The provider's action id ties the legs and the cash in lieu
            // across days (E*TRADE posts the cash days after the exchange);
            // with none, one day's split rows are one action.
            let key = match leg.action.as_deref().filter(|a| !a.is_empty()) {
                Some(id) => format!("id\u{1f}{id}"),
                None => format!("day\u{1f}{}", t.date),
            };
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
    // An action is dated by its earliest row (the exchange, not the cash
    // paid later), and its fraction's sale takes that row's place.
    for action in &mut out {
        action
            .legs
            .sort_by_key(|at| (rows(book, at.span)[at.index].date.clone(), *at));
        let first = action.legs[0];
        action.date = rows(book, first.span)[first.index].date.clone();
    }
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
        options: Vec::new(),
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
    let with_day = restates_its_day(book, &old_symbol, &action.date, removed);
    let (held_before, held_after, unreduced) = restate_rows(
        book,
        &old_symbol,
        &new_symbol,
        &action.date,
        with_day,
        ratio,
    );
    let done = Some((old_symbol.clone(), new_symbol.clone(), ratio));
    record.held_before = held_before;
    if unreduced > 0 {
        record.problems.push(unreduced_problem(unreduced));
    }
    scale_holdings(book, &old_symbol, &new_symbol, &action.date, ratio);
    adjust_options(
        book,
        &old_symbol,
        &new_symbol,
        &action.date,
        ratio,
        &mut record,
    );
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
        lot: None,
    };
    (record, Some(sale), done)
}

/// Whether the split restates the rows dated on its own day too, not only
/// those dated before it: yes when the broker's removed shares say they were
/// held at the split. A broker can post a buy on the split's own
/// day (it traded before the ex-date's open, or the feed dates the split by
/// its effective day), and a book that read it as after the split would
/// keep those shares unsplit. The day's rows count only when they make the
/// book's position equal what the broker removed and the earlier rows alone
/// do not, so a buy after the split on the same day stays after it.
fn restates_its_day(book: &ProviderTrades, old: &str, date: &str, removed: i64) -> bool {
    let earlier = held(book, old, date);
    if removed <= 0 || earlier == removed {
        return false;
    }
    let same_day: i64 = SPANS
        .iter()
        .flat_map(|&span| rows(book, span))
        // As in `held`: a row that is not VALID moved no shares.
        .filter(|t| t.valid && t.date == date && t.effect != Effect::Split)
        .map(|t| flow(t, old))
        .sum();
    same_day != 0 && earlier + same_day == removed
}

/// Where a split's restatement ends: the rows dated before `date`, and
/// those dated on it too when `with_day`.
#[derive(Clone, Copy)]
struct Cut<'a> {
    date: &'a str,
    with_day: bool,
}

/// The book's position in `symbol` from the rows dated before `date`.
fn held(book: &ProviderTrades, symbol: &str, date: &str) -> i64 {
    SPANS
        .iter()
        .flat_map(|&span| rows(book, span))
        .filter(|t| t.valid && t.date.as_str() < date && t.effect != Effect::Split)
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

/// Restate every row of `old` dated before `date` (and on it, `with_day`)
/// in the new shares, under `new`: the book's position before the split (old shares), after the
/// restatement (new shares), and the rows whose earlier ratio could not be
/// composed with this one.
fn restate_rows(
    book: &mut ProviderTrades,
    old: &str,
    new: &str,
    date: &str,
    with_day: bool,
    ratio: Ratio,
) -> (i64, i64, usize) {
    let (mut before, mut after, mut unreduced) = (0i64, 0i64, 0usize);
    for span in SPANS {
        let Some(rows) = rows_mut(book, span) else {
            continue;
        };
        for t in rows.iter_mut() {
            if !restate_row(
                t,
                old,
                new,
                Cut { date, with_day },
                ratio,
                &mut before,
                &mut after,
            ) {
                unreduced += 1;
            }
        }
    }
    (before, after, unreduced)
}

/// Restate one row of `old` dated before `date` (or on it, `with_day`), and
/// its share leg, in the
/// new shares with cumulative rounding over the running position `before`
/// (old shares) and `after` (new). `false` when the row had been restated
/// by an earlier split and the two ratios do not compose (an overflow): it
/// then keeps this split's ratio alone.
fn restate_row(
    t: &mut Trade,
    old: &str,
    new: &str,
    cut: Cut<'_>,
    ratio: Ratio,
    before: &mut i64,
    after: &mut i64,
) -> bool {
    let after_split = match t.date.as_str().cmp(cut.date) {
        std::cmp::Ordering::Less => false,
        std::cmp::Ordering::Equal => !cut.with_day,
        std::cmp::Ordering::Greater => true,
    };
    if t.effect == Effect::Split || after_split || t.date.is_empty() {
        return true;
    }
    // A row that is not VALID moves no position: it is restated on its own,
    // outside the running rounding, so it can neither raise a removed-shares
    // problem nor make a fraction.
    if !t.valid {
        if t.symbol == old && t.effect != Effect::Expiration {
            t.quantity = ratio.apply(t.quantity);
            t.symbol = new.to_string();
        }
        if let Some(d) = t.delivery.as_mut().filter(|d| d.symbol == old) {
            d.quantity = ratio.apply(d.quantity);
            d.symbol = new.to_string();
        }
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

/// Re-key the option contracts on the split instrument that are open
/// through the split. The OCC adjusts them: after a whole-number forward
/// split of `n` for 1 a contract becomes `n` contracts at the strike divided
/// by `n` on the same deliverable; after a reverse or fractional split the
/// count and strike stay and the deliverable changes, under an adjusted root
/// (`XYZ1`). The contract a later row of the book names wins: one on the
/// old or new root followed by digits (or on the new root, when the split
/// changed the ticker), with the same expiry, kind and strike. Failing
/// that, a whole-number forward split's contract is computed. Each open
/// contract's rows before the split are then restated under its new
/// contract, as the shares' are, so a later close, expiry, exercise or
/// assignment finds its lots and § 1091 sees one contract. Several
/// candidates is a problem the record names; none, after a reverse split,
/// leaves the contract as it was (no later row needs it).
fn adjust_options(
    book: &mut ProviderTrades,
    old: &str,
    new: &str,
    date: &str,
    ratio: Ratio,
    record: &mut SplitRecord,
) {
    use crate::contract::ContractId;
    let (mut before, mut after): (Vec<String>, Vec<String>) = (Vec::new(), Vec::new());
    for span in SPANS {
        for t in rows(book, span) {
            if t.effect == Effect::Split || ContractId::parse(&t.symbol).is_none() {
                continue;
            }
            let list = if t.date.as_str() < date {
                &mut before
            } else {
                &mut after
            };
            if !list.contains(&t.symbol) {
                list.push(t.symbol.clone());
            }
        }
    }
    let adjusted_root = |root: &str| {
        let digits = |rest: &str| !rest.is_empty() && rest.bytes().all(|b| b.is_ascii_digit());
        (new != old && root == new)
            || root.strip_prefix(old).is_some_and(digits)
            || root.strip_prefix(new).is_some_and(digits)
    };
    let whole_forward = (ratio.old == 1 && ratio.new > 1).then_some(ratio.new);
    // Every contract's new key, from the book as it stood before any is
    // moved: one contract's new key can be another's old one (a spread at
    // strikes 200 and 100 through a 2-for-1 split).
    let mut plans: Vec<OptionAdjustment> = Vec::new();
    for symbol in &before {
        let Some(id) = ContractId::parse(symbol) else {
            continue;
        };
        if id.root() != old || id.expiry() < date || held(book, symbol, date) == 0 {
            continue;
        }
        let candidates: Vec<&String> = after
            .iter()
            .filter(|s| !before.contains(s))
            .filter(|s| {
                ContractId::parse(s).is_some_and(|a| {
                    a.expiry() == id.expiry()
                        && a.kind() == id.kind()
                        && a.strike() == id.strike()
                        && adjusted_root(a.root())
                })
            })
            .collect();
        let one = Ratio::of(1, 1).expect("positive");
        let (to, by) = match (candidates.as_slice(), whole_forward) {
            ([c], _) => ((*c).clone(), one),
            ([], Some(n)) => match id.split_forward(new, n) {
                Some(c) => (c.to_string(), ratio),
                None => {
                    record.problems.push(format!(
                        "{symbol} was open through the split and its strike cannot be divided \
                         by {n}, so its lots keep the old contract"
                    ));
                    continue;
                }
            },
            ([], None) => continue,
            (several, _) => {
                record.problems.push(format!(
                    "{symbol} was open through the split and later rows name {} adjusted \
                         contracts that could be it, so its lots keep the old contract",
                    several.len()
                ));
                continue;
            }
        };
        plans.push(OptionAdjustment {
            from: symbol.clone(),
            to,
            ratio: by,
        });
    }
    // Each contract's rows go first under a key no row holds, then under
    // its new one, so a row is restated once and two contracts never merge.
    let parked = |i: usize| format!("\u{1}split {i}");
    for (i, plan) in plans.iter().enumerate() {
        let (_, _, unreduced) = restate_rows(book, &plan.from, &parked(i), date, false, plan.ratio);
        if unreduced > 0 {
            record.problems.push(unreduced_problem(unreduced));
        }
    }
    for (i, plan) in plans.iter().enumerate() {
        rename(book, &parked(i), &plan.to);
    }
    scale_held_options(book, date, &plans);
    record.options.extend(plans);
}

/// A positions capture taken before the split lists each re-keyed contract
/// under its old key and count: move it to the new key at the new count, so
/// the carried lots are checked against it.
fn scale_held_options(book: &mut ProviderTrades, date: &str, plans: &[OptionAdjustment]) {
    let Some(Holdings::Snapshot(held)) = book.history.as_mut().map(|h| &mut h.holdings) else {
        return;
    };
    if held.as_of.as_str() >= date {
        return;
    }
    let Ok(options) = held.options.as_mut() else {
        return;
    };
    // All taken out first, for the same reason the rows are parked.
    let moved: Vec<(String, i64)> = plans
        .iter()
        .filter_map(|p| {
            options
                .remove(&p.from)
                .map(|q| (p.to.clone(), p.ratio.apply(q)))
        })
        .collect();
    for (to, q) in moved {
        *options.entry(to).or_default() += q;
    }
    // The same for a quantity that did not parse: every key out, then in.
    let unknown: Vec<String> = plans
        .iter()
        .filter(|p| held.unknown.remove(&p.from))
        .map(|p| p.to.clone())
        .collect();
    held.unknown.extend(unknown);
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
    // A quantity that did not parse stays unverified under the new symbol.
    if old != new && held.unknown.remove(old) {
        held.unknown.insert(new.to_string());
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
mod tests;
