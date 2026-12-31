//! The replay: each provider's trades matched into lots and pairs, the
//! wash-sale pass over them, and the cash checks.

use super::*;

/// An open lot awaiting closes: what remains of one OPENING trade.
#[derive(Debug, Clone)]
pub(super) struct Lot {
    /// The GLOBAL id in the wash log (index into `WashLog::lots`).
    pub(super) id: usize,
    /// +1 long (opened by a buy), −1 short (opened by a sell).
    pub(super) direction: i8,
    /// The instrument's expiration date, when it has one (options).
    pub(super) expires: Option<String>,
    /// Unmatched quantity, positive millionths.
    pub(super) qty_remaining: i64,
    pub(super) qty_total: i64,
    /// The opening trade's full cash flow — the pro-rata base.
    pub(super) net_total: Amount,
    /// Cash flow not yet consumed by matches. Tracking the remainder (instead
    /// of re-prorating) keeps a fully-consumed lot's shares summing exactly to
    /// its `net_total`, so no rounding drift leaks into the total.
    pub(super) net_remaining: Amount,
    /// A § 1256 contract: open at year end means marked to market.
    pub(super) section_1256: bool,
    /// The opening trade's date.
    pub(super) date: String,
    /// The capture the opening came from.
    pub(super) span: Span,
    /// The lot arrived in this book by a transfer in kind: its cash was
    /// carried in by the transfer, not by the book's own trades or its
    /// earlier years (the cash check counts it apart).
    pub(super) received: bool,
    /// The provider's key for the lot ([`Trade::lot`]), when it names one.
    pub(super) key: Option<String>,
}

/// The queue position of the next lot a close of `direction` takes for
/// `wanted` shares: the lot the sale names ([`LotRef::key`]); else one
/// acquired on the day it names whose basis for those shares is the cost it
/// names (within a cent), so same-day lots of different basis are told
/// apart; else any lot acquired that day; else the oldest.
fn next_lot(
    queue: &VecDeque<Lot>,
    direction: i8,
    named: Option<&LotRef>,
    wanted: i64,
) -> Option<usize> {
    let open = |lot: &Lot| lot.direction == direction;
    let that_day = |lot: &Lot, r: &LotRef| open(lot) && lot.date == r.acquired;
    let fits = |lot: &Lot, cost: Amount| {
        lot.qty_remaining >= wanted
            && (prorate(lot.net_total, wanted, lot.qty_total).abs() - cost).abs()
                <= Amount::from_cents(1)
    };
    named
        .and_then(|r| {
            queue
                .iter()
                .position(|lot| open(lot) && lot.key.as_deref() == Some(r.key.as_str()))
                .or_else(|| {
                    let cost = r.cost?;
                    queue
                        .iter()
                        .position(|lot| that_day(lot, r) && fits(lot, cost))
                })
                .or_else(|| queue.iter().position(|lot| that_day(lot, r)))
        })
        .or_else(|| queue.iter().position(open))
}

/// A lot open at the end of the year, as the FIFO book left it — the cash
/// side of an [`OpenLot`]; the wash pass supplies the rest.
pub(super) struct LotEnd {
    pub(super) id: usize,
    pub(super) provider: String,
    pub(super) symbol: String,
    pub(super) short: bool,
    pub(super) opened: String,
    pub(super) expires: Option<String>,
    /// Shares of the lot sold before the end, so the open shares are
    /// `[closed, closed + open)` in the lot's share order.
    pub(super) closed: i64,
    pub(super) open: i64,
    pub(super) net_remaining: Amount,
}

/// `net × part / whole`, rounded half away from zero — the pro-rata share of a
/// cash flow for a partial match. `whole` is never zero (a zero-quantity row
/// fails the shape check before matching).
pub(super) fn prorate(net: Amount, part: i64, whole: i64) -> Amount {
    net.scaled(part, whole)
}

/// Split `total` over `weights` pro-rata; the last weight takes the
/// remainder, so the parts always sum to `total` exactly.
pub(crate) fn split_by(total: Amount, weights: &[i64]) -> Vec<Amount> {
    let whole: i64 = weights.iter().sum();
    let mut parts = Vec::with_capacity(weights.len());
    let mut given = Amount::ZERO;
    for (i, &w) in weights.iter().enumerate() {
        let part = if i + 1 == weights.len() || whole == 0 {
            total - given
        } else {
            prorate(total, w, whole)
        };
        given += part;
        parts.push(part);
    }
    parts
}

pub(super) fn sign(n: i64) -> i8 {
    match n {
        0 => 0,
        n if n > 0 => 1,
        _ => -1,
    }
}

/// Compute the year's realized P/L from every provider's captured trades,
/// with § 1091 under the default [`WashIdentity::Exact`] reading.
/// Matching never crosses providers: a symbol at one brokerage is a separate
/// position from the same symbol at another.
pub fn compute(sources: &[ProviderTrades], as_of: &str) -> RealizedYtd {
    compute_with(sources, as_of, WashIdentity::Exact)
}

/// [`compute`] under a chosen "substantially identical" reading. The
/// figure, the pairs and the Form 8949 rows follow `identity`; the
/// [`WashIdentity::Broad`] totals are always computed beside it
/// (`wash_sales.broad`) so the stricter reading's size is visible either
/// way.
pub fn compute_with(
    sources: &[ProviderTrades],
    as_of: &str,
    identity: WashIdentity,
) -> RealizedYtd {
    // One book per account, and the transfers between books linked (the
    // `transfer` submodule): the books are replayed senders first.
    let mut books = transfer::split_accounts(sources);
    transfer::link(&mut books);
    // Each book's splits, before the replay: its earlier rows restated in
    // the new shares, the fraction paid in cash booked as its sale.
    let splits = split::restate(&mut books);
    let order = transfer::replay_order(&books);
    let sources = &books;
    let mut out = RealizedYtd {
        short_term: Amount::ZERO,
        long_term: Amount::ZERO,
        trades: 0,
        matched_pairs: 0,
        unmatched_closes: 0,
        excluded_cash_flow: Amount::ZERO,
        unmatched_cash: Amount::ZERO,
        open_cost_basis: Amount::ZERO,
        unresolved_options: Amount::ZERO,
        unresolved_option_lots: 0,
        skipped_invalid: 0,
        sign_violations: 0,
        providers: sources.iter().map(|s| s.provider.clone()).collect(),
        labels: sources
            .iter()
            .map(|s| (s.provider.clone(), book_name(s)))
            .collect(),
        wash_sales: WashSales::default(),
        section_1256: Section1256::default(),
        pairs: Vec::new(),
        open_lots: Vec::new(),
        phantom_lots: Vec::new(),
        history: Vec::new(),
        transfers: Vec::new(),
        unmatched_incoming: Vec::new(),
        splits: Vec::new(),
        transfer_fees: Vec::new(),
        sheltered_rows: BTreeMap::new(),
        other_registration_rows: BTreeMap::new(),
        education_rows: BTreeMap::new(),
        unstamped_rows: BTreeMap::new(),
        warnings: Vec::new(),
    };
    let mut transit = transfer::Transit::default();
    let mut tally = Section1256Tally::new();
    let mut skips = SkipCounts::default();
    let mut caveats: Vec<String> = Vec::new();
    let mut ends: Vec<LotEnd> = Vec::new();
    // The cross-provider wash log: § 1091 spans brokerages and accounts, and
    // the capture sees every linked book — so the events collect GLOBALLY
    // and the wash pass runs once over the household.
    let mut log = WashLog::default();
    for source in order.iter().map(|&b| &sources[b]) {
        out.transfer_fees
            .extend(source.transfer_fees.iter().cloned());
        for (kind, rows) in &source.sheltered_rows {
            *out.sheltered_rows.entry(kind.clone()).or_default() += rows;
        }
        for (kind, rows) in &source.other_registration_rows {
            *out.other_registration_rows.entry(kind.clone()).or_default() += rows;
        }
        for (kind, rows) in &source.education_rows {
            *out.education_rows.entry(kind.clone()).or_default() += rows;
        }
        for (kind, rows) in &source.unstamped_rows {
            *out.unstamped_rows.entry(kind.clone()).or_default() += rows;
        }
        // The CLI's own warning that its feed may be incomplete: a missing
        // trade moves this figure, so it is named, never assumed absent.
        if !source.feed_warnings.is_empty() {
            let warned = [crate::feed_warning::Warned {
                provider: book_name(source),
                feed: "transactions".to_string(),
                warnings: source.feed_warnings.clone(),
            }];
            out.warnings.extend(
                crate::feed_warning::note(
                    &warned,
                    "a trade it missed is not in this figure; re-run `tax pull` once the CLI \
                     reads the feed whole",
                )
                .map(|message| Warning {
                    code: "realized_feed_warnings".into(),
                    message,
                }),
            );
        }
        skips.non_trade += source.non_trade_rows;
        skips.malformed += source.malformed_rows;
        skips.unreadable += source
            .unreadable_sources
            .saturating_sub(source.unscoped_feeds.len());
        skips.unscoped.extend(
            source
                .unscoped_feeds
                .iter()
                .map(|schema| (source.provider.clone(), book_name(source), *schema)),
        );

        skips.unknown_state += source.unknown_state_rows;
        if let Some(line) = leg_estimate_line(source) {
            skips.leg_estimates.push(line);
        }
        if source.unidentified.rows > 0 {
            skips.unidentified.push(format!(
                "{}: {} row(s), net cash {}",
                book_name(source),
                source.unidentified.rows,
                source.unidentified.cash.money(),
            ));
        }
        // An account book carries its provider's caveat: said once.
        if let Some(c) = source.caveat.as_ref().filter(|c| !caveats.contains(c)) {
            caveats.push(c.clone());
        }
        for inst in &source.section_1256_non_trade {
            if let Some(kind) = section_1256_kind(&inst.symbol, inst.is_option) {
                out.section_1256.non_trade_rows += 1;
                let key = (source.provider.clone(), root_of(&inst.symbol), kind);
                tally.entry(key).or_default().1 += 1;
            }
        }
        let history = compute_provider(
            source,
            as_of,
            &mut out,
            &mut log,
            &mut tally,
            &mut ends,
            &mut transit,
        );
        out.history.push(history);
    }
    // The retirement and unstated accounts' purchases, after every book's
    // own openings (see `wash_only_opens`).
    let wash_only = wash_only_opens(sources, &order, &mut log);
    // The § 1091 pass over the whole book; the year's figure is raised by
    // exactly the loss slice deferred into still-open replacement basis
    // and the loss washed against a retirement account's purchase.
    // The stricter reading runs on an untouched copy of the pairs first.
    let broad = (identity != WashIdentity::Broad).then(|| {
        let mut shadow = out.pairs.clone();
        wash_pass(&log, &mut shadow, WashIdentity::Broad).totals()
    });
    out.wash_sales = wash_pass(&log, &mut out.pairs, identity);
    out.wash_sales.broad = broad.unwrap_or_else(|| out.wash_sales.totals());
    out.open_lots = open_lots(&ends, &out.wash_sales.open_claims);
    // Only the year's own sales leave the engine; the earlier years' pairs
    // were replayed for the deferrals they pass on.
    // An exercise or assignment's transfer slices are no sale either.
    out.pairs.retain(|p| p.span == Span::Year && !p.transfer);
    // The split by holding period, after § 1091: a W adjustment moves with
    // the pair it lands on, and a replacement's term counts the washed
    // shares' tacked holding period (§ 1223(3)). The figure is the pairs'
    // gain: a loss deferred out of the year (into shares held at its end or
    // bought after it) stays in the disallowed sale's W adjustment, so it
    // raises the term of the sale it was disallowed on.
    // A § 1256 pair keeps its holding period on the pair, but the figure
    // splits those pairs' net 60/40 instead (§ 1256(a)(3)).
    for pair in &mut out.pairs {
        pair.term = Term::of(&pair.acquired(), &pair.closed);
    }
    section_1256_closes(&mut out, tally);
    let (short, long) = holding_period_sums(&out.pairs);
    out.short_term = short + out.section_1256.short_term;
    out.long_term = long + out.section_1256.long_term;
    out.open_cost_basis +=
        out.wash_sales.deferred_into_open_basis + out.wash_sales.carried_into_open_basis;
    skips.undated_wash = log.undated;
    skips.unstated_buys = unstated_buys(&out.wash_sales, &wash_only);
    push_warnings(&mut out, &skips, &caveats);
    out.splits = splits;
    if let Some(w) = split::warning(&out.splits) {
        out.warnings.push(w);
    }
    out
}

/// Why the wash pass did not apply a purchase kept off the taxable books.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub(super) enum Unapplied {
    /// The feed does not state the account's tax status.
    Unstamped,
    /// A retirement account that is someone else's: a minor's or custodial
    /// IRA, or one a trust or an estate inherited.
    NotHousehold,
    /// A retirement account whose registration the engine does not place.
    Unplaced,
}

/// A purchase kept off the taxable books ([`ProviderTrades::wash_only`])
/// that entered the wash log and is not applied: what the warnings name it
/// by.
pub(super) struct WashOnlyOpen {
    pub(super) lot: usize,
    pub(super) why: Unapplied,
    /// The account's registration, when the row names one and it matters
    /// to why.
    pub(super) registration: String,
    /// How its account is shown (`crate::books`).
    pub(super) shown: String,
    pub(super) symbol: String,
    pub(super) date: String,
    /// Positive millionths.
    pub(super) quantity: i64,
}

/// Puts each book's retirement and unstated accounts' purchases into the
/// wash log as lots of their own ([`Held`]), after every taxable opening,
/// so within a day the pass matches a taxable purchase first. Only a
/// return taxpayer's own retirement account is applied
/// ([`WashOnlyTrade::applies`]); every other purchase enters as
/// [`Held::Unstated`] and comes back for the warnings to name. Only
/// acquisitions count ([`Trade::acquisitions`], as in the loss-harvest
/// look-back): a sale inside the account realizes nothing and frees no
/// capacity. The earlier years' purchases enter too, so their own washes
/// use them up in order, and the next year's within the wash window of the
/// year end. A § 1256 contract is no replacement (§ 1256(f)(5)), and a row
/// the replay would not act on (not valid, or of a shape it excludes) is
/// none either.
pub(super) fn wash_only_opens(
    books: &[ProviderTrades],
    order: &[usize],
    log: &mut WashLog,
) -> Vec<WashOnlyOpen> {
    let mut named = Vec::new();
    for book in order.iter().map(|&b| &books[b]) {
        let hist = book.history.as_ref();
        let later_through = hist
            .and_then(|h| iso_days(&format!("{}-12-31", h.year)))
            .map(|day| day + WASH_WINDOW_DAYS);
        let later = hist
            .map_or(&[][..], |h| &h.later_wash_only)
            .iter()
            .filter(|w| match (iso_days(&w.trade.date), later_through) {
                (Some(day), Some(last)) => day <= last,
                (None, _) => true,
                (Some(_), None) => false,
            });
        let rows = hist
            .map_or(&[][..], |h| &h.earlier_wash_only)
            .iter()
            .map(|w| (Span::Earlier, w))
            .chain(book.wash_only.iter().map(|w| (Span::Year, w)))
            .chain(later.map(|w| (Span::Later, w)));
        for (span, w) in rows {
            let t = &w.trade;
            if !replayable(t) {
                continue;
            }
            let held = if w.applies() {
                Held::Retirement
            } else {
                Held::Unstated
            };
            let (why, registration) = match &w.owner {
                _ if !w.retirement => (Unapplied::Unstamped, ""),
                WashOwner::Other(reg) => (Unapplied::NotHousehold, reg.as_str()),
                WashOwner::Unknown(reg) => (Unapplied::Unplaced, reg.as_str()),
                WashOwner::Household => (Unapplied::Unplaced, ""),
            };
            for (symbol, quantity) in t.acquisitions() {
                // The row's own instrument is an option when it expires; an
                // exercise's received shares are the underlying's.
                let option = symbol == t.symbol && t.expires.is_some();
                if section_1256_kind(symbol, option).is_some() {
                    continue;
                }
                let Some(day) = iso_days(&t.date) else {
                    if held == Held::Retirement {
                        log.undated.record(span);
                    }
                    continue;
                };
                let lot = log.lots.len();
                log.lots.push(LotState {
                    open_remaining: quantity,
                    unresolved: false,
                    span,
                    pairs: Vec::new(),
                    held,
                    purchase: None,
                });
                log.opens.push(OpenEvent {
                    symbol: symbol.to_string(),
                    option,
                    day,
                    direction: 1,
                    lot,
                });
                if held == Held::Unstated {
                    named.push(WashOnlyOpen {
                        lot,
                        why,
                        registration: registration.to_string(),
                        shown: account_shown(book, t.account.as_deref()),
                        symbol: symbol.to_string(),
                        date: t.date.clone(),
                        quantity,
                    });
                }
            }
        }
    }
    named
}

/// How the account a row kept off the taxable books names is shown: its
/// label from the provider's account facts, else the provider and its last
/// four digits; the provider's own book when the row names none.
pub(super) fn account_shown(book: &ProviderTrades, account: Option<&str>) -> String {
    match account {
        Some(number) => book.account_labels.get(number).cloned().unwrap_or_else(|| {
            crate::accounts::bare_label(book.label.as_deref().unwrap_or(&book.provider), number)
        }),
        None => book_name(book),
    }
}

/// How many purchases the unapplied-purchases warning names for each reason
/// before "and N more".
pub(super) const UNSTATED_BUYS_NAMED: usize = 8;

/// The unapplied purchases the pass met inside a loss's window, one line
/// each, grouped by why they were not applied (each group in date order,
/// the first [`UNSTATED_BUYS_NAMED`], then a count of the rest).
pub(super) fn unstated_buys(
    wash: &WashSales,
    opens: &[WashOnlyOpen],
) -> BTreeMap<Unapplied, Vec<String>> {
    let mut met: BTreeMap<Unapplied, Vec<&WashOnlyOpen>> = BTreeMap::new();
    for o in opens.iter().filter(|o| wash.unstated.contains(&o.lot)) {
        met.entry(o.why).or_default().push(o);
    }
    met.into_iter()
        .map(|(why, mut buys)| {
            buys.sort_by(|a, b| a.date.cmp(&b.date));
            let mut lines: Vec<String> = buys
                .iter()
                .take(UNSTATED_BUYS_NAMED)
                .map(|o| {
                    let registration = if o.registration.is_empty() {
                        String::new()
                    } else {
                        format!(" (`{}`)", o.registration)
                    };
                    format!(
                        "{} {} on {} at {}{registration}",
                        fmt_qty(o.quantity),
                        o.symbol,
                        o.date,
                        o.shown
                    )
                })
                .collect();
            if buys.len() > UNSTATED_BUYS_NAMED {
                lines.push(format!("and {} more", buys.len() - UNSTATED_BUYS_NAMED));
            }
            (why, lines)
        })
        .collect()
}

/// The year's closed § 1256 slices into [`RealizedYtd::section_1256`]: the
/// net and its 60/40 split ([`section_1256_long_part`]), which the year's
/// `short_term` and `long_term` take as their § 1256 part, per instrument,
/// and the slices whose lot predates the year (their prior-year mark is not
/// captured). Folds the row tally into the instrument list.
pub(super) fn section_1256_closes(out: &mut RealizedYtd, mut tally: Section1256Tally) {
    let mut net = Amount::ZERO;
    let s = &mut out.section_1256;
    for pair in &out.pairs {
        let Some(kind) = pair.section_1256 else {
            continue;
        };
        let gain = pair.gain();
        net += gain;
        s.pairs += 1;
        if pair.opened.get(..4) < pair.closed.get(..4) {
            s.carried_pairs += 1;
            s.carried_pl += gain;
        }
        let entry = tally
            .entry((pair.provider.clone(), root_of(&pair.symbol), kind))
            .or_default();
        entry.2 += 1;
        entry.3 += gain;
    }
    s.matched_pl = net;
    s.long_term = section_1256_long_part(net);
    s.short_term = net - s.long_term;
    s.instruments = tally
        .into_iter()
        .map(
            |((provider, root, kind), (trade_rows, non_trade_rows, pairs, pl))| {
                Section1256Instrument {
                    provider,
                    root,
                    kind,
                    trade_rows,
                    non_trade_rows,
                    pairs,
                    pl,
                }
            },
        )
        .collect();
}

/// One thing the replay counts toward the year's figures.
pub(super) enum Count {
    /// A valid trade row, and its § 1256 instrument (root, kind) if it is one.
    Trade(Option<(String, Section1256Kind)>),
    /// A row with a non-VALID status.
    Invalid,
    /// A row failing the sign/shape check, with the closing cash it excludes.
    SignViolation(Amount),
    /// A close consuming (part of) a lot opened in the given capture.
    Matched(Span),
    /// A close with shares no lot was found for, and the cash excluded.
    Unmatched(Amount),
}

/// The year's own counts. [`YearCounts::record`] takes each event's span
/// and drops the earlier and next years' captures, so the replay records
/// every event without a year check and a new count cannot miss the filter.
#[derive(Default)]
pub(super) struct YearCounts {
    pub(super) trades: usize,
    pub(super) skipped_invalid: usize,
    pub(super) sign_violations: usize,
    pub(super) excluded_cash_flow: Amount,
    pub(super) matched_pairs: usize,
    pub(super) prior_lots_closed: usize,
    pub(super) unmatched_closes: usize,
    /// The unmatched closes' share of `excluded_cash_flow`.
    pub(super) unmatched_cash: Amount,
    pub(super) section_1256_rows: Vec<(String, Section1256Kind)>,
}

impl YearCounts {
    pub(super) fn record(&mut self, span: Span, count: Count) {
        if span != Span::Year {
            return;
        }
        match count {
            Count::Trade(s1256) => {
                self.trades += 1;
                self.section_1256_rows.extend(s1256);
            }
            Count::Invalid => self.skipped_invalid += 1,
            Count::SignViolation(excluded) => {
                self.sign_violations += 1;
                self.excluded_cash_flow += excluded;
            }
            Count::Matched(lot) => {
                self.matched_pairs += 1;
                self.prior_lots_closed += usize::from(lot == Span::Earlier);
            }
            Count::Unmatched(excluded) => {
                self.unmatched_closes += 1;
                self.unmatched_cash += excluded;
                self.excluded_cash_flow += excluded;
            }
        }
    }

    pub(super) fn fold_into(
        self,
        out: &mut RealizedYtd,
        history: &mut ProviderHistory,
        tally: &mut Section1256Tally,
    ) {
        out.trades += self.trades;
        out.skipped_invalid += self.skipped_invalid;
        out.sign_violations += self.sign_violations;
        out.excluded_cash_flow += self.excluded_cash_flow;
        out.unmatched_cash += self.unmatched_cash;
        out.matched_pairs += self.matched_pairs;
        out.unmatched_closes += self.unmatched_closes;
        out.section_1256.trade_rows += self.section_1256_rows.len();
        history.prior_lots_closed += self.prior_lots_closed;
        history.unmatched_closes += self.unmatched_closes;
        for (root, kind) in self.section_1256_rows {
            tally
                .entry((history.provider.clone(), root, kind))
                .or_default()
                .0 += 1;
        }
    }
}

/// The close a slice belongs to: what every slice of one closing trade
/// shares.
pub(super) struct SliceClose<'a> {
    pub(super) provider: &'a str,
    pub(super) trade: &'a Trade,
    pub(super) short_sale: bool,
    pub(super) section_1256: Option<Section1256Kind>,
    pub(super) span: Span,
}

impl Pair {
    /// One slice of `close`: `quantity` of the lot opened on `opened`, at
    /// the two cash shares. The § 1091 fields start empty (the wash pass
    /// fills them) and the term is decided once, in `compute_with`.
    pub(super) fn slice(
        close: SliceClose<'_>,
        opened: String,
        quantity: i64,
        open_cash: Amount,
        close_cash: Amount,
    ) -> Pair {
        Pair {
            provider: close.provider.to_string(),
            symbol: close.trade.symbol.clone(),
            opened,
            closed: close.trade.date.clone(),
            quantity,
            open_cash,
            close_cash,
            short_sale: close.short_sale,
            term: Term::Unknown,
            section_1256: close.section_1256,
            wash_disallowed: Amount::ZERO,
            wash_basis: Amount::ZERO,
            wash_tacked_days: 0,
            span: close.span,
            transfer: false,
            restated: close.trade.restated,
        }
    }
}

/// An exercise or assignment's option slices (Pub 550, "Options": no gain
/// or loss on the option): each closes at its own premium as a transfer —
/// in the lot's share order for the wash pass, which never reads it as
/// replacement capacity, and never a sale. The premium moves into the share
/// leg the caller replays next.
pub(super) fn transfer_slices(
    close: SliceClose<'_>,
    slices: Vec<(usize, String, i64, Amount)>,
    out: &mut RealizedYtd,
    log: &mut WashLog,
) {
    for (lot, opened, take, open_cash) in slices {
        let id = out.pairs.len();
        let mut pair = Pair::slice(SliceClose { ..close }, opened, take, open_cash, -open_cash);
        pair.transfer = true;
        out.pairs.push(pair);
        log.pair_lot.push(lot);
        log.lots[lot].pairs.push((id, take));
        log.disposed.push(id);
    }
}

/// The share leg of an exercise or assignment as a trade of the shares:
/// its cash at the strike plus the premium the closed option lots carried
/// (signed cash, so a long option's paid premium raises the cost of shares
/// received and lowers the proceeds of shares delivered, and a written
/// option's received premium does the reverse — Pub 550, "Options"). The
/// effect is inferred from the running share position, as for an equity
/// order.
pub(super) fn share_leg(trade: &Trade, delivery: &Delivery, premium: Amount) -> Trade {
    Trade {
        date: trade.date.clone(),
        symbol: delivery.symbol.clone(),
        quantity: delivery.quantity,
        net_amount: delivery.net_amount + premium,
        effect: Effect::Infer,
        valid: true,
        expires: None,
        signing: CashSigning::DerivedAtLift,
        // The event's own instant, when it has one: the leg happened then.
        time: trade.time.clone(),
        delivery: None,
        account: None,
        transfer: None,
        split: None,
        restated: trade.restated,
        lot: None,
    }
}

pub(super) fn compute_provider(
    source: &ProviderTrades,
    as_of: &str,
    out: &mut RealizedYtd,
    log: &mut WashLog,
    tally: &mut Section1256Tally,
    ends: &mut Vec<LotEnd>,
    transit: &mut transfer::Transit,
) -> ProviderHistory {
    let hist = source.history.as_ref();
    let mut history = ProviderHistory {
        provider: source.provider.clone(),
        from_year: None,
        gap: hist.map(|h| h.gap),
        prior_lots_closed: 0,
        unmatched_closes: 0,
        later_openings: 0,
        next_year: hist.map(|h| h.next_year),
        year: hist.map(|h| h.year),
        holdings_as_of: None,
        phantom: PhantomTotals::default(),
        feed_gaps: hist.map(|h| h.feed_gaps.clone()).unwrap_or_default(),
        unverified: None,
        caveat: source.caveat.clone(),
        flat_with_open_lots: 0,
        cash_check: None,
    };
    let first_pair = out.pairs.len();
    let mut counts = YearCounts::default();
    // The year's bounds, when the reader attached adjacent years: the end
    // of the year is the open lots' clock, and the next year's capture is
    // read only as far as a replacement for a December sale can sit.
    let year_start = hist.map(|h| format!("{}-01-01", h.year));
    let year_end = hist.map(|h| format!("{}-12-31", h.year));
    let later_through = year_end
        .as_deref()
        .and_then(iso_days)
        .map(|day| day + WASH_WINDOW_DAYS);
    let earlier = hist.map_or(&[][..], |h| &h.earlier);
    // Past the window a row is out of scope; an undated row stays, so the
    // replay counts it among the adjacent years' undated events.
    let later = hist.map_or(&[][..], |h| &h.later).iter().filter(|t| {
        match (iso_days(&t.date), later_through) {
            (Some(day), Some(last)) => day <= last,
            (None, _) => true,
            (Some(_), None) => false,
        }
    });
    // Chronological order: by capture, then by date; within a day by
    // execution time where the feed has one, else the caller's order, with
    // a close that finds no lot yet deferred past the same-day opening it
    // closes ([`Schedule`]).
    let ordered: Vec<(Span, &Trade)> = earlier
        .iter()
        .map(|t| (Span::Earlier, t))
        .chain(source.trades.iter().map(|t| (Span::Year, t)))
        .chain(later.map(|t| (Span::Later, t)))
        .collect();
    let mut schedule = Schedule::new(ordered);
    if let Some(first) = schedule.first().filter(|(span, _)| *span == Span::Earlier) {
        history.from_year = first.1.date.get(..4).and_then(|y| y.parse().ok());
    }

    // symbol → FIFO queue of open lots. Symbols are provider-local.
    let mut lots: BTreeMap<String, VecDeque<Lot>> = BTreeMap::new();
    // The year's own net quantity per symbol, and the symbols that carried
    // lots into the year: the year-end self-check's inputs.
    let mut year_net: BTreeMap<String, i64> = BTreeMap::new();
    let mut carried_in: BTreeSet<String> = BTreeSet::new();
    // The lots' cash at either end of the year: the cash check's terms.
    let mut lot_cash = LotCash::default();
    // Shares that arrived by a transfer with no basis to carry: a sale of
    // them closes nothing the book can price (an unmatched close), and is
    // never a short sale.
    let mut unbased: BTreeMap<String, i64> = BTreeMap::new();
    // The year boundary: the carried book is reconciled against the
    // holdings evidence before the year's first trade (or at the end, for a
    // year with none), so no sale of the year matches a phantom lot.
    let mut reconciled = false;
    while let Some((span, row, pass)) = schedule.next() {
        let trade: &Trade = &row;
        if span != Span::Earlier && !reconciled {
            reconciled = true;
            carried::close_phantoms(&mut lots, source, out, log, &mut history);
            carried_in = held_symbols(&lots);
            lot_cash.enter(&lots, year_start.as_deref());
        }
        let s1256 = section_1256_kind(&trade.symbol, trade.expires.is_some());
        // A deferred row was counted and checked on its first pass; a share
        // leg is part of its event's row, already counted.
        if let Pass::First(_) = pass {
            if !trade.valid {
                counts.record(span, Count::Invalid);
                continue;
            }
            counts.record(
                span,
                Count::Trade(s1256.map(|kind| (root_of(&trade.symbol), kind))),
            );
            // Validation by cash provenance (the engine owns the mapping):
            // raw provider figures get the quantity-opposes-cash convention;
            // cash derived (and validated) at lift time gets only the
            // zero-quantity floor — a zero quantity cannot be matched under
            // either.
            if violates_shape(trade) {
                let excluded = if trade.effect == Effect::Opening {
                    Amount::ZERO
                } else {
                    trade.net_amount
                };
                counts.record(span, Count::SignViolation(excluded));
                continue;
            }
        }
        let queue = lots.entry(trade.symbol.clone()).or_default();
        // An expiration closes whichever side the book holds on the
        // contract (the provider's row does not say): it takes the side of
        // the oldest lot, and with none held reads as closing a long.
        let open_side = queue.front().map_or(1, |lot| lot.direction);
        let quantity = trade.flows(open_side).next().map_or(0, |(_, q)| q);
        if span == Span::Year && !matches!(pass, Pass::Deferred) {
            *year_net.entry(trade.symbol.clone()).or_default() += quantity;
        }
        // The direction of the lots this row would close, and how much of
        // it the book holds. A position is never long and short at once, but
        // a day's rows replayed out of order can leave lots of both
        // directions queued; a close takes the oldest of its own.
        let closes = -sign(quantity);
        let available: i64 = queue
            .iter()
            .filter(|lot| lot.direction == closes)
            .map(|lot| lot.qty_remaining)
            .sum();
        // The schedule index the row's day continues after: its own on a
        // first visit, its event's for a share leg, none once deferred (a
        // deferred row, or the leg of one, has no later rows to wait for).
        let after = match pass {
            Pass::First(at) => Some(at),
            Pass::Leg(at) => at,
            Pass::Deferred => None,
        };
        let waits = after.is_some_and(|at| {
            must_wait(trade.effect, quantity, available)
                && if trade.effect == Effect::Expiration && queue.is_empty() {
                    // Nothing held either way: any opening later that day
                    // is the lot the expiration closes.
                    schedule.supplied_later(at, &trade.symbol, 1)
                        || schedule.supplied_later(at, &trade.symbol, -1)
                } else {
                    schedule.supplied_later(at, &trade.symbol, closes)
                }
        });
        if waits {
            schedule.defer(span, row.clone());
            continue;
        }
        // A provider that declares no effect (rhd equities, an event's share
        // leg): infer it from the running position — a trade against an
        // open opposite-direction lot closes it; otherwise it opens. Exact
        // for totals (all cash flows still pair once lots consume). An
        // expiration is a close.
        let effect = match trade.effect {
            Effect::Infer if available > 0 => Effect::Closing,
            Effect::Infer if quantity < 0 => match unbased.get_mut(&trade.symbol) {
                Some(held) if *held > 0 => {
                    *held = (*held + quantity).max(0);
                    Effect::Closing
                }
                _ => Effect::Opening,
            },
            Effect::Infer => Effect::Opening,
            Effect::Expiration => Effect::Closing,
            declared => declared,
        };
        match effect {
            Effect::Infer | Effect::Expiration => unreachable!("resolved above"),
            // The `split` pass took every split row out before the replay.
            Effect::Split => continue,
            // The next year's transfers are its own to book.
            Effect::Transfer if span == Span::Later => continue,
            Effect::Transfer => {
                let moved =
                    transfer::replay(trade, span, queue, &source.provider, out, log, transit);
                if moved.unbased > 0 {
                    *unbased.entry(trade.symbol.clone()).or_default() += moved.unbased;
                }
                if span == Span::Year {
                    lot_cash.transfer(moved.cash);
                }
            }
            // The next year's sales are its own year's: they neither realize
            // anything here nor consume a lot, so every share held at the
            // year end stays replacement capacity for a December loss. An
            // exercise there hands on its share leg at the strike (the
            // option's premium is that year's to move): shares it receives
            // open a replacement lot, and shares it delivers are that year's
            // sale like any other — held at this year's end, so they stay.
            Effect::Closing if span == Span::Later => {
                if let Some(d) = &trade.delivery {
                    schedule.hand_on(span, share_leg(trade, d, Amount::ZERO), after);
                }
                continue;
            }
            Effect::Opening => {
                let id = log.lots.len();
                log.lots.push(LotState {
                    open_remaining: 0, // written back in the end-state fold
                    unresolved: false,
                    span,
                    pairs: Vec::new(),
                    held: Held::Taxable,
                    purchase: trade.lot.as_ref().filter(|r| r.split_purchase).map(|_| {
                        wash::Purchase {
                            provider: source.provider.clone(),
                            book: trade.account.clone(),
                            symbol: trade.symbol.clone(),
                            day: trade.date.clone(),
                        }
                    }),
                });
                history.later_openings += usize::from(span == Span::Later);
                // Nor is a § 1256 opening a replacement: the identity rules
                // pair a § 1256 contract only with another, whose loss is
                // exempt (above).
                match (s1256, iso_days(&trade.date)) {
                    (Some(_), _) => {}
                    (None, Some(day)) => log.opens.push(OpenEvent {
                        symbol: trade.symbol.clone(),
                        option: trade.expires.is_some(),
                        day,
                        direction: sign(trade.quantity),
                        lot: id,
                    }),
                    (None, None) => log.undated.record(span),
                }
                queue.push_back(Lot {
                    id,
                    direction: sign(trade.quantity),
                    expires: trade.expires.clone(),
                    qty_remaining: trade.quantity.abs(),
                    qty_total: trade.quantity.abs(),
                    net_total: trade.net_amount,
                    net_remaining: trade.net_amount,
                    section_1256: s1256.is_some(),
                    date: trade.date.clone(),
                    span,
                    received: false,
                    key: trade.lot.as_ref().map(|r| r.key.clone()),
                });
            }
            Effect::Closing => {
                // Closing a long is a sell (negative quantity) and vice versa,
                // so the lots this close can consume are the ones opened in
                // the opposite direction of its own quantity.
                let closes_direction = -sign(quantity);
                let total = quantity.abs();
                let mut remaining = total;
                let mut opening_cash = Amount::ZERO;
                // (lot id, lot date, quantity taken, the lot's cash share)
                let mut slices: Vec<(usize, String, i64, Amount)> = Vec::new();
                // The fraction a split paid cash in lieu of (the `split`
                // pass's sale) comes from every lot pro rata, not oldest
                // first: each lot's shares were consolidated alike, so each
                // gives its share of the fraction and of its basis.
                if trade.split.is_some() {
                    let held: Vec<usize> = (0..queue.len())
                        .filter(|&i| queue[i].direction == closes_direction)
                        .collect();
                    let weights: Vec<i64> = held.iter().map(|&i| queue[i].qty_remaining).collect();
                    let whole: i64 = weights.iter().sum();
                    if whole >= total && whole > 0 {
                        // Each lot's share rounded down, then the millionths
                        // the rounding left given to the lots with room, in
                        // queue order: no lot gives more than it holds, and
                        // the takes sum to the fraction (the lots hold at
                        // least that much).
                        let mut takes: Vec<i64> = weights
                            .iter()
                            .map(|&w| {
                                (i128::from(total) * i128::from(w) / i128::from(whole)) as i64
                            })
                            .collect();
                        let mut left = total - takes.iter().sum::<i64>();
                        for (take, &w) in takes.iter_mut().zip(&weights) {
                            let more = left.min(w - *take);
                            *take += more;
                            left -= more;
                        }
                        for (&i, &take) in held.iter().zip(&takes) {
                            if take == 0 {
                                continue;
                            }
                            let lot = &mut queue[i];
                            let share = if take == lot.qty_remaining {
                                lot.net_remaining
                            } else {
                                prorate(lot.net_total, take, lot.qty_total)
                            };
                            lot.net_remaining = lot.net_remaining - share;
                            lot.qty_remaining -= take;
                            slices.push((lot.id, lot.date.clone(), take, share));
                            counts.record(span, Count::Matched(lot.span));
                            opening_cash += share;
                            remaining -= take;
                        }
                        queue.retain(|lot| lot.qty_remaining > 0);
                    }
                }
                while remaining > 0 {
                    let Some(at) = next_lot(queue, closes_direction, trade.lot.as_ref(), remaining)
                    else {
                        break; // no lot left to close — the rest is unmatched
                    };
                    let front = &mut queue[at];
                    let take = front.qty_remaining.min(remaining);
                    let share = if take == front.qty_remaining {
                        front.net_remaining
                    } else {
                        prorate(front.net_total, take, front.qty_total)
                    };
                    front.net_remaining = front.net_remaining - share;
                    front.qty_remaining -= take;
                    slices.push((front.id, front.date.clone(), take, share));
                    if trade.delivery.is_none() {
                        counts.record(span, Count::Matched(front.span));
                    }
                    if front.qty_remaining == 0 {
                        queue.remove(at);
                    }
                    opening_cash += share;
                    remaining -= take;
                }
                let matched = total - remaining;
                if let Some(d) = &trade.delivery {
                    if matched < total {
                        counts.record(span, Count::Unmatched(Amount::ZERO));
                    }
                    let close = SliceClose {
                        provider: &source.provider,
                        trade,
                        short_sale: closes_direction < 0,
                        section_1256: s1256,
                        span,
                    };
                    transfer_slices(close, slices, out, log);
                    schedule.hand_on(span, share_leg(trade, d, opening_cash), after);
                    continue;
                }
                let closing_cash = if matched == total {
                    trade.net_amount
                } else {
                    let matched_share = if matched == 0 {
                        Amount::ZERO
                    } else {
                        prorate(trade.net_amount, matched, total)
                    };
                    counts.record(span, Count::Unmatched(trade.net_amount - matched_share));
                    matched_share
                };
                if matched > 0 {
                    // One pair per slice; the close's cash splits over them
                    // by quantity, the last taking the remainder, so the
                    // pairs sum to the close's P/L exactly.
                    let takes: Vec<i64> = slices.iter().map(|s| s.2).collect();
                    let mut pair_ids = Vec::with_capacity(slices.len());
                    for ((lot, opened, take, open_cash), close_cash) in
                        slices.into_iter().zip(split_by(closing_cash, &takes))
                    {
                        let id = out.pairs.len();
                        out.pairs.push(Pair::slice(
                            SliceClose {
                                provider: &source.provider,
                                trade,
                                short_sale: closes_direction < 0,
                                section_1256: s1256,
                                span,
                            },
                            opened,
                            take,
                            open_cash,
                            close_cash,
                        ));
                        log.pair_lot.push(lot);
                        log.lots[lot].pairs.push((id, take));
                        pair_ids.push(id);
                    }
                    // § 1091 does not reach a § 1256 contract's loss
                    // (§ 1256(f)(5); § 1256(c)(1) applies (a)(1) to a close
                    // during the year), so its sale is never tested.
                    match (s1256, iso_days(&trade.date)) {
                        (Some(_), _) => {}
                        (None, Some(day)) => log.closes.push(CloseEvent {
                            symbol: trade.symbol.clone(),
                            option: trade.expires.is_some(),
                            day,
                            direction: closes_direction,
                            pairs: pair_ids,
                            span,
                        }),
                        (None, None) => log.undated.record(span),
                    }
                }
            }
        }
    }
    if !reconciled {
        carried::close_phantoms(&mut lots, source, out, log, &mut history);
        carried_in = held_symbols(&lots);
        lot_cash.enter(&lots, year_start.as_deref());
    }
    let unmatched_cash = counts.unmatched_cash;
    counts.fold_into(out, &mut history, tally);
    // The self-check: an instrument the year bought and sold in equal
    // measure, with nothing carried into the year, is flat at the year end,
    // so any lot the book still holds on it was paired wrongly.
    history.flat_with_open_lots = lots
        .iter()
        .filter(|(symbol, queue)| {
            year_net.get(*symbol) == Some(&0)
                && !carried_in.contains(*symbol)
                && queue.iter().any(|lot| lot.span != Span::Later)
        })
        .count();
    // Lots still open: their unreturned cash outlay is carried basis (a long
    // lot's remaining net is negative cash out, hence the negation; an open
    // short's proceeds subtract) — EXCEPT option lots already past their
    // expiration, which are not "open" in any actionable sense: with no
    // assignments/exercises feed, worthless expiry cannot be told apart from
    // assignment, so their remaining net premium lands in
    // `unresolved_options` (the would-be P/L under the worthless-expiry
    // reading — a gain for a short/credit lot, a loss for a long/debit one),
    // NOT in short_term and NOT in the carried basis. Read at the end of the
    // year when the clock is past it; a lot that expired in an earlier year
    // was that year's to resolve, and a lot bought after the year end holds
    // nothing at it (both stay replacement-capacity facts for the wash pass).
    let mut today = as_of.get(..10).unwrap_or(as_of);
    if let Some(end) = year_end.as_deref() {
        today = today.min(end);
    }
    for (symbol, queue) in &lots {
        for lot in queue {
            let expired = lot
                .expires
                .as_deref()
                .is_some_and(|e| !e.is_empty() && e < today);
            if lot.span == Span::Later {
                // Summed: a lot split by a transfer is held in two books.
                log.lots[lot.id].open_remaining += lot.qty_remaining;
                continue;
            }
            if expired {
                log.lots[lot.id].unresolved = true;
                let earlier_year = match (&year_start, lot.expires.as_deref()) {
                    (Some(start), Some(e)) => e < start.as_str(),
                    _ => false,
                };
                if !earlier_year {
                    out.unresolved_options += lot.net_remaining;
                    out.unresolved_option_lots += 1;
                    lot_cash.unresolved(lot);
                }
            } else {
                lot_cash.open(lot);
                out.open_cost_basis += -lot.net_remaining;
                // Summed: a lot split by a transfer is held in two books.
                log.lots[lot.id].open_remaining += lot.qty_remaining;
                if lot.section_1256 {
                    out.section_1256.open_lots += 1;
                    out.section_1256.open_basis += -lot.net_remaining;
                }
                ends.push(LotEnd {
                    id: lot.id,
                    provider: source.provider.clone(),
                    symbol: symbol.to_string(),
                    short: lot.direction < 0,
                    opened: lot.date.clone(),
                    expires: lot.expires.clone(),
                    closed: lot.qty_total - lot.qty_remaining,
                    open: lot.qty_remaining,
                    net_remaining: lot.net_remaining,
                });
            }
        }
    }
    // The cash check. Only with the history read: without it the engine
    // cannot say what was carried in.
    if hist.is_some() {
        let (realized, net_cash) = trading_cash(&source.trades, &out.pairs[first_pair..]);
        history.cash_check =
            Some(lot_cash.check(realized, net_cash, history.unmatched_closes, unmatched_cash));
    }
    history
}

/// The cash check's two trading figures for one provider: the cash P/L of
/// the year's sales among `pairs` (an earlier year's replayed pairs and an
/// exercise's transfer slices are no sale of the year) and the signed cash
/// of every trade row (an exercise or assignment's share leg included).
pub(super) fn trading_cash(trades: &[Trade], pairs: &[Pair]) -> (Amount, Amount) {
    let realized = pairs
        .iter()
        .filter(|p| p.span == Span::Year && !p.transfer)
        .map(Pair::pl)
        .sum();
    let net_cash = trades
        .iter()
        .map(|t| t.net_amount + t.delivery.as_ref().map_or(Amount::ZERO, |d| d.net_amount))
        .sum();
    (realized, net_cash)
}

/// One provider's lots' cash at either end of the year, gathered where the
/// replay meets each end, so the cash check's terms are this provider's own
/// and never a difference of shared accumulators.
#[derive(Debug, Default)]
pub(super) struct LotCash {
    /// A lot that can still trade entered the year (after the phantom guard).
    pub(super) carried_live: bool,
    /// The signed cash those lots held entering the year.
    pub(super) carried_in: Amount,
    /// Lots open at the clock, and the signed cash in them by where they
    /// were opened.
    pub(super) open_lots: usize,
    pub(super) carried_open: Amount,
    pub(super) held: Amount,
    /// Option lots past expiry this year the book could not resolve.
    pub(super) unresolved_lots: usize,
    pub(super) unresolved_cash: Amount,
    /// The signed lot cash the year's transfers moved into the book (less
    /// what they moved out), and how many transfer rows moved any.
    pub(super) transferred: Amount,
    pub(super) transfers: usize,
}

impl LotCash {
    /// A transfer row of the year moved `cash` of lots into the book
    /// (negative: out of it).
    pub(super) fn transfer(&mut self, cash: Amount) {
        self.transfers += 1;
        self.transferred += cash;
    }

    /// The year's start: the book after the phantom guard. An option lot
    /// that expired before `year_start` is an earlier year's unresolved
    /// position, not a holding.
    pub(super) fn enter(
        &mut self,
        lots: &BTreeMap<String, VecDeque<Lot>>,
        year_start: Option<&str>,
    ) {
        let live = lots.values().flatten().filter(|lot| {
            !matches!(
                (lot.expires.as_deref(), year_start),
                (Some(expiry), Some(start)) if expiry < start
            )
        });
        for lot in live {
            self.carried_live = true;
            self.carried_in += lot.net_remaining;
        }
    }

    /// A lot of the year or before it, open at the clock.
    pub(super) fn open(&mut self, lot: &Lot) {
        self.open_lots += 1;
        if lot.span == Span::Earlier && !lot.received {
            self.carried_open += lot.net_remaining;
        } else {
            self.held += lot.net_remaining;
        }
    }

    /// An option lot that expired this year with no event to resolve it.
    pub(super) fn unresolved(&mut self, lot: &Lot) {
        self.unresolved_lots += 1;
        self.unresolved_cash += lot.net_remaining;
    }

    pub(super) fn check(
        &self,
        realized: Amount,
        net_cash: Amount,
        unmatched_closes: usize,
        unmatched_cash: Amount,
    ) -> CashCheck {
        CashCheck {
            realized,
            net_cash,
            carried: self.carried_in - self.carried_open,
            held: self.held,
            transferred: self.transferred,
            flat: !self.carried_live && self.open_lots == 0 && self.transfers == 0,
            unresolved_lots: self.unresolved_lots,
            unresolved_cash: self.unresolved_cash,
            unmatched_closes,
            unmatched_cash,
        }
    }
}

/// Whether a row that cannot be matched is excluded by the shape check, by
/// cash provenance (the engine owns the mapping): raw provider figures get
/// the quantity-opposes-cash convention; cash derived (and validated) at
/// lift time gets only the zero-quantity floor — a zero quantity cannot be
/// matched under either.
pub(super) fn violates_shape(trade: &Trade) -> bool {
    trade.quantity == 0
        || (trade.signing == CashSigning::Raw
            && !trade.net_amount.is_zero()
            && sign(trade.quantity) == sign(trade.net_amount.cents()))
}

/// Whether the replay acts on a row at all: valid and of a matchable shape.
pub(super) fn replayable(trade: &Trade) -> bool {
    trade.valid && !violates_shape(trade)
}

/// Whether a row must wait for a later row of its day to open the lot it
/// closes, given the `available` quantity the book holds in the direction
/// it would close: a close the book cannot cover yet, or an undeclared
/// sell that would open a short. A date-only feed does not say which came
/// first, and a close never precedes its opening. An opening never waits;
/// neither does an undeclared buy with nothing to cover, which opens a long.
pub(super) fn must_wait(effect: Effect, quantity: i64, available: i64) -> bool {
    match effect {
        Effect::Opening => false,
        // An expiration is a close of whichever side is held (its quantity
        // already signed against it): it waits like any declared close.
        Effect::Closing | Effect::Expiration => available < quantity.abs(),
        Effect::Infer if available > 0 => available < quantity.abs(),
        Effect::Infer => quantity < 0,
        // A transfer out waits like a close for the lots it moves; a transfer
        // in opens nothing to wait for.
        Effect::Transfer => quantity < 0 && available < quantity.abs(),
        Effect::Split => false,
    }
}

/// A row's visit in the [`Schedule`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Pass {
    /// The row's first visit, at its index in the schedule.
    First(usize),
    /// The first visit of an exercise or assignment's share leg, handed on
    /// by the event at the given index: it waits, if it must, for that
    /// day's rows after the event. `None` when the event itself was
    /// deferred, so no rows of its day are left to wait for.
    Leg(Option<usize>),
    /// The row's return at the end of its day, after it was deferred.
    Deferred,
}

/// A row in the [`Schedule`]: a captured trade, or a share leg an event
/// handed on (owned, since no capture holds it).
pub(super) type Row<'t> = std::borrow::Cow<'t, Trade>;

/// A provider's trades in replay order, a day at a time: by capture, then
/// by date; within a day by execution time when every row of the day has
/// one, else in the caller's order. A row the replay [`Schedule::defer`]s
/// comes back once, after the rest of its day.
pub(super) struct Schedule<'t> {
    pub(super) rows: Vec<(Span, &'t Trade)>,
    /// The next row of the current day's first pass.
    pub(super) next: usize,
    /// One past the current day's last row.
    pub(super) day_end: usize,
    pub(super) deferred: VecDeque<(Span, Row<'t>)>,
    /// A share leg an event handed on, replayed before anything else.
    pub(super) handed: Option<(Span, Row<'t>, Option<usize>)>,
}

impl<'t> Schedule<'t> {
    pub(super) fn new(mut rows: Vec<(Span, &'t Trade)>) -> Self {
        // Within a day, option events after orders: an order that closes a
        // contract on its expiry day came before the expiration did.
        rows.sort_by(|a, b| {
            (a.0, &a.1.date, a.1.is_option_event()).cmp(&(b.0, &b.1.date, b.1.is_option_event()))
        });
        Schedule {
            rows,
            next: 0,
            day_end: 0,
            deferred: VecDeque::new(),
            handed: None,
        }
    }

    /// The earliest row.
    pub(super) fn first(&self) -> Option<(Span, &'t Trade)> {
        self.rows.first().copied()
    }

    /// The next row, and which visit it is.
    pub(super) fn next(&mut self) -> Option<(Span, Row<'t>, Pass)> {
        if let Some((span, leg, at)) = self.handed.take() {
            return Some((span, leg, Pass::Leg(at)));
        }
        if self.next < self.day_end {
            let at = self.next;
            self.next += 1;
            let (span, trade) = self.rows[at];
            return Some((span, Row::Borrowed(trade), Pass::First(at)));
        }
        if let Some((span, trade)) = self.deferred.pop_front() {
            return Some((span, trade, Pass::Deferred));
        }
        let &(span, first) = self.rows.get(self.next)?;
        let len = self.rows[self.next..]
            .iter()
            .take_while(|(s, t)| *s == span && t.date == first.date)
            .count();
        self.day_end = self.next + len;
        let day = &mut self.rows[self.next..self.day_end];
        if day.iter().all(|(_, t)| t.time.is_some()) {
            day.sort_by(|a, b| {
                (&a.1.time, a.1.is_option_event()).cmp(&(&b.1.time, b.1.is_option_event()))
            });
        }
        self.next()
    }

    pub(super) fn defer(&mut self, span: Span, row: Row<'t>) {
        self.deferred.push_back((span, row));
    }

    /// Replay `leg` next, as the share leg of the event at index `at`
    /// (`None` for an event already deferred past its day's rows).
    pub(super) fn hand_on(&mut self, span: Span, leg: Trade, at: Option<usize>) {
        self.handed = Some((span, Row::Owned(leg), at));
    }

    /// Whether a row after `at` on its day could open a lot of `symbol` in
    /// `direction`: a replayable buy opens a long, a sell a short, unless it
    /// declares itself a close (an expiration always does). An exercise or
    /// assignment's share leg counts too: it trades the shares like an
    /// undeclared order.
    pub(super) fn supplied_later(&self, at: usize, symbol: &str, direction: i8) -> bool {
        self.rows[at + 1..self.day_end].iter().any(|(_, t)| {
            // A transfer in supplies its lots; a transfer out opens no short.
            let own = t.symbol == symbol
                && sign(t.quantity) == direction
                && !matches!(t.effect, Effect::Closing | Effect::Expiration)
                && !(t.effect == Effect::Transfer && t.quantity < 0);
            let leg = t
                .delivery
                .as_ref()
                .is_some_and(|d| d.symbol == symbol && sign(d.quantity) == direction);
            replayable(t) && (own || leg)
        })
    }
}

/// The symbols the book holds any lot on.
pub(super) fn held_symbols(lots: &BTreeMap<String, VecDeque<Lot>>) -> BTreeSet<String> {
    lots.iter()
        .filter(|(_, queue)| !queue.is_empty())
        .map(|(symbol, _)| symbol.clone())
        .collect()
}

/// The open lots at the end of the year, split where a wash deferral
/// covers only some of a lot's shares, so each entry has one basis and one
/// holding period. A lot's remaining cash splits over its entries by
/// quantity, the last taking the remainder, so the entries sum exactly.
pub(super) fn open_lots(ends: &[LotEnd], claims: &[OpenClaim]) -> Vec<OpenLot> {
    // A lot a transfer split is open in two books: its open shares are the
    // last of its share order, taken book by book in the order the ends
    // were recorded.
    let mut open_of: BTreeMap<usize, i64> = BTreeMap::new();
    for end in ends {
        *open_of.entry(end.id).or_default() += end.open;
    }
    let mut taken: BTreeMap<usize, i64> = BTreeMap::new();
    let mut out = Vec::new();
    for end in ends {
        let before = taken.entry(end.id).or_default();
        let start = end.closed + end.open - open_of[&end.id] + *before;
        *before += end.open;
        let stop = start + end.open;
        let mut mine: Vec<&OpenClaim> = claims
            .iter()
            .filter(|c| c.lot == end.id && c.start < stop && c.end > start)
            .collect();
        mine.sort_by_key(|c| c.start);
        // (quantity, deferred basis, tacked days) per run of shares.
        let mut runs: Vec<(i64, Amount, i64)> = Vec::new();
        let mut at = start;
        for claim in mine {
            let (from, to) = (claim.start.max(start), claim.end.min(stop));
            if from > at {
                runs.push((from - at, Amount::ZERO, 0));
            }
            // A claim straddling two books' shares splits its basis by them.
            let basis = if (from, to) == (claim.start, claim.end) {
                claim.basis
            } else {
                prorate(claim.basis, to - from, claim.end - claim.start)
            };
            runs.push((to - from, basis, claim.tacked_days));
            at = to;
        }
        if stop > at {
            runs.push((stop - at, Amount::ZERO, 0));
        }
        let qtys: Vec<i64> = runs.iter().map(|r| r.0).collect();
        for ((quantity, wash_basis, wash_tacked_days), cash) in
            runs.into_iter().zip(split_by(end.net_remaining, &qtys))
        {
            out.push(OpenLot {
                provider: end.provider.clone(),
                symbol: end.symbol.clone(),
                short: end.short,
                opened: end.opened.clone(),
                quantity,
                cost: -cash,
                wash_basis,
                wash_tacked_days,
                expires: end.expires.clone(),
            });
        }
    }
    out
}

/// Row-skip counters accumulated across providers, bundled so the warning
/// assembly cannot transpose two same-typed counts (each drives distinct
/// user-facing text — a transposed pair would still compile).
#[derive(Default)]
pub(super) struct SkipCounts {
    /// Non-TRADE transactions (dividends/interest/transfers).
    pub(super) non_trade: usize,
    /// TRADE rows missing a field the pairing needs.
    pub(super) malformed: usize,
    /// Captured payloads under a schema this build cannot read.
    pub(super) unreadable: usize,
    /// Whole-history feeds of a capture naming no year: provider, label,
    /// schema.
    pub(super) unscoped: Vec<(String, String, &'static str)>,
    /// Order rows that carried no state at all.
    pub(super) unknown_state: usize,
    /// Per provider, its multi-leg option orders apportioned by rule
    /// ([`leg_estimate_line`]).
    pub(super) leg_estimates: Vec<String>,
    /// Per provider, its executed rows with no symbol and their cash.
    pub(super) unidentified: Vec<String>,
    /// Wash-log events dropped for unparseable dates.
    pub(super) undated_wash: wash::Undated,
    /// The purchases kept off the taxable books that sit inside a loss's
    /// window and that the wash pass did not apply, by why
    /// ([`unstated_buys`]).
    pub(super) unstated_buys: BTreeMap<Unapplied, Vec<String>>,
}
