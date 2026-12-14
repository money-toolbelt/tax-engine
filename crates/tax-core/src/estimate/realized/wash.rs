//! The § 1091 wash-sale pass over the household book: the event log the
//! FIFO pairing in [`super`] writes, the "substantially identical" readings,
//! and the one chronological sweep that disallows losses and moves them into
//! specific replacement shares. Its own unit because it changes for its own
//! reason — wash-sale law and Pub 550's readings — not with the pairing.

use std::collections::{BTreeMap, BTreeSet};

use super::{prorate, Pair, Span};
use crate::core::time::iso_days;
use crate::estimate::amount::Amount;

/// The § 1091 wash-sale result. A loss is disallowed to the extent
/// substantially-identical property was acquired within ±30 days of the loss
/// sale (IRC § 1091(a)); the disallowed loss defers into the replacement
/// shares' basis (§ 1091(d)). For a book that closes its replacements within
/// the same year the deferral nets to zero (the basis comes back out of the
/// replacement's own P/L). What moves the YEAR's figure is the slice
/// deferred into shares still OPEN at the end of the year, or into shares
/// bought after it (a December loss replaced in January): it raises the
/// year's figure and moves into those shares' basis.
///
/// A loss washed against a purchase in a retirement account is disallowed
/// and moves into no basis (Rev. Rul. 2008-5): it raises the year's figure
/// for good (`disallowed_by_retirement`).
///
/// Every total counts the year's own sales only. A sale from an earlier
/// year's capture (the lot history) runs through the pass so its deferral
/// lands where it belongs, but it is that year's disallowance, not this
/// one's; what it moves into this year's sales is `carried_in`.
#[derive(Debug, Clone, Default)]
pub struct WashSales {
    /// The "substantially identical" reading the figure was computed under.
    pub identity: WashIdentity,
    /// Total loss disallowed across the year (including the intra-year
    /// portion that nets out through closed replacements).
    pub disallowed_total: Amount,
    /// The part of `disallowed_total` washed against purchases in a
    /// retirement account (an IRA, a Roth IRA, an HSA, a 401(k)): no
    /// replacement basis takes it, so it raises the year's figure and is
    /// never recovered (Rev. Rul. 2008-5).
    pub disallowed_by_retirement: Amount,
    /// The slice deferred into replacement shares still open at the end of
    /// the year — part of what the year's figure was raised by.
    pub deferred_into_open_basis: Amount,
    /// The slice deferred into replacement shares bought AFTER the year
    /// ended (within 30 days of a late-December loss sale, read from the
    /// next year's capture): disallowed this year, it raises the year's
    /// figure and rides those shares' basis into the next year.
    pub deferred_into_next_year: Amount,
    /// Loss disallowed on an EARLIER year's sale and deferred into shares
    /// this year sold: it raises those sales' basis (a W adjustment carried
    /// across the year boundary) and lowers this year's figure.
    pub carried_in: Amount,
    /// Loss disallowed on an earlier year's sale, sitting in shares still
    /// open at the end of this year: part of `open_cost_basis`, not of any
    /// figure.
    pub carried_into_open_basis: Amount,
    /// Loss-realizing close events with any disallowance.
    pub pairs_affected: usize,
    /// The part of `disallowed_total` that was itself a loss deferred from an
    /// EARLIER wash: the replacement's basis, raised by that deferral, made
    /// its own sale a loss (or a bigger one), which washed again.
    pub chained_disallowed: Amount,
    /// The same book under [`WashIdentity::Broad`] — the stricter reading,
    /// reported beside the figure and never folded into it. Equal to the
    /// figure's own totals when the figure already uses `Broad`.
    pub broad: WashTotals,
    /// Deferrals that landed on shares still open at capture end, per lot
    /// share range: what the open lots' carried basis and holding period
    /// are built from.
    pub(super) open_claims: Vec<OpenClaim>,
    /// The lots of the unapplied purchases ([`Held::Unstated`]) that the
    /// pass met inside the window of one of the year's losses before
    /// replacements covered it. Never applied; the warnings name them.
    pub(super) unstated: BTreeSet<usize>,
}

/// One deferral landing on a lot's shares still open at capture end.
#[derive(Debug, Clone)]
pub(super) struct OpenClaim {
    pub(super) lot: usize,
    /// The lot's shares [start, end), in the lot's own share order.
    pub(super) start: i64,
    pub(super) end: i64,
    pub(super) basis: Amount,
    /// The washed shares' days held (§ 1223(3)); zero for a short-side wash.
    pub(super) tacked_days: i64,
}

impl WashSales {
    pub fn totals(&self) -> WashTotals {
        WashTotals {
            disallowed_total: self.disallowed_total,
            deferred_into_open_basis: self.deferred_into_open_basis,
            deferred_into_next_year: self.deferred_into_next_year,
            disallowed_by_retirement: self.disallowed_by_retirement,
            pairs_affected: self.pairs_affected,
        }
    }
}

/// The headline totals of one wash pass.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct WashTotals {
    pub disallowed_total: Amount,
    pub deferred_into_open_basis: Amount,
    pub deferred_into_next_year: Amount,
    pub disallowed_by_retirement: Amount,
    pub pairs_affected: usize,
}

/// Which "substantially identical" reading (IRC § 1091(a); Pub 550, "Wash
/// Sales") the pass applies.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum WashIdentity {
    /// The default. Same instrument — an equity replaces its own ticker, an
    /// option only the exact contract (root, expiry, type, strike), a
    /// multi-leg strategy only the same leg set — plus the one
    /// cross-instrument case Pub 550 names: stock sold at a loss is replaced
    /// by a call bought on it, at [`SHARES_PER_CONTRACT`] shares a contract.
    /// Narrower than the IRS could assert.
    #[default]
    Exact,
    /// The stricter reading, for sizing the exposure: an option also
    /// replaces any other strike or expiry of the same root and type, and a
    /// call sold at a loss is replaced by the stock bought. Where the line
    /// falls (deep-in-the-money options, different strikes) is unsettled
    /// law, so this treats every same-root, same-type option as identical.
    /// Never the default. Not a ceiling either: matching a different
    /// replacement first changes which later sales chain, so its totals can
    /// land on either side of the default's.
    Broad,
}

impl WashIdentity {
    pub fn label(self) -> &'static str {
        match self {
            WashIdentity::Exact => "exact",
            WashIdentity::Broad => "broad",
        }
    }
}

/// Shares one standard equity option contract covers (the OCC standard
/// contract size). Not a yearly parameter. An adjusted contract (after a
/// split or a special dividend) delivers a different amount; the capture
/// does not carry the deliverable, so it reads as standard.
pub const SHARES_PER_CONTRACT: i64 = 100;

/// An instrument's class for [`WashIdentity::Broad`], from the canonical
/// symbol the lifts build (`ROOT YYYY-MM-DD call|put STRIKE` for a
/// contract, the bare ticker for an equity). A multi-leg strategy key
/// (`ROOT [..]`) or anything else unparsed is `Other` and matches only
/// itself.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum WashClass<'a> {
    Equity(&'a str),
    Option { root: &'a str, call: bool },
    Other,
}

fn wash_class(symbol: &str, option: bool) -> WashClass<'_> {
    let tokens: Vec<&str> = symbol.split_whitespace().collect();
    if !option {
        return match tokens.as_slice() {
            [ticker] => WashClass::Equity(ticker),
            _ => WashClass::Other,
        };
    }
    match tokens.as_slice() {
        [root, expiry, kind, _strike] if iso_days(expiry).is_some() => match *kind {
            "call" => WashClass::Option { root, call: true },
            "put" => WashClass::Option { root, call: false },
            _ => WashClass::Other,
        },
        _ => WashClass::Other,
    }
}

/// An instrument as the identity test reads it: its symbol, and its class
/// parsed once.
#[derive(Debug, Clone, Copy)]
struct Security<'a> {
    symbol: &'a str,
    class: WashClass<'a>,
}

impl<'a> Security<'a> {
    fn of(symbol: &'a str, option: bool) -> Security<'a> {
        Security {
            symbol,
            class: wash_class(symbol, option),
        }
    }
}

/// Whether acquiring `bought` replaces `sold` under `identity`, and if so
/// the share multipliers (sold, replacement) that put their quantities on
/// one scale. `long`: the sale closed a long position. The same symbol
/// always replaces; across symbols, the classes [`pairs_with`] lists.
/// Identity only: the window, direction and lot rules are the caller's.
fn replaces(
    sold: Security<'_>,
    long: bool,
    bought: Security<'_>,
    identity: WashIdentity,
) -> Option<(i64, i64)> {
    if bought.symbol == sold.symbol {
        return Some((1, 1));
    }
    pairs_with(sold.class, long, identity)
        .find(|(class, _)| *class == bought.class)
        .map(|(_, multipliers)| multipliers)
}

/// The classes whose acquisition replaces a sale of class `sold` under
/// `identity`, besides the sale's own symbol, each with the share
/// multipliers (sold, replacement). The one statement of the
/// cross-instrument rules: [`replaces`] tests a candidate against it, and
/// the pass's index (`Openings::candidates`) reads it to choose which
/// openings to visit, so the two cannot drift apart.
fn pairs_with<'a>(
    sold: WashClass<'a>,
    long: bool,
    identity: WashIdentity,
) -> impl Iterator<Item = (WashClass<'a>, (i64, i64))> {
    let broad = identity == WashIdentity::Broad;
    // Long side only for the stock/call cases: a written call is not an
    // option to acquire, and a put is the opposite exposure.
    let rules = match sold {
        // Stock sold at a loss, then a call on it bought: Pub 550 lists
        // acquiring "a contract or option to buy substantially identical
        // stock" as a wash (§ 1091(a), "entered into a contract or option so
        // to acquire"), so both readings apply it. One contract is an option
        // on SHARES_PER_CONTRACT shares.
        WashClass::Equity(root) => [
            long.then_some((
                WashClass::Option { root, call: true },
                (1, SHARES_PER_CONTRACT),
            )),
            None,
        ],
        // The unsettled parts, Broad only: another strike or expiry of the
        // same root and type, and a call sold at a loss with the stock
        // bought after it.
        WashClass::Option { root, call } if broad => [
            Some((WashClass::Option { root, call }, (1, 1))),
            (call && long).then_some((WashClass::Equity(root), (SHARES_PER_CONTRACT, 1))),
        ],
        _ => [None, None],
    };
    rules.into_iter().flatten()
}

/// One opening's wash-relevant record: identity, day, direction, and which
/// global lot it created (replacement capacity is tracked per lot share).
pub(super) struct OpenEvent {
    pub(super) symbol: String,
    /// The instrument is an option (a contract or a multi-leg strategy) —
    /// drives the [`WashIdentity::Broad`] classes and their share multiplier.
    pub(super) option: bool,
    pub(super) day: i64,
    pub(super) direction: i8,
    pub(super) lot: usize,
}

/// One matched close's wash-relevant record: identity, day, the direction of
/// the lots it closed, and its slices (each slice knows its own source lot).
pub(super) struct CloseEvent {
    pub(super) symbol: String,
    pub(super) option: bool,
    pub(super) day: i64,
    pub(super) direction: i8,
    /// The close's slices (indices into `RealizedYtd::pairs`), in FIFO
    /// order — the acquisition order of the shares sold.
    pub(super) pairs: Vec<usize>,
    /// Which capture the sale came from: only the year's own sales count
    /// toward its totals.
    pub(super) span: Span,
}

/// Per-lot end state the wash pass needs: the quantity still open at
/// capture end, and whether the lot's remainder fell into the
/// unresolved-options bucket (that remainder is not replacement capacity —
/// its P/L is already outside the figure).
pub(super) struct LotState {
    pub(super) open_remaining: i64,
    pub(super) unresolved: bool,
    /// Which capture the opening came from. A lot bought after the year
    /// ended held no shares at its end.
    pub(super) span: Span,
    /// The slices this lot's closes produced: (index into
    /// `RealizedYtd::pairs`, quantity), in the order the lot's shares were
    /// consumed — slice k holds the lot's shares after slices 0..k.
    pub(super) pairs: Vec<(usize, i64)>,
    /// The kind of account that bought the lot, which decides what a loss
    /// washed against it does.
    pub(super) held: Held,
}

/// Where a replacement was bought.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Held {
    /// A taxable book: the disallowed loss rides the shares' basis
    /// (§ 1091(d)) and their holding period (§ 1223(3)).
    Taxable,
    /// A return taxpayer's own retirement account's purchase, kept off the
    /// taxable books: the loss is disallowed and no basis takes it (Rev.
    /// Rul. 2008-5). Its whole quantity is capacity (`open_remaining`, no
    /// slices).
    Retirement,
    /// A purchase not known to be a return taxpayer's: an account whose
    /// tax status the feed does not state, or a retirement account that is
    /// someone else's (a minor's IRA) or whose registration tax-cli does
    /// not place. Never applied, only named (`WashSales::unstated`).
    Unstated,
}

/// The cross-provider event log the wash pass runs over. Lot ids are GLOBAL
/// across providers — § 1091 does not care which brokerage the replacement
/// was bought at, and the capture sees every linked book.
#[derive(Default)]
pub(super) struct WashLog {
    pub(super) opens: Vec<OpenEvent>,
    pub(super) closes: Vec<CloseEvent>,
    pub(super) lots: Vec<LotState>,
    /// The source lot of every pair, indexed like `RealizedYtd::pairs`.
    pub(super) pair_lot: Vec<usize>,
    /// Pairs that are no sale: carried shares closed at the year boundary
    /// as an unknown disposition (the `carried` reconciliation). Gone
    /// before any sale of the scan, so never replacement capacity.
    pub(super) disposed: Vec<usize>,
    /// Events whose trade date failed to parse and so could NOT enter the
    /// scan — counted and NAMED in the wash warning, never silently dropped
    /// (an undated loss goes un-checked; an undated open supplies no
    /// replacement capacity).
    pub(super) undated: Undated,
}

/// Undated wash-log events, by whose capture they came from. An adjacent
/// year's undated open still matters to this year's scan (it supplies no
/// replacement capacity), so both are named, apart.
#[derive(Default, Clone, Copy)]
pub(super) struct Undated {
    /// From the year's own capture.
    pub(super) year: usize,
    /// From the earlier or next years' captures.
    pub(super) adjacent: usize,
}

impl Undated {
    pub(super) fn record(&mut self, span: Span) {
        if span == Span::Year {
            self.year += 1;
        } else {
            self.adjacent += 1;
        }
    }
}

/// Days either side of a loss sale in which an acquisition replaces it —
/// IRC § 1091(a)'s "30 days before … 30 days after". Statute, not a yearly
/// parameter. The engine reads the next year's capture this far past the
/// year end.
pub(super) const WASH_WINDOW_DAYS: i64 = 30;

/// The § 1091 pass over the household event log, in one chronological sweep.
///
/// The rules, each from the statute or Pub 550 ("Wash Sales"):
/// - **The window** (§ 1091(a)): an acquisition replaces a loss sale when it
///   falls within the 61 days from 30 days before the sale to 30 days after
///   it, both ends included.
/// - **Identity** ([`WashIdentity`]): `Exact` by default — an equity
///   replaces its ticker, an option only the exact contract. `Broad` is the
///   stricter labeled reading.
/// - **Direction** (§ 1091(e) for short sales): a loss closing a long
///   washes against re-BUYS; a loss closing a short washes against
///   re-SHORTS.
/// - **Per share** (§ 1091(a), "any loss … from any sale"; Pub 550's
///   example of 50 shares bought against 100 sold): a sale's slices are
///   tested one by one, so a slice sold at a loss washes even when another
///   lot in the same sale gained, and a gaining slice consumes no
///   replacement.
/// - **Matching order** (§ 1091(b)–(c); Pub 550, "More or less stock
///   bought than sold"): replacement shares are matched in the order they
///   were bought, beginning with the first, against the sold loss shares in
///   the order those were bought (FIFO). The matching is one for one ("an
///   equal number of the shares sold"), so a replacement share is used once.
/// - **Not its own replacement**: the shares of the lot being sold do not
///   replace that sale (the original purchase, not a new acquisition — Rev.
///   Rul. 56-602); another lot's shares do, even when part of that other
///   lot is sold in the same trade (the part sold is excluded below).
/// - **The basis follows specific shares** (§ 1091(d); Pub 550, "add the
///   disallowed loss to the cost of the new stock"): a disallowed loss
///   defers into the specific replacement shares matched to it — the
///   earliest still-held shares of the replacement lot, which its later
///   closes consume first. The part landing on shares closed later in the
///   year raises that slice's basis (`wash_basis`); the part landing on
///   shares still open at capture end is `deferred_into_open_basis`.
/// - **Replacement shares are held after the sale**: a share already
///   disposed of by the loss sale (sold before it, or in it) has no basis
///   left to carry a deferral, so it is not replacement capacity. This also
///   makes the cascade well-founded: a deferral always moves to a LATER sale.
/// - **Chained cascades**: because sales are visited in date order and a
///   slice's adjusted loss counts the basis deferred into it, a replacement
///   whose raised basis makes its own sale a loss washes again into the
///   next replacement — a full chain in one pass, no iteration needed.
/// - **The holding period follows the basis** (§ 1223(3); Pub 550, "Wash
///   Sales": "your holding period for the new stock or securities includes
///   the holding period of the stock or securities sold"): the replacement
///   shares a long-side deferral lands on take on the washed shares' days
///   held (their own tacked days included, so a chain adds up), and
///   [`Pair::acquired`] moves back by that many days.
/// - **One slice, one basis and one holding period**: where a deferral
///   lands on part of a later slice, that slice is split at the claimed
///   shares, so every slice (and Form 8949 row) carries uniform shares. Its
///   own sale then tests each part on its own adjusted P/L.
///
/// - **Across the year boundary** (§ 1091(a) counts days, not tax years):
///   the log can hold sales and buys from the earlier years' captures and
///   buys from the first days of the next year's. An earlier year's sale
///   washes into this year's shares (`carried_in`, with its § 1223(3)
///   holding period), and this year's December sale washes into January's
///   buy (`deferred_into_next_year`). Only the year's own sales count
///   toward its totals.
///
/// - **Retirement accounts** (§ 1091(a); Rev. Rul. 2008-5): a purchase in
///   a return taxpayer's own IRA, Roth IRA, HSA or 401(k), or an IRA they
///   inherited, replaces a loss like any
///   other, matched in the same order and used once, but the disallowed
///   loss rides no basis and no holding period: it is lost for good
///   (`disallowed_by_retirement`). The account's own sales do not shrink
///   the capacity: § 1091(a) tests the acquisition, and an IRA's shares
///   carry no basis that would say which were sold. Within a day, with no
///   execution order across books, a taxable purchase is matched first
///   (the log lists the retirement purchases last). A purchase not
///   known to be a return taxpayer's ([`Held::Unstated`]: an account whose
///   tax status the feed does not state, a minor's IRA, an unplaced
///   registration) is not applied; one inside a loss's window is recorded
///   in `unstated`.
///
/// What it does not see, named in the warning: unlinked accounts (the
/// spouse's, an IRA with no capture) and years with no capture.
pub(super) fn wash_pass(log: &WashLog, pairs: &mut Vec<Pair>, identity: WashIdentity) -> WashSales {
    let mut wash = WashSales {
        identity,
        ..WashSales::default()
    };
    // Sales in date order; within a day, capture order (the log order).
    let mut closes: Vec<usize> = (0..log.closes.len()).collect();
    closes.sort_by_key(|&c| log.closes[c].day);
    let mut book = Slices::new(log, pairs.len());
    // Each pair's sale position in that order; an undated sale never enters
    // the scan, so its slices read as sold "never" (always still held).
    for (r, &c) in closes.iter().enumerate() {
        for &p in &log.closes[c].pairs {
            book.rank[p] = r;
        }
    }
    // A disposed slice reads as gone before the first sale, so no sale
    // finds it still held.
    for &p in &log.disposed {
        book.rank[p] = 0;
    }
    let opens = Openings::new(log);
    // Per lot, the shares already used as a replacement ([`claim`]).
    let mut claimed: Vec<Vec<(i64, i64)>> = vec![Vec::new(); log.lots.len()];
    // Lots with no free share left. The shares a lot holds after a sale
    // only shrink as the sales go on, and its claims only grow, so a lot
    // spent for one sale is spent for every later one.
    let mut spent = vec![false; log.lots.len()];
    for (r, &c) in closes.iter().enumerate() {
        let close = &log.closes[c];
        let security = Security::of(&close.symbol, close.option);
        let long = close.direction > 0;
        let in_year = close.span == Span::Year;
        let mut affected = false;
        // Claims only split slices of LATER sales, so this list is final.
        let sold_slices = book.close_pairs[c].clone();
        for p in sold_slices {
            let carried = pairs[p].wash_basis;
            let adjusted = pairs[p].pl() - carried;
            if !adjusted.is_negative() {
                continue;
            }
            let loss = -adjusted;
            let sold = pairs[p].quantity;
            let source = book.pair_lot[p];
            // The washed shares' days held, which their replacements take on
            // (§ 1223(3)). A short sale's property is acquired at the cover,
            // so only a long-side wash carries any.
            let held = (close.direction > 0)
                .then(|| iso_days(&pairs[p].opened))
                .flatten()
                .map(|opened| close.day - opened + pairs[p].wash_tacked_days)
                .filter(|days| *days > 0);
            // Sold shares matched so far, and the loss disallowed so far:
            // each piece is the step in `loss × matched / sold`, so the
            // pieces sum to exactly that (the whole loss when fully matched).
            let mut matched = 0i64;
            let mut disallowed = Amount::ZERO;
            let from_day = close.day - WASH_WINDOW_DAYS;
            for at in opens.candidates(security, long, from_day, identity) {
                let open = opens.sorted[at];
                if matched == sold || open.day > close.day + WASH_WINDOW_DAYS {
                    break;
                }
                if spent[open.lot] || open.lot == source || open.direction != close.direction {
                    continue;
                }
                let bought = opens.security[at];
                let Some((sold_mult, repl_mult)) = replaces(security, long, bought, identity)
                else {
                    continue;
                };
                let account = log.lots[open.lot].held;
                if account == Held::Unstated {
                    if in_year {
                        wash.unstated.insert(open.lot);
                    }
                    continue;
                }
                let free = held_free(
                    &log.lots[open.lot],
                    &book.lot_pairs[open.lot],
                    &claimed[open.lot],
                    &book.rank,
                    r,
                );
                if free.is_empty() {
                    spent[open.lot] = true;
                    continue;
                }
                for (start, end, owner) in free {
                    if matched == sold {
                        break;
                    }
                    // Both sides on one scale (shares), floored to a whole
                    // multiple of both multipliers (each is 1 or
                    // SHARES_PER_CONTRACT, so the larger is their lcm) so
                    // the sold and replacement takes are the same shares.
                    let unit = sold_mult.max(repl_mult);
                    let want = (sold - matched) * sold_mult;
                    let fit = want.min((end - start) * repl_mult);
                    let take_scaled = fit - fit % unit;
                    let (take_sold, take_repl) = (take_scaled / sold_mult, take_scaled / repl_mult);
                    if take_sold == 0 || take_repl == 0 {
                        continue;
                    }
                    matched += take_sold;
                    claim(&mut claimed[open.lot], start, start + take_repl);
                    let through = prorate(loss, matched, sold);
                    let piece = through - disallowed;
                    disallowed = through;
                    if account == Held::Retirement {
                        if in_year {
                            wash.disallowed_by_retirement += piece;
                        }
                        continue;
                    }
                    // The sale the piece lands on, if a later sale closes
                    // those shares; `None` is shares open at capture end.
                    let on_sale = match owner {
                        Some((q, offset)) => {
                            let local = start - offset;
                            let q = book.carve(pairs, q, local, local + take_repl);
                            pairs[q].wash_basis += piece;
                            if let Some(days) = held {
                                pairs[q].wash_tacked_days = days;
                            }
                            Some(pairs[q].span)
                        }
                        None => {
                            wash.open_claims.push(OpenClaim {
                                lot: open.lot,
                                start,
                                end: start + take_repl,
                                basis: piece,
                                tacked_days: held.unwrap_or(0),
                            });
                            None
                        }
                    };
                    // Seen from the year: a piece landing on one of its own
                    // sales nets out inside the figure; the rest is basis
                    // carried past its end, into shares held at the end or
                    // bought after it. A later year's capture holds no sales.
                    match (close.span, on_sale) {
                        (Span::Year, None) if log.lots[open.lot].span == Span::Later => {
                            wash.deferred_into_next_year += piece
                        }
                        (Span::Year, None) => wash.deferred_into_open_basis += piece,
                        (Span::Earlier, Some(Span::Year)) => wash.carried_in += piece,
                        (Span::Earlier, None) => wash.carried_into_open_basis += piece,
                        _ => {}
                    }
                }
            }
            if disallowed.is_zero() {
                continue;
            }
            pairs[p].wash_disallowed += disallowed;
            if !in_year {
                continue;
            }
            affected = true;
            wash.disallowed_total += disallowed;
            // The share of this loss that rode in on an earlier deferral.
            let rode_in = carried.min(loss);
            if rode_in.is_positive() {
                wash.chained_disallowed += prorate(rode_in, matched, sold);
            }
        }
        if affected {
            wash.pairs_affected += 1;
        }
    }
    book.reorder(pairs);
    wash
}

/// The log's openings in the order the pass visits them — by day, and
/// within a day in the log's order — each instrument parsed once, with the
/// positions of those that can replace a sale listed by symbol and by
/// class, so a sale visits its candidates rather than every opening in its
/// window.
struct Openings<'a> {
    sorted: Vec<&'a OpenEvent>,
    /// Per position in `sorted`, its instrument.
    security: Vec<Security<'a>>,
    /// Positions in `sorted`, ascending, per symbol and per class (`Other`
    /// matches by symbol only, so it is not listed).
    by_symbol: BTreeMap<&'a str, Vec<usize>>,
    by_class: BTreeMap<WashClass<'a>, Vec<usize>>,
}

impl<'a> Openings<'a> {
    fn new(log: &'a WashLog) -> Openings<'a> {
        let mut sorted: Vec<&OpenEvent> = log.opens.iter().collect();
        sorted.sort_by_key(|o| o.day);
        let security: Vec<Security<'a>> = sorted
            .iter()
            .map(|o| Security::of(&o.symbol, o.option))
            .collect();
        let mut by_symbol: BTreeMap<&str, Vec<usize>> = BTreeMap::new();
        let mut by_class: BTreeMap<WashClass, Vec<usize>> = BTreeMap::new();
        for (at, s) in security.iter().enumerate() {
            by_symbol.entry(s.symbol).or_default().push(at);
            if s.class != WashClass::Other {
                by_class.entry(s.class).or_default().push(at);
            }
        }
        Openings {
            sorted,
            security,
            by_symbol,
            by_class,
        }
    }

    /// The positions, ascending, of the openings dated `from_day` or later
    /// that [`replaces`] can accept for `sold` under `identity`: those of
    /// its symbol, and of each class [`pairs_with`] lists for it. Exactly
    /// the openings [`replaces`] accepts, each position once.
    fn candidates(
        &self,
        sold: Security<'a>,
        long: bool,
        from_day: i64,
        identity: WashIdentity,
    ) -> Candidates<'_> {
        let first = self.sorted.partition_point(|o| o.day < from_day);
        let lists = self
            .by_symbol
            .get(sold.symbol)
            .into_iter()
            .chain(
                pairs_with(sold.class, long, identity)
                    .filter_map(|(class, _)| self.by_class.get(&class)),
            )
            .map(|list| &list[list.partition_point(|&at| at < first)..])
            .collect();
        Candidates { lists }
    }
}

/// Ascending position lists merged into one ascending sequence, each
/// position once.
struct Candidates<'s> {
    lists: Vec<&'s [usize]>,
}

impl Iterator for Candidates<'_> {
    type Item = usize;

    fn next(&mut self) -> Option<usize> {
        let next = self.lists.iter().filter_map(|l| l.first()).min().copied()?;
        for list in &mut self.lists {
            if list.first() == Some(&next) {
                *list = &list[1..];
            }
        }
        Some(next)
    }
}

/// The pass's mutable view of the slices: the log's per-lot and per-sale
/// slice lists, which grow as [`Slices::carve`] splits a replacement where
/// a deferral lands.
struct Slices {
    /// Per lot, its slices in share order: (pair, quantity).
    lot_pairs: Vec<Vec<(usize, i64)>>,
    /// Per sale (index into `WashLog::closes`), its slices in FIFO order.
    close_pairs: Vec<Vec<usize>>,
    /// Per pair, the sale that closed it, if that sale is dated.
    pair_close: Vec<Option<usize>>,
    /// Per pair, its source lot.
    pair_lot: Vec<usize>,
    /// Per pair, its sale's position in date order (`usize::MAX`: undated).
    rank: Vec<usize>,
    /// Per pair, (the original pair it came from, its first share within
    /// that pair): the output order, so split parts sit where the original
    /// slice did.
    origin: Vec<(usize, i64)>,
}

impl Slices {
    fn new(log: &WashLog, pairs: usize) -> Slices {
        let mut pair_close = vec![None; pairs];
        for (c, close) in log.closes.iter().enumerate() {
            for &p in &close.pairs {
                pair_close[p] = Some(c);
            }
        }
        Slices {
            lot_pairs: log.lots.iter().map(|l| l.pairs.clone()).collect(),
            close_pairs: log.closes.iter().map(|c| c.pairs.clone()).collect(),
            pair_close,
            pair_lot: log.pair_lot.clone(),
            rank: vec![usize::MAX; pairs],
            origin: (0..pairs).map(|p| (p, 0)).collect(),
        }
    }

    /// Makes shares [from, to) of slice `q` (in its own share order) a
    /// slice of their own and returns its index, splitting off the shares
    /// before and after into new slices that follow it in the lot and the
    /// sale.
    fn carve(&mut self, pairs: &mut Vec<Pair>, q: usize, from: i64, to: i64) -> usize {
        if to < pairs[q].quantity {
            self.split(pairs, q, to);
        }
        if from > 0 {
            self.split(pairs, q, from)
        } else {
            q
        }
    }

    /// Splits slice `q` at `at` shares; the new slice holds the shares from
    /// `at` on and is listed right after `q`.
    fn split(&mut self, pairs: &mut Vec<Pair>, q: usize, at: i64) -> usize {
        let n = pairs.len();
        let rest = pairs[q].split_off(at);
        let rest_qty = rest.quantity;
        pairs.push(rest);
        let lot = self.pair_lot[q];
        let list = &mut self.lot_pairs[lot];
        let i = list
            .iter()
            .position(|&(p, _)| p == q)
            .expect("a slice is listed in its own lot");
        list[i].1 = at;
        list.insert(i + 1, (n, rest_qty));
        if let Some(c) = self.pair_close[q] {
            let list = &mut self.close_pairs[c];
            let i = list
                .iter()
                .position(|&p| p == q)
                .expect("a slice is listed in its own sale");
            list.insert(i + 1, n);
        }
        self.pair_close.push(self.pair_close[q]);
        self.pair_lot.push(lot);
        self.rank.push(self.rank[q]);
        let (origin, offset) = self.origin[q];
        self.origin.push((origin, offset + at));
        n
    }

    /// Puts the split parts back where their original slice was, so the
    /// pairs keep the engine's pairing order.
    fn reorder(&self, pairs: &mut Vec<Pair>) {
        let mut order: Vec<usize> = (0..pairs.len()).collect();
        order.sort_by_key(|&p| self.origin[p]);
        let mut taken: Vec<Option<Pair>> = pairs.drain(..).map(Some).collect();
        pairs.extend(
            order
                .into_iter()
                .map(|p| taken[p].take().expect("each pair once")),
        );
    }
}

/// Shares [start, end) of a lot and their owner: `Some((pair, the pair's
/// first share in the lot))` for a slice a later sale closes, `None` for
/// the remainder still open.
type HeldRange = (i64, i64, Option<(usize, i64)>);

/// Adds shares [start, end) to a lot's `claimed` shares, kept as sorted,
/// disjoint ranges with no two touching, so [`held_free`] reads them in one
/// sweep. Only the set of claimed shares matters, so touching or
/// overlapping ranges merge into one.
fn claim(claimed: &mut Vec<(i64, i64)>, start: i64, end: i64) {
    // The ranges touching [start, end): those ending at or after its start
    // and starting at or before its end.
    let first = claimed.partition_point(|&(_, e)| e < start);
    let past = claimed.partition_point(|&(s, _)| s <= end);
    let touching = &claimed[first..past];
    let merged = match (touching.first(), touching.last()) {
        (Some(head), Some(tail)) => (start.min(head.0), end.max(tail.1)),
        _ => (start, end),
    };
    claimed.splice(first..past, [merged]);
}

/// The free replacement shares of one lot for the sale at position `rank`:
/// its shares still held after that sale (the slices a LATER sale closes,
/// then the remainder open at capture end — an unresolved remainder is not
/// capacity), minus the shares already used as a replacement (`claimed`,
/// as [`claim`] keeps them). Each range lies inside one owner: `Some((pair,
/// its first share in the lot))` for a slice closed later, `None` for the
/// open remainder. In share order, so the earliest held shares go first;
/// each is a maximal unclaimed run of its owner's shares.
fn held_free(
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
    // The owners and the claims both run in share order, so one sweep
    // subtracts the claims: `next` is the first claim not wholly before
    // the current owner.
    let mut next = 0;
    for (start, end, owner) in owners {
        while claimed.get(next).is_some_and(|&(_, ce)| ce <= start) {
            next += 1;
        }
        let mut from = start;
        for &(cs, ce) in claimed[next..].iter().take_while(|&&(cs, _)| cs < end) {
            if cs > from {
                free.push((from, cs, owner));
            }
            from = from.max(ce);
        }
        if from < end {
            free.push((from, end, owner));
        }
    }
    free
}

#[cfg(test)]
mod tests {
    use super::super::tests::{amt, of, option_trade, trade, EOY};
    use super::super::*;

    /// WASH SALES — the year-figure identity. A loss whose replacement lot
    /// is still OPEN at capture end defers OUT of the year: buy 10 @ −1000,
    /// sell 10 @ +600 (a $400 loss), re-buy 10 @ −650 within the window and
    /// hold. Disallowed 400, all deferred into the open lot: short_term
    /// becomes 0 (the loss is not deductible this year) and the open basis
    /// carries 650 + 400.
    #[test]
    fn a_washed_loss_into_an_open_replacement_defers_out_of_the_year() {
        let r = compute(
            &[of(vec![
                trade("2026-03-02", "WSH", "10", "-1000.00", Effect::Opening),
                trade("2026-03-10", "WSH", "-10", "600.00", Effect::Closing),
                trade("2026-03-20", "WSH", "10", "-650.00", Effect::Opening),
            ])],
            EOY,
        );
        assert_eq!(r.wash_sales.disallowed_total, amt("400.00"));
        assert_eq!(r.wash_sales.deferred_into_open_basis, amt("400.00"));
        assert_eq!(r.wash_sales.pairs_affected, 1);
        assert_eq!(
            r.short_term,
            Amount::ZERO,
            "the loss is disallowed this year"
        );
        assert_eq!(
            r.open_cost_basis,
            amt("1050.00"),
            "650 basis + 400 deferred"
        );
        let w = r
            .warnings
            .iter()
            .find(|w| w.code == "realized_wash_sales")
            .expect("the wash scope is named");
        assert!(w.message.contains("ARE detected"), "{}", w.message);
        assert!(w.message.contains("$400.00"), "{}", w.message);
        assert!(w.message.contains("spouse"), "{}", w.message);
        assert!(w.message.contains("NARROWER"), "{}", w.message);
    }

    /// A replacement CLOSED within the year nets out: the deferral raises
    /// the replacement's basis, and that basis comes back out of its own
    /// close inside the same figure — disallowed is counted, the year's
    /// short_term is untouched (identical to the no-wash sum).
    #[test]
    fn a_washed_loss_into_a_closed_replacement_nets_out_intra_year() {
        let r = compute(
            &[of(vec![
                trade("2026-03-02", "WSH", "10", "-1000.00", Effect::Opening),
                trade("2026-03-10", "WSH", "-10", "600.00", Effect::Closing), // −400
                trade("2026-03-20", "WSH", "10", "-650.00", Effect::Opening),
                trade("2026-04-05", "WSH", "-10", "700.00", Effect::Closing), // +50
            ])],
            EOY,
        );
        assert_eq!(r.wash_sales.disallowed_total, amt("400.00"));
        assert_eq!(r.wash_sales.deferred_into_open_basis, Amount::ZERO);
        assert_eq!(
            r.short_term,
            amt("-350.00"),
            "−400 + 50: the intra-year wash nets to the plain cash sum"
        );
    }

    /// The window is ±30 DAYS: a replacement 31 days out is NOT a wash.
    #[test]
    fn a_replacement_outside_the_window_is_not_a_wash() {
        let r = compute(
            &[of(vec![
                trade("2026-03-02", "WSH", "10", "-1000.00", Effect::Opening),
                trade("2026-03-10", "WSH", "-10", "600.00", Effect::Closing),
                trade("2026-04-10", "WSH", "10", "-650.00", Effect::Opening), // day 31
            ])],
            EOY,
        );
        assert_eq!(r.wash_sales.disallowed_total, Amount::ZERO);
        assert_eq!(r.short_term, amt("-400.00"), "the loss stands");
        // …and exactly 30 days out IS one (the boundary is inclusive).
        let r = compute(
            &[of(vec![
                trade("2026-03-02", "WSH", "10", "-1000.00", Effect::Opening),
                trade("2026-03-10", "WSH", "-10", "600.00", Effect::Closing),
                trade("2026-04-09", "WSH", "10", "-650.00", Effect::Opening), // day 30
            ])],
            EOY,
        );
        assert_eq!(r.wash_sales.disallowed_total, amt("400.00"));
    }

    /// A lot cannot replace the shares sold OUT of it: a lone round trip at
    /// a loss (its only same-window acquisition is its own source lot) is
    /// not a wash of itself.
    #[test]
    fn a_lots_own_source_shares_are_not_its_replacement() {
        let r = compute(
            &[of(vec![
                trade("2026-03-02", "WSH", "10", "-1000.00", Effect::Opening),
                trade("2026-03-10", "WSH", "-10", "600.00", Effect::Closing),
            ])],
            EOY,
        );
        assert_eq!(r.wash_sales.disallowed_total, Amount::ZERO);
        assert_eq!(r.short_term, amt("-400.00"));
    }

    /// CROSS-BROKERAGE: a schw loss washed by an rhd re-buy of the same
    /// ticker — the real edge each broker's own 1099-B misses, and the
    /// reason identity matches across every captured book.
    #[test]
    fn a_wash_is_detected_across_brokerages() {
        let schw = of(vec![
            trade("2026-03-02", "XBRK", "10", "-1000.00", Effect::Opening),
            trade("2026-03-10", "XBRK", "-10", "600.00", Effect::Closing), // −400
        ]);
        let mut rhd_buy = trade("2026-03-15", "XBRK", "10", "-620.00", Effect::Infer);
        rhd_buy.signing = CashSigning::DerivedAtLift;
        let mut rhd = of(vec![rhd_buy]);
        rhd.provider = "rhd".into();
        let r = compute(&[schw, rhd], EOY);
        assert_eq!(r.wash_sales.disallowed_total, amt("400.00"));
        assert_eq!(
            r.wash_sales.deferred_into_open_basis,
            amt("400.00"),
            "the rhd replacement is still open"
        );
        assert_eq!(r.short_term, Amount::ZERO);
    }

    /// Direction-aware (§ 1091(e) treated symmetrically): a loss closing a
    /// SHORT washes against a re-SHORT within the window, and a re-BUY of
    /// the same ticker does NOT replace a short.
    #[test]
    fn short_side_washes_match_direction() {
        // Short at 500, buy back at 900 (−400 loss), re-short within window.
        let r = compute(
            &[of(vec![
                trade("2026-03-02", "SHT", "-10", "500.00", Effect::Opening),
                trade("2026-03-10", "SHT", "10", "-900.00", Effect::Closing),
                trade("2026-03-15", "SHT", "-10", "520.00", Effect::Opening),
            ])],
            EOY,
        );
        assert_eq!(r.wash_sales.disallowed_total, amt("400.00"));
        assert!(
            r.pairs.iter().all(|p| p.wash_tacked_days == 0),
            "a short sale's property is acquired at the cover: nothing tacks"
        );
        // Same loss but the later trade is a long BUY: wrong direction, no wash.
        let r = compute(
            &[of(vec![
                trade("2026-03-02", "SHT", "-10", "500.00", Effect::Opening),
                trade("2026-03-10", "SHT", "10", "-900.00", Effect::Closing),
                trade("2026-03-15", "SHT", "10", "-520.00", Effect::Opening),
            ])],
            EOY,
        );
        assert_eq!(r.wash_sales.disallowed_total, Amount::ZERO);
    }

    /// Replacement capacity is single-use, and partial replacement disallows
    /// pro-rata: two 10-share losses, one 10-share re-buy → only one loss
    /// washes (whichever is earlier), the other stands.
    #[test]
    fn replacement_capacity_is_single_use_and_pro_rata() {
        let r = compute(
            &[of(vec![
                trade("2026-03-02", "CAP", "20", "-2000.00", Effect::Opening),
                trade("2026-03-10", "CAP", "-10", "600.00", Effect::Closing), // −400
                trade("2026-03-12", "CAP", "-10", "700.00", Effect::Closing), // −300
                trade("2026-03-20", "CAP", "10", "-650.00", Effect::Opening), // 10 shares capacity
            ])],
            EOY,
        );
        // Only the first (earlier) loss finds capacity; 400 disallowed, all
        // deferred (the replacement is open at end).
        assert_eq!(r.wash_sales.disallowed_total, amt("400.00"));
        assert_eq!(r.wash_sales.pairs_affected, 1);
        assert_eq!(r.wash_sales.deferred_into_open_basis, amt("400.00"));
        // Partial: a 4-share re-buy against a 10-share 400 loss → 160.
        let r = compute(
            &[of(vec![
                trade("2026-03-02", "CAP", "10", "-1000.00", Effect::Opening),
                trade("2026-03-10", "CAP", "-10", "600.00", Effect::Closing),
                trade("2026-03-20", "CAP", "4", "-260.00", Effect::Opening),
            ])],
            EOY,
        );
        assert_eq!(r.wash_sales.disallowed_total, amt("160.00"));
        assert_eq!(r.wash_sales.deferred_into_open_basis, amt("160.00"));
        assert_eq!(
            r.short_term,
            amt("-240.00"),
            "the unwashed 6/10 of the loss"
        );
    }

    /// Gains never wash, and an expired-unresolved option lot is not
    /// replacement capacity (its P/L already sits outside the figure).
    #[test]
    fn gains_dont_wash_and_unresolved_lots_are_not_capacity() {
        let r = compute(
            &[of(vec![
                trade("2026-03-02", "GN", "10", "-1000.00", Effect::Opening),
                trade("2026-03-10", "GN", "-10", "1200.00", Effect::Closing), // +200
                trade("2026-03-15", "GN", "10", "-1100.00", Effect::Opening),
            ])],
            EOY,
        );
        assert_eq!(
            r.wash_sales.disallowed_total,
            Amount::ZERO,
            "a gain never washes"
        );
        // A loss whose only same-window acquisition became an expired
        // unresolved option: no capacity, no wash.
        let r = compute(
            &[of(vec![
                option_trade(
                    "2026-03-02",
                    "UND 2026-04-17 call 50.00",
                    "1",
                    "-300.00",
                    Effect::Opening,
                    "2026-04-17",
                ),
                option_trade(
                    "2026-03-10",
                    "UND 2026-04-17 call 50.00",
                    "-1",
                    "100.00",
                    Effect::Closing,
                    "2026-04-17",
                ), // −200 loss (its own source lot is never its replacement)
                option_trade(
                    "2026-03-12",
                    "UND 2026-04-17 call 50.00",
                    "1",
                    "-250.00",
                    Effect::Opening,
                    "2026-04-17",
                ), // expires unresolved (as_of past expiry)
            ])],
            "2026-08-24",
        );
        // The 03-10 close realizes −200; its only in-window acquisition
        // besides its own source lot (the 03-12 re-buy) EXPIRED unresolved —
        // no capacity, so the loss stands un-washed.
        assert_eq!(r.wash_sales.disallowed_total, Amount::ZERO);
        assert_eq!(r.short_term, amt("-200.00"));
        assert_eq!(r.unresolved_option_lots, 1);
    }

    /// A replacement lot only PARTIALLY open at year end: each disallowed
    /// piece rides the SPECIFIC replacement shares matched to it (§ 1091(d)),
    /// the earliest still-held first. The first loss (4 shares) rides
    /// replacement shares 1–4, which the 03-20 close sells; the second (6
    /// shares) rides shares 5–10, of which share 5 is sold on 03-20 and
    /// shares 6–10 are still open.
    #[test]
    fn a_partially_open_replacement_defers_by_the_specific_shares() {
        let r = compute(
            &[of(vec![
                trade("2026-03-02", "PRT", "10", "-1000.00", Effect::Opening),
                trade("2026-03-05", "PRT", "-4", "240.00", Effect::Closing), // −160
                trade("2026-03-06", "PRT", "-6", "360.00", Effect::Closing), // −240
                trade("2026-03-09", "PRT", "10", "-650.00", Effect::Opening),
                trade("2026-03-20", "PRT", "-5", "340.00", Effect::Closing), // +15
            ])],
            EOY,
        );
        // 160 rides shares 1–4 (all sold 03-20); 240 rides shares 5–10:
        // 40 on share 5 (sold), 200 on shares 6–10 (open).
        assert_eq!(r.wash_sales.disallowed_total, amt("400.00"));
        assert_eq!(r.wash_sales.pairs_affected, 2);
        assert_eq!(r.wash_sales.deferred_into_open_basis, amt("200.00"));
        // The 03-20 sale splits where the two deferrals meet: shares 1–4
        // carry 160, share 5 carries 40.
        let sold: Vec<&Pair> = r
            .pairs
            .iter()
            .filter(|p| p.closed == "2026-03-20")
            .collect();
        let bases: Vec<(i64, Amount)> = sold.iter().map(|p| (p.quantity, p.wash_basis)).collect();
        assert_eq!(
            bases,
            vec![(4_000_000, amt("160.00")), (1_000_000, amt("40.00"))]
        );
        // Raw ST: −160 − 240 + 15 = −385; the deferred 200 raises it.
        assert_eq!(r.short_term, amt("-185.00"));
        // The open half's outlay (325) plus the deferred loss (200).
        assert_eq!(r.open_cost_basis, amt("525.00"));
    }

    /// Strict FIFO attribution where it differs from a uniform spread: a
    /// 10-share loss replaced by a 20-share lot rides the lot's FIRST 10
    /// shares, which the 04-20 close sells — so nothing defers out of the
    /// year (a uniform spread would have carried half, 200, into the open
    /// shares).
    #[test]
    fn a_deferral_rides_the_earliest_replacement_shares() {
        let r = compute(
            &[of(vec![
                trade("2026-03-02", "FIF", "10", "-1000.00", Effect::Opening),
                trade("2026-03-10", "FIF", "-10", "600.00", Effect::Closing), // −400
                trade("2026-03-15", "FIF", "20", "-1300.00", Effect::Opening),
                trade("2026-04-20", "FIF", "-10", "700.00", Effect::Closing), // +50
            ])],
            EOY,
        );
        assert_eq!(r.wash_sales.disallowed_total, amt("400.00"));
        assert_eq!(r.wash_sales.deferred_into_open_basis, Amount::ZERO);
        let sold = r.pairs.iter().find(|p| p.closed == "2026-04-20").unwrap();
        assert_eq!(sold.wash_basis, amt("400.00"));
        assert_eq!(sold.gain(), amt("-350.00"));
        assert_eq!(r.short_term, amt("-350.00"), "−400 + 50, nothing carried");
        assert_eq!(r.open_cost_basis, amt("650.00"), "the open 10 at cost");
    }

    /// A replacement bought BEFORE the loss sale and partly sold before it:
    /// only its shares still held after the sale replace (the sold ones have
    /// no basis left to carry a deferral), so the whole 400 rides the 10
    /// shares still open.
    #[test]
    fn only_shares_held_after_the_sale_replace() {
        let mut p2 = of(vec![
            trade("2026-02-20", "HLD", "20", "-1200.00", Effect::Opening),
            trade("2026-02-25", "HLD", "-10", "650.00", Effect::Closing), // +50
        ]);
        p2.provider = "rhd".into();
        let p1 = of(vec![
            trade("2026-03-01", "HLD", "10", "-1000.00", Effect::Opening),
            trade("2026-03-10", "HLD", "-10", "600.00", Effect::Closing), // −400
        ]);
        let r = compute(&[p1, p2.clone()], EOY);
        assert_eq!(r.wash_sales.disallowed_total, amt("400.00"));
        assert_eq!(r.wash_sales.deferred_into_open_basis, amt("400.00"));
        let early = r.pairs.iter().find(|p| p.closed == "2026-02-25").unwrap();
        assert_eq!(early.wash_basis, Amount::ZERO, "sold before the loss");
        assert_eq!(r.short_term, amt("50.00"), "−400 + 50 + 400 carried");

        // The same replacement wholly sold before the loss: no capacity.
        p2.trades[1] = trade("2026-02-25", "HLD", "-20", "1300.00", Effect::Closing);
        let p1 = of(vec![
            trade("2026-03-01", "HLD", "10", "-1000.00", Effect::Opening),
            trade("2026-03-10", "HLD", "-10", "600.00", Effect::Closing),
        ]);
        let r = compute(&[p1, p2], EOY);
        assert_eq!(r.wash_sales.disallowed_total, Amount::ZERO);
        assert_eq!(r.short_term, amt("-300.00"), "−400 + 100");
    }

    /// The window's BEFORE side, across a month end: the loss sale is
    /// 2026-03-02 and February has 28 days, so 2026-01-31 is exactly 30
    /// days before (in the window, § 1091(a)) and 2026-01-30 is 31 days
    /// before (outside). The replacement sits at another broker so FIFO
    /// does not sell it as the loss lot.
    #[test]
    fn the_window_includes_day_30_before_and_excludes_day_31() {
        let run = |bought: &str| {
            let mut early = of(vec![trade(bought, "WIN", "10", "-700.00", Effect::Opening)]);
            early.provider = "rhd".into();
            compute(
                &[
                    early,
                    of(vec![
                        trade("2026-02-10", "WIN", "10", "-1000.00", Effect::Opening),
                        trade("2026-03-02", "WIN", "-10", "600.00", Effect::Closing),
                    ]),
                ],
                EOY,
            )
        };
        let inside = run("2026-01-31");
        assert_eq!(inside.wash_sales.disallowed_total, amt("400.00"));
        assert_eq!(inside.wash_sales.deferred_into_open_basis, amt("400.00"));
        let outside = run("2026-01-30");
        assert_eq!(outside.wash_sales.disallowed_total, Amount::ZERO);
        assert_eq!(outside.short_term, amt("-400.00"));
    }

    /// The window's AFTER side across a year-internal month end, and the
    /// same-day edge: a re-buy later on the sale day itself is day 0.
    #[test]
    fn the_window_after_side_counts_calendar_days() {
        let run = |rebought: &str| {
            compute(
                &[of(vec![
                    trade("2026-01-20", "AFT", "10", "-1000.00", Effect::Opening),
                    trade("2026-01-31", "AFT", "-10", "600.00", Effect::Closing),
                    trade(rebought, "AFT", "10", "-650.00", Effect::Opening),
                ])],
                EOY,
            )
            .wash_sales
            .disallowed_total
        };
        assert_eq!(run("2026-03-02"), amt("400.00"), "day 30");
        assert_eq!(run("2026-03-03"), Amount::ZERO, "day 31");
        assert_eq!(run("2026-01-31"), amt("400.00"), "day 0");
    }

    /// A CHAINED cascade (§ 1091(d) applied in sequence): the first loss
    /// (400) defers into B, which sells for a cash gain of 50 but, carrying
    /// the 400, realizes a 350 loss — which washes again into C, still open
    /// at year end. A single round would have left the year at −350.
    #[test]
    fn a_deferred_loss_washes_again_down_the_chain() {
        let r = compute(
            &[of(vec![
                trade("2026-03-02", "CHN", "10", "-1000.00", Effect::Opening), // A
                trade("2026-03-10", "CHN", "-10", "600.00", Effect::Closing),  // −400
                trade("2026-03-15", "CHN", "10", "-600.00", Effect::Opening),  // B
                trade("2026-03-20", "CHN", "-10", "650.00", Effect::Closing),  // +50
                trade("2026-03-25", "CHN", "10", "-640.00", Effect::Opening),  // C
            ])],
            EOY,
        );
        assert_eq!(r.wash_sales.disallowed_total, amt("750.00"), "400 + 350");
        assert_eq!(r.wash_sales.chained_disallowed, amt("350.00"));
        assert_eq!(r.wash_sales.pairs_affected, 2);
        assert_eq!(r.wash_sales.deferred_into_open_basis, amt("350.00"));
        assert_eq!(r.short_term, Amount::ZERO, "−400 + 50 + 350 carried");
        assert_eq!(r.open_cost_basis, amt("990.00"), "640 + 350");
        let b = r.pairs.iter().find(|p| p.closed == "2026-03-20").unwrap();
        assert_eq!(
            (b.wash_basis, b.wash_disallowed, b.gain()),
            (amt("400.00"), amt("350.00"), Amount::ZERO)
        );
        // Three links: C sells at a loss of its own plus the 350 it
        // carries, and D (still open) takes all of it.
        let r = compute(
            &[of(vec![
                trade("2026-03-02", "CHN", "10", "-1000.00", Effect::Opening),
                trade("2026-03-10", "CHN", "-10", "600.00", Effect::Closing), // −400
                trade("2026-03-15", "CHN", "10", "-600.00", Effect::Opening),
                trade("2026-03-20", "CHN", "-10", "650.00", Effect::Closing), // +50
                trade("2026-03-25", "CHN", "10", "-640.00", Effect::Opening),
                trade("2026-04-01", "CHN", "-10", "630.00", Effect::Closing), // −10
                trade("2026-04-05", "CHN", "10", "-620.00", Effect::Opening),
            ])],
            EOY,
        );
        assert_eq!(
            r.wash_sales.disallowed_total,
            amt("1110.00"),
            "400 + 350 + 360"
        );
        assert_eq!(r.wash_sales.chained_disallowed, amt("700.00"), "350 + 350");
        assert_eq!(r.wash_sales.deferred_into_open_basis, amt("360.00"));
        assert_eq!(r.short_term, Amount::ZERO, "−400 + 50 − 10 + 360");
    }

    /// § 1091 tests each lot sold: a sale that NETS to a gain still washes
    /// its losing lot (v0 tested the sale's net and missed it).
    #[test]
    fn a_losing_lot_washes_inside_a_net_gain_sale() {
        let r = compute(
            &[of(vec![
                trade("2026-06-01", "MIX", "5", "-400.00", Effect::Opening),
                trade("2026-06-02", "MIX", "5", "-700.00", Effect::Opening),
                trade("2026-06-10", "MIX", "-10", "1200.00", Effect::Closing), // +200, −100
                trade("2026-06-20", "MIX", "5", "-610.00", Effect::Opening),
            ])],
            EOY,
        );
        assert_eq!(r.wash_sales.disallowed_total, amt("100.00"));
        assert_eq!(r.wash_sales.deferred_into_open_basis, amt("100.00"));
        assert_eq!(r.short_term, amt("200.00"), "+200 − 100 + 100");
    }

    /// The lot being sold is not its own replacement, but ANOTHER lot is,
    /// even when part of it goes in the same sale: the 15-share sale takes
    /// all of A (−200) and 5 of B (−50). B's 5 still-held shares, bought 5
    /// days before, replace 5 of A's 10 loss shares (−100); B's own loss
    /// has no replacement (A is wholly sold, B is its own lot).
    #[test]
    fn another_lots_held_shares_replace_even_from_the_same_sale() {
        let r = compute(
            &[of(vec![
                trade("2026-03-01", "OWN", "10", "-1000.00", Effect::Opening), // A
                trade("2026-03-20", "OWN", "10", "-900.00", Effect::Opening),  // B
                trade("2026-03-25", "OWN", "-15", "1200.00", Effect::Closing),
            ])],
            EOY,
        );
        assert_eq!(r.wash_sales.disallowed_total, amt("100.00"));
        assert_eq!(r.wash_sales.deferred_into_open_basis, amt("100.00"));
        let a = r.pairs.iter().find(|p| p.opened == "2026-03-01").unwrap();
        let b = r.pairs.iter().find(|p| p.opened == "2026-03-20").unwrap();
        assert_eq!(a.wash_disallowed, amt("100.00"));
        assert_eq!(b.wash_disallowed, Amount::ZERO);
    }

    /// Stock sold at a loss, then a call on it bought: Pub 550 lists "a
    /// contract or option to buy substantially identical stock", so both
    /// readings wash it — one contract covers 100 shares, so a 200-share
    /// loss is half replaced. A WRITTEN call is not an option to acquire.
    #[test]
    fn a_call_bought_replaces_stock_sold_at_a_loss() {
        let call = "STK 2026-09-18 call 20.00";
        let book = |qty: &str, net: &str| {
            vec![of(vec![
                trade("2026-05-01", "STK", "200", "-5000.00", Effect::Opening),
                trade("2026-05-11", "STK", "-200", "4400.00", Effect::Closing), // −600
                option_trade("2026-05-20", call, qty, net, Effect::Opening, "2026-09-18"),
            ])]
        };
        let r = compute(&book("1", "-150.00"), "2026-06-30");
        assert_eq!(
            r.wash_sales.disallowed_total,
            amt("300.00"),
            "100 of 200 shares"
        );
        assert_eq!(r.wash_sales.deferred_into_open_basis, amt("300.00"));
        assert_eq!(r.wash_sales.broad.disallowed_total, amt("300.00"));
        let written = compute(&book("-1", "150.00"), "2026-06-30");
        assert_eq!(written.wash_sales.disallowed_total, Amount::ZERO);
        assert_eq!(written.wash_sales.broad.disallowed_total, Amount::ZERO);
    }

    /// Stock quantities that are not whole contracts: 150 shares sold at a
    /// loss against ONE call match 100 shares (two thirds of the loss) and
    /// use the whole contract, so a later 50-share loss finds no capacity
    /// left. Against TWO calls the same 150 shares match fully and claim 1.5
    /// contracts, leaving exactly 0.5 for the later 50 shares. A fractional
    /// share remainder finer than a contract's millionths stays unmatched
    /// rather than claiming more call than it counts.
    #[test]
    fn stock_against_calls_matches_the_same_shares_on_both_sides() {
        let call = "STK 2026-09-18 call 20.00";
        let book = |calls: &str, call_net: &str, first: &str| {
            vec![of(vec![
                trade("2026-05-01", "STK", first, "-3000.00", Effect::Opening),
                trade(
                    "2026-05-11",
                    "STK",
                    &format!("-{first}"),
                    "2700.00",
                    Effect::Closing,
                ), // −300
                option_trade(
                    "2026-05-12",
                    call,
                    calls,
                    call_net,
                    Effect::Opening,
                    "2026-09-18",
                ),
                // 31 days after the first sale (outside its window), 30
                // after the call (inside this sale's).
                trade("2026-06-11", "STK", "50", "-1000.00", Effect::Opening),
                trade("2026-06-11", "STK", "-50", "900.00", Effect::Closing), // −100
            ])]
        };
        let one = compute(&book("1", "-90.00", "150"), "2026-06-30");
        assert_eq!(one.wash_sales.disallowed_total, amt("200.00"), "100 of 150");
        assert_eq!(one.wash_sales.pairs_affected, 1, "no capacity left");
        let two = compute(&book("2", "-180.00", "150"), "2026-06-30");
        assert_eq!(two.wash_sales.disallowed_total, amt("400.00"), "300 + 100");
        assert_eq!(two.wash_sales.deferred_into_open_basis, amt("400.00"));
        // 150.00005 shares: the 0.00005 below a contract's resolution stays
        // unmatched, so 1.5 contracts are claimed and the later 50 shares
        // still fit in the 0.5 left.
        let frac = compute(&book("2", "-180.00", "150.00005"), "2026-06-30");
        assert_eq!(frac.wash_sales.pairs_affected, 2);
        assert_eq!(frac.wash_sales.disallowed_total, amt("400.00"));
    }

    /// The BROAD reading (labeled, never the default): a call sold at a loss
    /// is replaced by the same root's call at another strike and expiry, or
    /// by the stock; a put is not a call. The default figure ignores all
    /// three and carries the broad totals beside it.
    #[test]
    fn the_broad_reading_spans_strikes_and_expiries_and_is_reported_beside() {
        let lost = "BRD 2026-06-19 call 50.00";
        let book = |symbol: &str, qty: &str, net: &str, option: bool| {
            let mut t = vec![
                option_trade(
                    "2026-04-01",
                    lost,
                    "2",
                    "-800.00",
                    Effect::Opening,
                    "2026-06-19",
                ),
                option_trade(
                    "2026-04-10",
                    lost,
                    "-2",
                    "300.00",
                    Effect::Closing,
                    "2026-06-19",
                ), // −500
            ];
            t.push(if option {
                option_trade(
                    "2026-04-20",
                    symbol,
                    qty,
                    net,
                    Effect::Opening,
                    "2026-07-17",
                )
            } else {
                trade("2026-04-20", symbol, qty, net, Effect::Opening)
            });
            vec![of(t)]
        };
        let other_strike = book("BRD 2026-07-17 call 55.00", "2", "-260.00", true);
        let exact = compute(&other_strike, "2026-05-01");
        assert_eq!(exact.wash_sales.identity, WashIdentity::Exact);
        assert_eq!(exact.wash_sales.disallowed_total, Amount::ZERO);
        assert_eq!(exact.short_term, amt("-500.00"), "the default ignores it");
        assert_eq!(exact.wash_sales.broad.disallowed_total, amt("500.00"));
        assert_eq!(
            exact.wash_sales.broad.deferred_into_open_basis,
            amt("500.00")
        );
        let broad = compute_with(&other_strike, "2026-05-01", WashIdentity::Broad);
        assert_eq!(broad.wash_sales.identity, WashIdentity::Broad);
        assert_eq!(broad.wash_sales.disallowed_total, amt("500.00"));
        assert_eq!(broad.short_term, Amount::ZERO);
        assert_eq!(broad.wash_sales.broad, broad.wash_sales.totals());
        let w = broad
            .warnings
            .iter()
            .find(|w| w.code == "realized_wash_sales")
            .unwrap();
        assert!(w.message.contains("broad identity"), "{}", w.message);
        assert!(w.message.contains("BROADER reading"), "{}", w.message);

        // One contract of stock-equivalent: 100 shares replace 1 of the 2
        // contracts sold, so half the loss.
        let stock = book("BRD", "100", "-4000.00", false);
        assert_eq!(
            compute(&stock, "2026-05-01").wash_sales.disallowed_total,
            Amount::ZERO
        );
        assert_eq!(
            compute_with(&stock, "2026-05-01", WashIdentity::Broad)
                .wash_sales
                .disallowed_total,
            amt("250.00")
        );
        // A put is the opposite exposure, under either reading.
        let put = book("BRD 2026-07-17 put 45.00", "2", "-200.00", true);
        assert_eq!(
            compute(&put, "2026-05-01")
                .wash_sales
                .broad
                .disallowed_total,
            Amount::ZERO
        );
    }

    /// The default's warning names the reading, the chain, and the broad
    /// reading's size.
    #[test]
    fn the_wash_warning_names_the_reading_and_the_broad_size() {
        let r = compute(
            &[of(vec![
                option_trade(
                    "2026-04-01",
                    "WRN 2026-06-19 call 50.00",
                    "1",
                    "-400.00",
                    Effect::Opening,
                    "2026-06-19",
                ),
                option_trade(
                    "2026-04-10",
                    "WRN 2026-06-19 call 50.00",
                    "-1",
                    "150.00",
                    Effect::Closing,
                    "2026-06-19",
                ),
                option_trade(
                    "2026-04-20",
                    "WRN 2026-06-19 call 55.00",
                    "1",
                    "-120.00",
                    Effect::Opening,
                    "2026-06-19",
                ),
            ])],
            "2026-05-01",
        );
        let w = r
            .warnings
            .iter()
            .find(|w| w.code == "realized_wash_sales")
            .unwrap();
        assert!(w.message.contains("exact identity"), "{}", w.message);
        assert!(w.message.contains("NARROWER"), "{}", w.message);
        assert!(w.message.contains("chained cascade"), "{}", w.message);
        assert!(
            w.message
                .contains("$250.00 would be disallowed across 1 sale(s)"),
            "{}",
            w.message
        );
    }

    /// HOLDING-PERIOD TACKING (§ 1223(3); Pub 550, "Wash Sales"): the
    /// replacement takes on the washed shares' 184 days (2025-03-01 to
    /// 2025-09-01), so its acquisition date moves from 2025-09-15 back to
    /// 2025-03-15. Sold on 2026-03-15, the anniversary, it is still
    /// short-term; sold a day later it is long-term, where its own six
    /// months would have left it short.
    #[test]
    fn a_replacement_takes_on_the_washed_shares_holding_period() {
        let run = |sold: &str| {
            compute(
                &[of(vec![
                    trade("2025-03-01", "TCK", "10", "-1000.00", Effect::Opening),
                    trade("2025-09-01", "TCK", "-10", "600.00", Effect::Closing), // −400
                    trade("2025-09-15", "TCK", "10", "-650.00", Effect::Opening),
                    trade(sold, "TCK", "-10", "700.00", Effect::Closing), // +50 − 400
                ])],
                EOY,
            )
        };
        let on = run("2026-03-15");
        let b = on.pairs.iter().find(|p| p.opened == "2025-09-15").unwrap();
        assert_eq!(b.wash_tacked_days, 184);
        assert_eq!(b.acquired(), "2025-03-15");
        assert_eq!(b.term, Term::Short, "sold on the anniversary");
        assert_eq!(
            (on.short_term, on.long_term),
            (amt("-350.00"), Amount::ZERO)
        );

        let after = run("2026-03-16");
        let b = after
            .pairs
            .iter()
            .find(|p| p.opened == "2025-09-15")
            .unwrap();
        assert_eq!(b.term, Term::Long, "the day after the tacked anniversary");
        assert_eq!(Term::of(&b.opened, &b.closed), Term::Short, "untacked");
        assert_eq!(after.long_term, amt("-350.00"));
        assert_eq!(after.short_term, Amount::ZERO, "−400 + 400 disallowed");
        // The washed slice itself keeps its own dates.
        let a = after
            .pairs
            .iter()
            .find(|p| p.opened == "2025-03-01")
            .unwrap();
        assert_eq!(
            (a.wash_tacked_days, a.acquired()),
            (0, "2025-03-01".to_string())
        );
    }

    /// Only the replacement shares that absorbed the deferral take on the
    /// holding period: a 10-share loss replaced inside a 20-share lot splits
    /// that lot's later sale into a tacked, long-term 10 (acquired
    /// 2025-01-11: 2025-07-10 less the 180 days of 2025-01-02 to
    /// 2025-07-01) and an untacked, short-term 10.
    #[test]
    fn only_the_replacement_shares_take_on_the_holding_period() {
        let r = compute(
            &[of(vec![
                trade("2025-01-02", "SPL", "10", "-1000.00", Effect::Opening),
                trade("2025-07-01", "SPL", "-10", "600.00", Effect::Closing), // −400
                trade("2025-07-10", "SPL", "20", "-1300.00", Effect::Opening),
                trade("2026-02-01", "SPL", "-20", "1500.00", Effect::Closing),
            ])],
            EOY,
        );
        let sale: Vec<&Pair> = r
            .pairs
            .iter()
            .filter(|p| p.closed == "2026-02-01")
            .collect();
        let rows: Vec<(i64, String, Term, Amount)> = sale
            .iter()
            .map(|p| (p.quantity, p.acquired(), p.term, p.gain()))
            .collect();
        assert_eq!(
            rows,
            vec![
                (10_000_000, "2025-01-11".into(), Term::Long, amt("-300.00")),
                (10_000_000, "2025-07-10".into(), Term::Short, amt("100.00")),
            ]
        );
        assert_eq!(r.long_term, amt("-300.00"));
        assert_eq!(r.short_term, amt("100.00"), "−400 + 400 disallowed + 100");
    }

    /// A chain adds up: C takes on B's days held, which include A's. The
    /// result is A's purchase date moved forward only by the days out of
    /// the position (9 between A's sale and B's buy, 4 between B's sale and
    /// C's buy): 2025-01-02 + 13 = 2025-01-15.
    #[test]
    fn a_chain_tacks_every_link_holding_period() {
        let r = compute(
            &[of(vec![
                trade("2025-01-02", "CHT", "10", "-1000.00", Effect::Opening), // A
                trade("2025-04-01", "CHT", "-10", "600.00", Effect::Closing),  // −400
                trade("2025-04-10", "CHT", "10", "-600.00", Effect::Opening),  // B
                trade("2025-08-01", "CHT", "-10", "650.00", Effect::Closing),  // −350 adj.
                trade("2025-08-05", "CHT", "10", "-640.00", Effect::Opening),  // C
                trade("2026-03-01", "CHT", "-10", "700.00", Effect::Closing),
            ])],
            EOY,
        );
        let b = r.pairs.iter().find(|p| p.opened == "2025-04-10").unwrap();
        assert_eq!(
            (b.wash_tacked_days, b.acquired()),
            (89, "2025-01-11".to_string())
        );
        let c = r.pairs.iter().find(|p| p.opened == "2025-08-05").unwrap();
        assert_eq!(c.acquired(), "2025-01-15");
        assert_eq!(c.term, Term::Long);
        // C: 700 − 640 − 350 carried = −290, long-term by the chain.
        assert_eq!(r.long_term, amt("-290.00"));
    }

    /// An event whose date cannot be parsed is COUNTED and NAMED in the wash
    /// warning, never silently dropped: an undated loss close goes
    /// un-checked, an undated open supplies no replacement capacity.
    #[test]
    fn undated_events_are_counted_and_named_in_the_wash_warning() {
        let r = compute(
            &[of(vec![
                // An undated CLOSE: its loss cannot enter the scan even with
                // a re-buy sitting right there in the window.
                trade("2026-03-02", "UND", "10", "-1000.00", Effect::Opening),
                trade("2026-03-XX", "UND", "-10", "600.00", Effect::Closing),
                trade("2026-03-05", "UND", "10", "-900.00", Effect::Opening),
                // An undated OPEN: no capacity for the dated loss before it.
                trade("2026-04-01", "UNB", "5", "-500.00", Effect::Opening),
                trade("2026-04-10", "UNB", "-5", "300.00", Effect::Closing),
                trade("2026-04-XY", "UNB", "5", "-450.00", Effect::Opening),
                // An IMPOSSIBLE date (June 31st) is undated too — rejected,
                // never silently normalized into the scan at a wrong day.
                trade("2026-06-01", "IMP", "5", "-500.00", Effect::Opening),
                trade("2026-06-31", "IMP", "-5", "400.00", Effect::Closing),
            ])],
            EOY,
        );
        assert_eq!(r.wash_sales.disallowed_total, Amount::ZERO);
        assert_eq!(r.short_term, amt("-700.00"));
        let wash = r
            .warnings
            .iter()
            .find(|w| w.code == "realized_wash_sales")
            .unwrap();
        assert!(
            wash.message
                .contains("3 trade event(s) carried unparseable dates"),
            "{}",
            wash.message
        );
    }
}

/// The pass's indexes against the scans they replace, over seeded random
/// inputs.
#[cfg(test)]
mod index_tests {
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
                    let got: Vec<usize> =
                        index.candidates(sold, long, from_day, identity).collect();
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
}
