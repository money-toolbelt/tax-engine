//! Books per account, and shares moved between them in kind.
//!
//! **One FIFO book per account.** A brokerage login can hold several
//! accounts, and lots are identified per account: a sale in one account
//! never closes a lot bought in another. A provider that tags its rows with
//! their account ([`Trade::account`]) is split here into one book per
//! account before the replay. The default account keeps the provider's
//! name, so its history (captures from before the tags existed read that
//! account only) stays one book; every other account is
//! `<provider>:<account>`, shown by its label (`crate::books`), never by
//! its number.
//!
//! **A transfer is not a disposition.** An ACATS transfer moves the
//! shares, with their basis and acquisition date, from one broker to
//! another; the holder sells nothing (Pub 550, "Basis of Investment
//! Property", carries basis through a nontaxable transfer, and a covered
//! security's basis transfers with it under Treas. Reg. § 1.6045A-1). So the
//! engine never books a transfer as a sale. It links the two sides:
//!
//! - **Recorded on both sides**: a transfer out of one book and a transfer
//!   in to another, of the same symbol and quantity, dated within
//!   [`RECORD_WINDOW_DAYS`] of each other.
//! - **Inferred receipt**: the receiving broker may keep no record of an
//!   incoming transfer (Robinhood lists none for one into an account opened
//!   after its listing's accounts). The receipt is then inferred from the
//!   receiving book: a sale of the symbol it holds no lot for, or a
//!   positions capture holding more than its trades explain, on or after
//!   the transfer out (less [`EVIDENCE_LEAD_DAYS`]).
//! - **Unmatched**: no other book shows the shares. The lots still leave
//!   the sending book (its positions say they are gone) and are named; they
//!   are never booked as a sale.
//!
//! In the replay the sending book takes the lots out oldest first and the
//! receiving book takes them in at their own acquisition dates, keeping
//! their global lot ids, so a § 1091 deferral riding them, and the holding
//! period it tacks on, travels with them. The books are replayed senders
//! first ([`replay_order`]).

use std::collections::{BTreeMap, BTreeSet, VecDeque};

use super::wash::WashLog;
use super::{
    fmt_qty, iso_days, prorate, Amount, Effect, HeldBook, Holdings, Lot, LotHistory, Pair,
    ProviderTrades, RealizedYtd, Span, Term, Trade, TransferLeg, UnverifiedReason,
};

/// Days a transfer out and the receiving side's record of it may be apart:
/// an ACATS settles in a few business days, and each broker dates its own
/// side.
pub(super) const RECORD_WINDOW_DAYS: i64 = 10;

/// Days before the transfer out the receiving book's evidence may sit: the
/// receiving broker can post the shares before the sending one books the
/// out.
pub(super) const EVIDENCE_LEAD_DAYS: i64 = 3;

/// How a transfer's receiving side was found.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TransferFound {
    /// Both brokers record it.
    Recorded,
    /// Only the sender records it; the receipt was inferred from the
    /// receiving account's sales or positions.
    Inferred,
    /// No receiving side was found.
    Unmatched,
}

impl TransferFound {
    pub fn label(self) -> &'static str {
        match self {
            TransferFound::Recorded => "recorded",
            TransferFound::Inferred => "inferred",
            TransferFound::Unmatched => "unmatched",
        }
    }
}

/// One transfer of shares in kind, as the engine booked it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TransferRecord {
    pub symbol: String,
    /// Shares moved, positive millionths.
    pub quantity: i64,
    /// The sending book (`None` for an incoming transfer with no sender).
    pub from: Option<String>,
    /// The day the shares left the sending book.
    pub sent: Option<String>,
    /// The receiving book.
    pub to: Option<String>,
    /// The day the receiving book took the shares in.
    pub received: Option<String>,
    pub found: TransferFound,
    /// The provider's reference for the transfer, when it gives one.
    pub reference: Option<String>,
    /// The basis the moved lots carried (positive for a long's cost).
    pub basis: Amount,
    /// Lots (or parts of lots) moved.
    pub lots: usize,
    /// Shares sent beyond the lots the sending book held: they move with no
    /// basis, and a later sale of them finds no lot.
    pub uncovered: i64,
}

/// A fee a broker charged for moving an account's assets out. It is a cost
/// of the transfer, not of any lot: not added to basis, and not deductible
/// (an investment expense, a miscellaneous itemized deduction suspended by
/// IRC § 67(g)).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TransferFee {
    pub provider: String,
    pub date: String,
    /// Positive.
    pub amount: Amount,
    pub reference: Option<String>,
}

/// One book per account: each source whose trades name accounts
/// ([`Trade::account`]) splits into its default book (the rows naming none,
/// under the provider's name) and one book per named account. The adjacent
/// years' trades split the same way, and the positions evidence follows
/// ([`HeldBook::accounts`]). The parse-level counts stay on the default
/// book, so each is reported once.
pub(super) fn split_accounts(sources: &[ProviderTrades]) -> Vec<ProviderTrades> {
    let mut out = Vec::with_capacity(sources.len());
    for source in sources {
        // A row naming an account any capture marks as the default (or the
        // positions evidence does) belongs to the default book.
        let mut defaults = source.default_accounts.clone();
        if let Some(Holdings::Snapshot(book)) = source.history.as_ref().map(|h| &h.holdings) {
            defaults.extend(book.default_accounts.iter().cloned());
        }
        let owned;
        let source = if defaults.is_empty() {
            source
        } else {
            let mut s = source.clone();
            let clear = |rows: &mut Vec<Trade>| {
                for t in rows {
                    if t.account.as_ref().is_some_and(|a| defaults.contains(a)) {
                        t.account = None;
                    }
                }
            };
            clear(&mut s.trades);
            if let Some(h) = s.history.as_mut() {
                clear(&mut h.earlier);
                clear(&mut h.later);
            }
            owned = s;
            &owned
        };
        let hist = source.history.as_ref();
        let accounts: BTreeSet<&str> = source
            .trades
            .iter()
            .chain(
                hist.into_iter()
                    .flat_map(|h| h.earlier.iter().chain(&h.later)),
            )
            .filter_map(|t| t.account.as_deref())
            .collect();
        if accounts.is_empty() {
            out.push(source.clone());
            continue;
        }
        let pick = |trades: &[Trade], account: Option<&str>| -> Vec<Trade> {
            trades
                .iter()
                .filter(|t| t.account.as_deref() == account)
                .cloned()
                .collect()
        };
        let mut main = source.clone();
        main.trades = pick(&source.trades, None);
        if let Some(h) = main.history.as_mut() {
            h.earlier = pick(&h.earlier, None);
            h.later = pick(&h.later, None);
        }
        out.push(main);
        for account in accounts {
            let name = source.label.as_deref().unwrap_or(&source.provider);
            out.push(ProviderTrades {
                provider: crate::accounts::book_id(&source.provider, account),
                label: Some(
                    source
                        .account_labels
                        .get(account)
                        .cloned()
                        .unwrap_or_else(|| crate::accounts::bare_label(name, account)),
                ),
                trades: pick(&source.trades, Some(account)),
                caveat: source.caveat.clone(),
                as_of: source.as_of.clone(),
                history: hist.map(|h| LotHistory {
                    year: h.year,
                    earlier: pick(&h.earlier, Some(account)),
                    gap: h.gap,
                    later: pick(&h.later, Some(account)),
                    next_year: h.next_year,
                    holdings: account_holdings(&h.holdings, account),
                    feed_gaps: h.feed_gaps.clone(),
                    // The rows kept off the taxable books stay with the
                    // provider's own book, so the pass reads them once.
                    earlier_wash_only: Vec::new(),
                    later_wash_only: Vec::new(),
                }),
                ..ProviderTrades::default()
            });
        }
    }
    out
}

/// One account's holdings evidence out of its provider's capture. A capture
/// that tags its rows but lists nothing for the account held nothing
/// there; an untagged one cannot say.
fn account_holdings(holdings: &Holdings, account: &str) -> Holdings {
    match holdings {
        Holdings::Unverified(reason) => Holdings::Unverified(reason.clone()),
        Holdings::Snapshot(book) if !book.tagged => {
            Holdings::Unverified(UnverifiedReason::NoAccountTags {
                as_of: book.as_of.clone(),
            })
        }
        Holdings::Snapshot(book) => {
            Holdings::Snapshot(book.accounts.get(account).cloned().unwrap_or_else(|| {
                HeldBook {
                    as_of: book.as_of.clone(),
                    equities: BTreeMap::new(),
                    options: book
                        .options
                        .as_ref()
                        .map(|_| BTreeMap::new())
                        .map_err(Clone::clone),
                    unknown: BTreeSet::new(),
                    accounts: BTreeMap::new(),
                    tagged: false,
                    default_accounts: Default::default(),
                }
            }))
        }
    }
}

/// Where a trade sits among a book's rows: the year's own, or an earlier
/// year's capture (the next year's transfers are that year's to book).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct At {
    book: usize,
    span: Span,
    index: usize,
}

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

fn trade_at(books: &[ProviderTrades], at: At) -> &Trade {
    &rows(&books[at.book], at.span)[at.index]
}

/// Every transfer leg in the books' earlier years and year, one direction.
fn legs(books: &[ProviderTrades], outgoing: bool) -> Vec<At> {
    let mut found = Vec::new();
    for (book, b) in books.iter().enumerate() {
        for span in [Span::Earlier, Span::Year] {
            for (index, t) in rows(b, span).iter().enumerate() {
                if t.effect == Effect::Transfer
                    && t.valid
                    && t.quantity != 0
                    && (t.quantity < 0) == outgoing
                {
                    found.push(At { book, span, index });
                }
            }
        }
    }
    found.sort_by(|a, b| trade_at(books, *a).date.cmp(&trade_at(books, *b).date));
    found
}

fn set_link(books: &mut [ProviderTrades], at: At, link: usize) {
    if let Some(rows) = rows_mut(&mut books[at.book], at.span) {
        let leg = rows[at.index]
            .transfer
            .get_or_insert_with(TransferLeg::default);
        leg.link = Some(link);
    }
}

/// Link each transfer out to its receiving side: a recorded transfer in at
/// another book first, else a receipt inferred from the receiving book's
/// sales or positions, which is added to that book as a transfer row. Sets
/// [`TransferLeg::link`] on both sides; a leg left without one is
/// unmatched. Returns the number of links.
pub(super) fn link(books: &mut [ProviderTrades]) -> usize {
    let outs = legs(books, true);
    let ins = legs(books, false);
    let mut used = vec![false; ins.len()];
    let mut links = 0;
    let mut unlinked = Vec::new();
    for out in outs {
        let sent = trade_at(books, out).clone();
        let Some(sent_day) = iso_days(&sent.date) else {
            unlinked.push(out);
            continue;
        };
        let best = ins
            .iter()
            .enumerate()
            .filter(|(i, at)| !used[*i] && at.book != out.book)
            .filter_map(|(i, at)| {
                let t = trade_at(books, *at);
                let gap = (iso_days(&t.date)? - sent_day).abs();
                (t.symbol == sent.symbol
                    && t.quantity == -sent.quantity
                    && gap <= RECORD_WINDOW_DAYS)
                    .then_some((gap, i))
            })
            .min();
        match best {
            Some((_, i)) => {
                used[i] = true;
                set_link(books, out, links);
                set_link(books, ins[i], links);
                links += 1;
            }
            None => unlinked.push(out),
        }
    }
    for i in 0..unlinked.len() {
        let out = unlinked[i];
        let sent = trade_at(books, out).clone();
        let Some(receipt) = infer_receipt(books, out.book, &sent) else {
            continue;
        };
        set_link(books, out, links);
        let reference = sent.transfer.as_ref().and_then(|l| l.reference.clone());
        let book = &mut books[receipt.book];
        let account = book
            .trades
            .iter()
            .chain(book.history.iter().flat_map(|h| &h.earlier))
            .find_map(|t| t.account.clone());
        let row = Trade {
            date: receipt.date.clone(),
            time: None,
            symbol: sent.symbol.clone(),
            quantity: -sent.quantity,
            net_amount: Amount::ZERO,
            effect: Effect::Transfer,
            valid: true,
            expires: sent.expires.clone(),
            signing: super::CashSigning::DerivedAtLift,
            delivery: None,
            account,
            transfer: Some(TransferLeg {
                reference,
                link: Some(links),
                inferred: true,
            }),
            split: None,
            restated: None,
        };
        let year_start = book.history.as_ref().map(|h| format!("{}-01-01", h.year));
        let span = match year_start {
            Some(start) if receipt.date < start => Span::Earlier,
            _ => Span::Year,
        };
        if let Some(rows) = rows_mut(book, span) {
            // First on its day: the receipt comes before the sale it covers.
            let at = rows.partition_point(|t| t.date < receipt.date);
            rows.insert(at, row);
            // The rows after it moved down one: so does every later leg of
            // that book and span still waiting here.
            for later in &mut unlinked[i + 1..] {
                if later.book == receipt.book && later.span == span && later.index >= at {
                    later.index += 1;
                }
            }
        }
        links += 1;
    }
    links
}

/// A receipt the engine infers for a transfer out with no recorded
/// receiving side.
struct Receipt {
    book: usize,
    date: String,
}

/// The book the shares of `sent` most plausibly went to: another book whose
/// trades sell the symbol below zero, or whose positions capture holds more
/// of it than its trades explain, on or after the transfer out (less
/// [`EVIDENCE_LEAD_DAYS`]). A book whose evidence covers the whole quantity
/// wins over one that covers part; then the earliest evidence. `None` when
/// no book shows the shares.
fn infer_receipt(books: &[ProviderTrades], from: usize, sent: &Trade) -> Option<Receipt> {
    let quantity = -sent.quantity;
    let sent_day = iso_days(&sent.date)?;
    let from_day = sent_day - EVIDENCE_LEAD_DAYS;
    let mut best: Option<(bool, i64, usize, String)> = None;
    for (b, book) in books.iter().enumerate() {
        if b == from {
            continue;
        }
        let Some((shown, day, date)) = evidence(book, &sent.symbol, from_day) else {
            continue;
        };
        let key = (shown < quantity, day, b, date);
        if best.as_ref().is_none_or(|current| key < *current) {
            best = Some(key);
        }
    }
    let (_, day, book, date) = best?;
    // The receipt is booked on the transfer's day, or the evidence's when
    // that is earlier, so it precedes the sale it covers.
    let date = if day < sent_day {
        date
    } else {
        sent.date.clone()
    };
    Some(Receipt { book, date })
}

/// What one book shows of shares it never bought: the deepest its position
/// in `symbol` goes below zero from `from_day` on, or a positions capture
/// on or after it holding more than the trades explain. With the day and
/// date of the first such evidence.
fn evidence(book: &ProviderTrades, symbol: &str, from_day: i64) -> Option<(i64, i64, String)> {
    let mut trades: Vec<&Trade> = rows(book, Span::Earlier)
        .iter()
        .chain(rows(book, Span::Year))
        .filter(|t| t.valid && t.symbol == symbol)
        .collect();
    trades.sort_by(|a, b| a.date.cmp(&b.date));
    let mut position = 0i64;
    let mut deepest = 0i64;
    let mut first: Option<(i64, String)> = None;
    for t in &trades {
        let Some(day) = iso_days(&t.date) else {
            continue;
        };
        // A transfer in still waiting for its sender (its link is unset)
        // holds shares the book cannot account for either.
        position += t.quantity;
        if day >= from_day && position < 0 {
            deepest = deepest.max(-position);
            if first.is_none() {
                first = Some((day, t.date.clone()));
            }
        }
    }
    let mut shown = deepest;
    if let Some(Holdings::Snapshot(held)) = book.history.as_ref().map(|h| &h.holdings) {
        if let Some(day) = iso_days(&held.as_of).filter(|d| *d >= from_day) {
            let explained: i64 = trades
                .iter()
                .filter(|t| t.date.as_str() <= held.as_of.as_str())
                .map(|t| t.quantity)
                .sum();
            let excess = held.equities.get(symbol).copied().unwrap_or(0) - explained;
            if excess > 0 {
                shown = shown.max(excess);
                if first.as_ref().is_none_or(|(d, _)| day < *d) {
                    first = Some((day, held.as_of.clone()));
                }
            }
        }
    }
    let (day, date) = first?;
    (shown > 0).then_some((shown, day, date))
}

/// The order to replay the books in: every book that sends shares before
/// the book receiving them, so a receipt finds its lots waiting. Otherwise
/// the books keep their order. A cycle (shares sent each way) keeps the
/// remaining books in order; a receipt replayed before its sender is then
/// unmatched.
pub(super) fn replay_order(books: &[ProviderTrades]) -> Vec<usize> {
    // link → (sending book, receiving book)
    let mut ends: BTreeMap<usize, (Option<usize>, Option<usize>)> = BTreeMap::new();
    for (b, book) in books.iter().enumerate() {
        for span in [Span::Earlier, Span::Year] {
            for t in rows(book, span) {
                let Some(link) = t.transfer.as_ref().and_then(|l| l.link) else {
                    continue;
                };
                let end = ends.entry(link).or_default();
                if t.quantity < 0 {
                    end.0 = Some(b);
                } else {
                    end.1 = Some(b);
                }
            }
        }
    }
    let mut after: Vec<BTreeSet<usize>> = vec![BTreeSet::new(); books.len()];
    for (from, to) in ends.values() {
        if let (Some(from), Some(to)) = (from, to) {
            if from != to {
                after[*to].insert(*from);
            }
        }
    }
    let mut order = Vec::with_capacity(books.len());
    let mut placed = vec![false; books.len()];
    while order.len() < books.len() {
        let ready = (0..books.len())
            .find(|&b| !placed[b] && after[b].iter().all(|&s| placed[s]))
            .or_else(|| (0..books.len()).find(|&b| !placed[b]));
        let Some(b) = ready else { break };
        placed[b] = true;
        order.push(b);
    }
    order
}

/// Lots in flight between books, by link, from the sending book's replay to
/// the receiving one's.
#[derive(Default)]
pub(super) struct Transit {
    parcels: BTreeMap<usize, Parcel>,
}

/// The lots one transfer out took, and its record's place in
/// [`super::RealizedYtd::transfers`] (`None` for an earlier year's
/// transfer, which is that year's to report).
struct Parcel {
    lots: Vec<Lot>,
    /// Shares sent beyond the lots the sender held: they arrive with no
    /// basis.
    uncovered: i64,
    record: Option<usize>,
}

impl Transit {
    pub(super) fn send(
        &mut self,
        link: usize,
        lots: Vec<Lot>,
        uncovered: i64,
        record: Option<usize>,
    ) {
        self.parcels.insert(
            link,
            Parcel {
                lots,
                uncovered,
                record,
            },
        );
    }

    /// The parcel for `link`.
    fn receive(&mut self, link: usize) -> Option<Parcel> {
        self.parcels.remove(&link)
    }
}

/// What a transfer row moved into its book.
pub(super) struct Moved {
    /// The signed lot cash moved in (negative: a long's basis arriving;
    /// positive: one leaving), for the cash check.
    pub(super) cash: Amount,
    /// Shares that arrived with no basis (no sender found, or sent beyond
    /// the sender's lots): a later sale of them is an unmatched close,
    /// never a short sale.
    pub(super) unbased: i64,
}

/// Replay one transfer row against its book's queue for the symbol. A
/// transfer out takes the long lots oldest first, keeping each part's
/// share of its lot's cash, and hands them to the linked receipt, or, with
/// none, disposes of them as no sale. A transfer in takes its parcel's lots
/// at their own acquisition dates. Returns what the row moved ([`Moved`]).
pub(super) fn replay(
    trade: &Trade,
    span: Span,
    queue: &mut VecDeque<Lot>,
    provider: &str,
    out: &mut RealizedYtd,
    log: &mut WashLog,
    transit: &mut Transit,
) -> Moved {
    let leg = trade.transfer.clone().unwrap_or_default();
    let in_year = span == Span::Year;
    if trade.quantity < 0 {
        let mut left = -trade.quantity;
        let mut moved: Vec<Lot> = Vec::new();
        let mut i = 0;
        while left > 0 && i < queue.len() {
            if queue[i].direction != 1 {
                i += 1;
                continue;
            }
            let lot = &mut queue[i];
            let take = lot.qty_remaining.min(left);
            let share = if take == lot.qty_remaining {
                lot.net_remaining
            } else {
                prorate(lot.net_total, take, lot.qty_total)
            };
            lot.net_remaining = lot.net_remaining - share;
            lot.qty_remaining -= take;
            left -= take;
            let mut part = lot.clone();
            part.qty_remaining = take;
            part.net_remaining = share;
            moved.push(part);
            if lot.qty_remaining == 0 {
                queue.remove(i);
            } else {
                i += 1;
            }
        }
        let cash: Amount = moved.iter().map(|l| l.net_remaining).sum();
        let record = in_year.then(|| {
            out.transfers.push(TransferRecord {
                symbol: trade.symbol.clone(),
                quantity: -trade.quantity,
                from: Some(provider.to_string()),
                sent: Some(trade.date.clone()),
                to: None,
                received: None,
                found: TransferFound::Unmatched,
                reference: leg.reference.clone(),
                basis: -cash,
                lots: moved.len(),
                uncovered: left,
            });
            out.transfers.len() - 1
        });
        match leg.link {
            Some(link) => transit.send(link, moved, left, record),
            None => dispose(moved, trade, provider, span, out, log),
        }
        return Moved {
            cash: -cash,
            unbased: 0,
        };
    }
    let parcel = leg.link.and_then(|link| transit.receive(link));
    let Some(Parcel {
        lots,
        uncovered,
        record,
    }) = parcel
    else {
        if in_year {
            out.unmatched_incoming.push(TransferRecord {
                symbol: trade.symbol.clone(),
                quantity: trade.quantity,
                from: None,
                sent: None,
                to: Some(provider.to_string()),
                received: Some(trade.date.clone()),
                found: TransferFound::Unmatched,
                reference: leg.reference.clone(),
                basis: Amount::ZERO,
                lots: 0,
                uncovered: trade.quantity,
            });
        }
        return Moved {
            cash: Amount::ZERO,
            unbased: trade.quantity,
        };
    };
    if let Some(r) = record {
        let rec = &mut out.transfers[r];
        rec.to = Some(provider.to_string());
        rec.received = Some(trade.date.clone());
        rec.found = if leg.inferred {
            TransferFound::Inferred
        } else {
            TransferFound::Recorded
        };
    }
    let mut cash = Amount::ZERO;
    for mut lot in lots {
        cash += lot.net_remaining;
        // Taken in this year, its cash is the transfer's in the cash check;
        // taken in an earlier year, it was carried into this one.
        lot.received = in_year;
        // FIFO by acquisition: the lot goes in at its own date.
        let at = queue
            .iter()
            .position(|held| held.date > lot.date)
            .unwrap_or(queue.len());
        queue.insert(at, lot);
    }
    Moved {
        cash,
        unbased: uncovered,
    }
}

/// The transfer warnings: what moved and how its receiving side was found,
/// what moved with no receiving side, what arrived with no sender, and the
/// transfer fees.
pub(super) fn push_warnings(out: &mut RealizedYtd) {
    let book = |b: &Option<String>| {
        b.as_deref()
            .map_or_else(|| "?".to_string(), |b| out.label(b))
    };
    let mut found = Vec::new();
    let mut unmatched = Vec::new();
    for t in &out.transfers {
        let mut line = format!(
            "{} {} from {} on {}",
            fmt_qty(t.quantity),
            t.symbol,
            book(&t.from),
            t.sent.as_deref().unwrap_or("?"),
        );
        if t.found == TransferFound::Unmatched {
            line.push_str(&format!(", {} of basis", t.basis.money()));
            unmatched.push(line);
            continue;
        }
        line.push_str(&format!(
            " to {} on {} ({}), {} of basis in {} lot(s)",
            book(&t.to),
            t.received.as_deref().unwrap_or("?"),
            t.found.label(),
            t.basis.money(),
            t.lots,
        ));
        if t.uncovered > 0 {
            line.push_str(&format!(
                ", {} share(s) beyond the lots the sending account held, moved with no basis",
                fmt_qty(t.uncovered)
            ));
        }
        found.push(line);
    }
    let incoming: Vec<String> = out
        .unmatched_incoming
        .iter()
        .map(|t| {
            format!(
                "{} {} into {} on {}",
                fmt_qty(t.quantity),
                t.symbol,
                book(&t.to),
                t.received.as_deref().unwrap_or("?"),
            )
        })
        .collect();
    let fees: Vec<String> = out
        .transfer_fees
        .iter()
        .map(|f| {
            format!(
                "{} {} on {}",
                out.label(&f.provider),
                f.amount.money(),
                f.date
            )
        })
        .collect();
    let mut push = |code: &str, message: String| {
        out.warnings.push(super::Warning {
            code: code.into(),
            message,
        });
    };
    if !found.is_empty() {
        push(
            "realized_transfers",
            format!(
                "shares moved between accounts in kind (ACATS), which is not a sale: the lots, \
                 with their basis, acquisition dates and any § 1091 adjustment, moved from the \
                 sending account's book to the receiving one's, and a later sale there pairs \
                 against them: {}. An inferred receipt has no record at the receiving broker; \
                 it was read from that account's sales or positions. Check that the receiving \
                 broker's 1099-B reports the same basis and dates",
                found.join("; ")
            ),
        );
    }
    if !unmatched.is_empty() {
        push(
            "realized_transfer_unmatched",
            format!(
                "shares transferred out with no receiving account among the captures: {}. They \
                 left the sending account's book and are booked as NO sale (no gain or loss, no \
                 Form 8949 row). A sale of them at the receiving broker finds no lot until that \
                 account is captured (`tax pull` with its provider CLI)",
                unmatched.join("; ")
            ),
        );
    }
    if !incoming.is_empty() {
        push(
            "realized_transfer_in_unmatched",
            format!(
                "shares transferred in with no sending account among the captures: {}. They \
                 carry no basis here, so a sale of them is an unmatched close; the basis is on \
                 the sending broker's records and the receiving broker's 1099-B",
                incoming.join("; ")
            ),
        );
    }
    if !fees.is_empty() {
        push(
            "realized_transfer_fees",
            format!(
                "transfer fees charged for moving an account: {}. A fee for moving an account \
                 is part of no lot's basis and is not deductible (an investment expense, a \
                 miscellaneous itemized deduction suspended by IRC § 67(g)); it is in no figure",
                fees.join("; ")
            ),
        );
    }
}

/// Lots sent with no receiving side: gone from the book, and no sale. Each
/// enters the pairs and the wash log as a disposition of its lot, like a
/// phantom lot (so the lot's share order stays exact), and leaves with the
/// transfer slices; the wash pass never reads it as replacement capacity.
fn dispose(
    moved: Vec<Lot>,
    trade: &Trade,
    provider: &str,
    span: Span,
    out: &mut RealizedYtd,
    log: &mut WashLog,
) {
    for lot in moved {
        let id = out.pairs.len();
        out.pairs.push(Pair {
            provider: provider.to_string(),
            symbol: trade.symbol.clone(),
            opened: lot.date.clone(),
            closed: trade.date.clone(),
            quantity: lot.qty_remaining,
            open_cash: lot.net_remaining,
            close_cash: -lot.net_remaining,
            short_sale: false,
            term: Term::Unknown,
            section_1256: None,
            wash_disallowed: Amount::ZERO,
            wash_basis: Amount::ZERO,
            wash_tacked_days: 0,
            span,
            transfer: true,
            restated: None,
        });
        log.pair_lot.push(lot.id);
        log.lots[lot.id].pairs.push((id, lot.qty_remaining));
        log.disposed.push(id);
    }
}

#[cfg(test)]
mod tests {
    use super::super::tests::trade;
    use super::super::*;
    use super::*;

    fn book(provider: &str, trades: Vec<Trade>) -> ProviderTrades {
        ProviderTrades {
            provider: provider.into(),
            trades,
            ..ProviderTrades::default()
        }
    }

    fn transfer(date: &str, symbol: &str, qty: &str) -> Trade {
        let mut t = trade(date, symbol, qty, "0", Effect::Transfer);
        t.signing = CashSigning::DerivedAtLift;
        t.transfer = Some(TransferLeg::default());
        t
    }

    fn in_account(mut t: Trade, account: &str) -> Trade {
        t.account = Some(account.into());
        t
    }

    #[test]
    fn rows_naming_an_account_split_into_its_own_book() {
        let source = book(
            "brk",
            vec![
                trade("2026-02-01", "AAA", "1", "-10", Effect::Infer),
                in_account(trade("2026-02-02", "AAA", "2", "-20", Effect::Infer), "X1"),
            ],
        );
        let books = split_accounts(&[source]);
        assert_eq!(books.len(), 2);
        assert_eq!(books[0].provider, "brk");
        assert_eq!(books[0].trades.len(), 1);
        assert_eq!(books[1].provider, "brk:X1");
        assert_eq!(books[1].trades[0].quantity, parse_qty("2").unwrap());
    }

    #[test]
    fn each_book_carries_its_label_and_none_shows_the_account_number() {
        let mut source = book(
            "brk",
            vec![
                trade("2026-02-01", "AAA", "1", "-10", Effect::Infer),
                in_account(
                    trade("2026-02-02", "AAA", "2", "-20", Effect::Infer),
                    "ACCT0001",
                ),
                in_account(
                    trade("2026-02-03", "AAA", "3", "-30", Effect::Infer),
                    "ACCT0002",
                ),
            ],
        );
        source.label = Some("Sample Broker".into());
        source
            .account_labels
            .insert("ACCT0001".into(), "Sample Broker · Sample Nickname".into());
        let books = split_accounts(std::slice::from_ref(&source));
        let labels: Vec<Option<&str>> = books.iter().map(|b| b.label.as_deref()).collect();
        assert_eq!(
            labels,
            [
                Some("Sample Broker"),
                Some("Sample Broker · Sample Nickname"),
                // An account no reader labelled: its last four digits.
                Some("Sample Broker · account …0002"),
            ]
        );
        let r = compute(&[source], "2026-03-01");
        assert_eq!(r.label("brk:ACCT0001"), "Sample Broker · Sample Nickname");
        assert_eq!(r.label("brk:ACCT0002"), "Sample Broker · account …0002");
        assert_eq!(r.label("brk"), "Sample Broker");
        // A book the year never saw falls back the same way.
        assert_eq!(r.label("brk:ACCT0009"), "brk · account …0009");
    }

    #[test]
    fn a_recorded_pair_links_across_books_within_the_window() {
        let mut books = vec![
            book("one", vec![transfer("2026-03-02", "AAA", "-5")]),
            book(
                "two",
                vec![
                    // Wrong quantity, then out of the window: neither links.
                    transfer("2026-03-03", "AAA", "4"),
                    transfer("2026-04-01", "AAA", "5"),
                    transfer("2026-03-05", "AAA", "5"),
                ],
            ),
        ];
        assert_eq!(link(&mut books), 1);
        let link_of = |t: &Trade| t.transfer.as_ref().and_then(|l| l.link);
        assert_eq!(link_of(&books[0].trades[0]), Some(0));
        assert_eq!(link_of(&books[1].trades[2]), Some(0));
        assert_eq!(link_of(&books[1].trades[0]), None);
        assert_eq!(replay_order(&books), vec![0, 1]);
    }

    #[test]
    fn a_receipt_is_inferred_from_a_sale_with_no_lot() {
        let mut books = vec![
            book(
                "two",
                vec![trade("2026-03-09", "AAA", "-5", "60", Effect::Infer)],
            ),
            book(
                "one",
                vec![
                    trade("2026-01-05", "AAA", "5", "-50", Effect::Infer),
                    transfer("2026-03-02", "AAA", "-5"),
                ],
            ),
        ];
        assert_eq!(link(&mut books), 1);
        let received = &books[0].trades[0];
        assert_eq!(received.effect, Effect::Transfer);
        assert_eq!(received.date, "2026-03-02");
        assert_eq!(received.quantity, parse_qty("5").unwrap());
        assert!(received.transfer.as_ref().is_some_and(|l| l.inferred));
        // The sender replays first.
        assert_eq!(replay_order(&books), vec![1, 0]);
    }

    #[test]
    fn no_evidence_leaves_the_transfer_unlinked() {
        let mut books = vec![
            book("one", vec![transfer("2026-03-02", "AAA", "-5")]),
            book(
                "two",
                vec![
                    // A sale covered by the book's own buy: no evidence.
                    trade("2026-03-04", "AAA", "1", "-10", Effect::Infer),
                    trade("2026-03-05", "AAA", "-1", "11", Effect::Infer),
                ],
            ),
        ];
        assert_eq!(link(&mut books), 0);
    }
}
