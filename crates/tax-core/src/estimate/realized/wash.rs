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
    /// The year's loss sales that met a lot of their own purchase
    /// ([`Purchase`]) still held inside their window: not a replacement,
    /// but a separate same-day purchase would be, so the warnings name
    /// each, in the pass's order.
    pub same_purchase: Vec<SamePurchaseSale>,
}

/// A loss sale that met a lot of its own purchase inside its window
/// ([`WashSales::same_purchase`]): its book, symbol, purchase day and sale
/// day, so the provider's 1099-B can be checked for it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SamePurchaseSale {
    pub book: String,
    pub symbol: String,
    pub acquired: String,
    pub sold: String,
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
    /// The purchase the lot is part of, for a provider that reports one
    /// purchase as several lots ([`super::LotRef::split_purchase`]). Lots
    /// of one purchase are never each other's replacement, as a broker's
    /// single lot is never its own. `None` for a lot that is its own
    /// purchase.
    pub(super) purchase: Option<Purchase>,
}

/// One purchase a provider lists as several lots: its provider, book,
/// symbol and day. Two purchases of one symbol on one day in one book read
/// as one, since such a provider's lots do not tell them apart; the pass
/// counts the losses that rule leaves standing ([`WashSales::same_purchase`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct Purchase {
    pub(super) provider: String,
    pub(super) book: Option<String>,
    pub(super) symbol: String,
    pub(super) day: String,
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
            let mut met_own_purchase = false;
            let from_day = close.day - WASH_WINDOW_DAYS;
            for at in opens.candidates(security, long, from_day, identity) {
                let open = opens.sorted[at];
                if matched == sold || open.day > close.day + WASH_WINDOW_DAYS {
                    break;
                }
                if spent[open.lot] || open.lot == source || open.direction != close.direction {
                    continue;
                }
                let purchase = &log.lots[open.lot].purchase;
                if purchase.is_some() && *purchase == log.lots[source].purchase {
                    // Named only when the lot still has shares a separate
                    // purchase's would replace with: one sold before the
                    // loss, or wholly claimed, could have replaced nothing.
                    met_own_purchase |= !held_free(
                        &log.lots[open.lot],
                        &book.lot_pairs[open.lot],
                        &claimed[open.lot],
                        &book.rank,
                        r,
                    )
                    .is_empty();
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
            if met_own_purchase && in_year && matched < sold {
                wash.same_purchase.push(SamePurchaseSale {
                    book: pairs[p].provider.clone(),
                    symbol: close.symbol.clone(),
                    acquired: pairs[p].opened.clone(),
                    sold: pairs[p].closed.clone(),
                });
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

/// The year's loss sales whose own purchase, listed by the provider as
/// another lot, was held inside their window ([`wash::Purchase`]): not
/// their replacement. A separate purchase of that symbol on that day in
/// that account would be, and the provider's lots cannot tell the two
/// apart.
pub(super) fn push_same_purchase_warning(out: &mut super::RealizedYtd) {
    /// The sales the message lists; `wash_sales.same_purchase` has them all.
    const LISTED: usize = 10;
    let same = &out.wash_sales.same_purchase;
    if same.is_empty() {
        return;
    }
    let mut books: Vec<String> = same
        .iter()
        .map(|s| super::warnings::shown(&out.labels, &s.book))
        .collect();
    books.sort();
    books.dedup();
    let mut listed = same
        .iter()
        .take(LISTED)
        .map(|s| {
            format!(
                "{} sold {} from the lot bought {} ({})",
                s.symbol,
                s.sold,
                s.acquired,
                super::warnings::shown(&out.labels, &s.book)
            )
        })
        .collect::<Vec<_>>()
        .join("; ");
    if same.len() > LISTED {
        listed.push_str(&format!(
            "; and {} more in `realized.wash_sales.same_purchase`",
            same.len() - LISTED
        ));
    }
    out.warnings.push(super::Warning {
        code: "realized_same_purchase_lots".into(),
        message: format!(
            "{} loss sale(s) met a lot bought the same day in the same account still held \
             within 30 days: {listed}. {} lists one purchase as several lots, so the wash pass \
             reads that lot as the rest of the sold lot's own purchase, not its replacement. \
             If it was a separate purchase, the loss is washed: check these sales on {}'s \
             1099-B",
            same.len(),
            books.join(", "),
            books.join(" or "),
        ),
    });
}

#[cfg(test)]
mod tests;

/// The pass's indexes against the scans they replace, over seeded random
/// inputs.
#[cfg(test)]
mod index_tests;
