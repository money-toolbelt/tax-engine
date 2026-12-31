//! Realized capital gains from captured brokerage trades — the engine side of
//! the trades feed (`crate::trades` owns the capture and the provider-schema
//! parsing; this module never sees a provider payload, only typed [`Trade`]s).
//!
//! ## What it computes
//!
//! From one tax year's captured TRADE rows it pairs OPENING trades to CLOSING
//! trades per symbol — FIFO within a symbol, pro-rata for partial closes — and
//! sums the realized profit/loss of the matched pairs. The arithmetic is pure
//! cash-flow pairing: a matched pair's P/L is the closing trade's `net_amount`
//! plus the matched share of the opening trade's `net_amount`. Because
//! `net_amount` is the **signed cash flow** (see the sign convention below) and
//! is already net of fees, the sum is the realized gain net of costs, with no
//! price×quantity arithmetic and no floats.
//!
//! ## The sign convention (validated, not assumed silently)
//!
//! Live-verified against `schw transactions list` (2026-08): `net_amount` is
//! the signed cash flow of the trade — **negative when cash leaves** (a buy:
//! positive quantity opening a long, or a buy-to-close on a short) and
//! **positive when cash arrives** (a sell: negative quantity). So on every
//! trade row, `quantity` and `net_amount` have **opposite signs** whenever both
//! are non-zero, regardless of OPENING/CLOSING (a worthless-expiration close
//! has a zero `net_amount`, which is fine). A row where both are non-zero with
//! the SAME sign contradicts the convention — using it would mis-sign the P/L
//! — so it is excluded from matching and counted in `sign_violations`, with a
//! warning naming the exclusion. A gap is computed or named, never silent.
//!
//! ## Lot history across years
//!
//! A sale this year often closes a lot bought in an earlier year. The
//! reader (`crate::trades::attach_history`) hands each provider's adjacent
//! captures in as one [`LotHistory`]: the earlier years' (contiguous back to
//! the first one with no capture, [`LotHistory::gap`]) and the next year's,
//! of which the engine reads the openings in the first
//! [`wash::WASH_WINDOW_DAYS`]. The engine replays them in one FIFO book
//! ([`Span`] tags each trade's capture):
//!
//! - **Basis and holding period.** An earlier year's opening supplies the
//!   lot a sale this year closes: its cash is the basis, its date starts the
//!   holding period (IRC § 1222: long-term when held more than one year;
//!   Pub 550, "Holding Period"), so the pair can be long-term.
//! - **Washes across the boundary.** § 1091(a) counts 30 days either side
//!   of the sale, not the tax year. An earlier year's loss deferred into
//!   shares sold this year raises their basis and carries its holding
//!   period with it (§ 1091(d), § 1223(3)); a December loss whose
//!   replacement is bought in January is disallowed in this year and rides
//!   the January shares' basis.
//! - **Only the year's sales count.** An earlier year's sales are replayed
//!   for their lots and their deferrals and then dropped; the next year's
//!   capture contributes only its openings (as replacements), never a sale.
//!   Every count and total is the year's own.
//! - **The carried book is reconciled against holdings** (the `carried`
//!   submodule). Shares can leave an account by a route the order feed does
//!   not record (an option exercise or assignment, a transfer out, a
//!   corporate action), so a lot the replay still holds may be gone. Before
//!   the year's first trade, each symbol's carried quantity is checked
//!   against the provider's positions capture ([`Holdings`]): what it held
//!   on the snapshot's day, less the trades between the year start and that
//!   day. The excess is closed oldest-first at the year boundary as an
//!   unknown disposition ([`PhantomLot`]): no gain or loss, matched by no
//!   sale, replacing no wash. With no usable capture the lots stay as they
//!   are, and a warning says they are unverified. Each phantom lot carries
//!   a [`PhantomClass`] read from its expiry, and the years it spans whose
//!   capture predates a feed ([`LotHistory::feed_gaps`]); an option that
//!   expired before the year is listed too, as information, and left in
//!   the book as it was.
//!
//! ## Honesty rails
//!
//! - Each matched pair's holding period is decided here, once ([`Term::of`],
//!   Pub 550's anniversary rule): `short_term` and `long_term` are the
//!   per-term sums of the pairs, counting a wash replacement's tacked
//!   holding period (§ 1223(3)).
//! - A CLOSING with no matched OPENING (the position predates every capture
//!   the reader found) has **no computable P/L** — it is excluded, counted
//!   in `unmatched_closes`, its cash flow accumulated in
//!   `excluded_cash_flow`, and named in a warning, which names the provider
//!   and the year whose capture is missing. Never guessed at.
//! - OPENINGs still unmatched at the end of the year are open lots
//!   ([`RealizedYtd::open_lots`]): their remaining cash outlay plus any wash
//!   deferral riding them is `open_cost_basis` (carried, not taxed).
//! - Rows whose `status` is not VALID are skipped and counted.
//! - **§ 1091 wash sales are modeled across every captured book** (the
//!   `wash` submodule): disallowed losses defer into specific replacement
//!   shares, chains included, and only the part deferred into shares still
//!   open at capture end moves the year's figure. The default identity is
//!   same-instrument ([`WashIdentity::Exact`]); the broader reading's totals
//!   ride beside it. A purchase in a captured retirement account replaces a
//!   loss too, and the loss it takes is lost for good (Rev. Rul. 2008-5;
//!   [`WashSales::disallowed_by_retirement`]); one in an account whose tax
//!   status the feed does not state is named, not applied. Unlinked accounts
//!   and years with no capture are outside the scan, and the
//!   `realized_wash_sales` warning says so on every run.
//! - **§ 1256 contracts are split 60/40, not marked to market.** A
//!   broad-based index option (SPX, XSP, NDX, RUT, VIX…) or a future /
//!   futures option is recognized by symbol ([`section_1256_kind`]). The net
//!   of its closed slices leaves the holding-period split and lands 60%
//!   long-term / 40% short-term ([`split_by_character`], IRC § 1256(a)(3)),
//!   and its trades stay out of the § 1091 scan (§ 1256(f)(5)). Lots open at
//!   the year end are NOT marked to market (§ 1256(a)(1)): the captures hold
//!   no last-business-day value, so they stay untaxed basis, and the
//!   `realized_section_1256` statement says so.
//! - **Within a day**, rows follow the execution time where the feed has
//!   one (every row of the day), else capture order. A close never precedes
//!   its opening: a close the book cannot cover yet — a declared CLOSING, or
//!   an undeclared sell with no long to close, which would otherwise open a
//!   short — waits for the end of its day when a later row that day could
//!   open the lot it closes. A date-only feed cannot say which came first,
//!   and a closing sell placed first would leave an unmatched close (or a
//!   short) beside an open long on a flat position. A short opens only from
//!   a declared opening sell, or an undeclared sell with no long held once
//!   the day's buys are in. The `realized_flat_open_lots` self-check names
//!   instruments that net to zero over the year yet still hold lots.

use std::collections::{BTreeMap, BTreeSet, VecDeque};

use super::account_tax::WashOwner;
use super::amount::Amount;
use super::engine::Warning;
use crate::core::time::UtcInstant;
// Day number of a 10-char ISO date, for window arithmetic — the shared
// grammar in `core::time` (impossible dates rejected, never normalized);
// here a `None` lands in the counted-and-named undated rail like every
// other unparseable date.
use crate::core::time::{iso_days, iso_from_days};

mod breakdown;
mod carried;
mod compute;
mod lot;
mod phantom;
mod section_1256;
mod split;
mod transfer;
mod warnings;
mod wash;
mod ytd;

#[cfg(test)]
mod events_tests;
#[cfg(test)]
mod history_tests;
#[cfg(test)]
mod lot_tests;
#[cfg(test)]
mod retirement_tests;
#[cfg(test)]
mod scale_tests;
#[cfg(test)]
mod section_1256_tests;
#[cfg(test)]
mod split_tests;
#[cfg(test)]
mod tests;
#[cfg(test)]
mod transfer_tests;

pub use breakdown::{
    breakdown, by_month, BookSales, ByTerm, MonthFigure, Sales, Section1256Sales, SymbolSales,
};
pub use compute::*;
pub use lot::LotRef;
pub use phantom::*;
pub use section_1256::*;
pub use split::{OptionAdjustment, SplitRecord};
pub use transfer::{TransferFee, TransferRecord};
// Named by consumers matching on `TransferRecord::found`; only tests do yet.
#[cfg_attr(not(test), allow(unused_imports))]
pub use transfer::TransferFound;
use warnings::*;
use wash::{
    wash_pass, CloseEvent, Held, LotState, OpenClaim, OpenEvent, WashLog, WASH_WINDOW_DAYS,
};
pub use wash::{WashIdentity, WashSales, WashTotals, SHARES_PER_CONTRACT};
pub use ytd::*;

/// Which capture a trade came from, relative to the year the figure is for.
/// Ordered by time, so a sort by `(span, date)` keeps each capture's rows
/// together even when a row is dated outside its file's year.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Span {
    /// An earlier year's capture: supplies lots and replays its washes.
    Earlier,
    /// The year's own capture: every count and total.
    Year,
    /// The next year's capture, its first days: openings only, as wash
    /// replacements for a late-December loss.
    Later,
}

/// Where a provider's lot history stops: the latest year before the tax
/// year with no readable capture. Lots opened in or before it cannot be
/// matched.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct HistoryGap {
    pub year: u16,
    /// Why the year's capture supplies no lots.
    pub cause: GapCause,
}

/// Why a [`HistoryGap`]'s year supplies no lots: one cause per gap.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GapCause {
    /// No capture of the year.
    Missing,
    /// The capture exists but cannot be read (torn, a schema this build has
    /// no reader for, or a feed left out: `ProviderTrades::unreadable_total`).
    Unreadable,
    /// The capture reads, but a feed in it lists every year at once and it
    /// was taken on or before the year's last day (`crate::trades`,
    /// `whole_history`): it may lack that year's later sales, so its open
    /// lots cannot be carried in. Re-pulling that year after its end
    /// replaces it.
    TakenEarly,
}

impl GapCause {
    /// How the warning and the replay refusal name the capture.
    pub fn label(self) -> &'static str {
        match self {
            GapCause::Missing => "missing",
            GapCause::Unreadable => "unreadable",
            GapCause::TakenEarly => "taken on or before its year's last day",
        }
    }
}

/// A trade's declared effect on the position, from the provider's
/// `position_effect`. Parsed upstream (`crate::trades`); a row with any other
/// effect never becomes a [`Trade`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Effect {
    Opening,
    Closing,
    /// The provider declares no effect (equity orders that carry only
    /// buy/sell): the engine infers it from the running position — a trade
    /// against an open opposite-direction lot closes it; otherwise it opens.
    /// Standard inventory bookkeeping, exact for FIFO totals.
    Infer,
    /// An option expiration: closes the contract's open lots at no cash,
    /// whichever side they are. The provider's expiration row does not say
    /// whether the holder was long or short, so the open lots decide: the
    /// trade's `quantity` is the contracts UNSIGNED, and
    /// [`expiration_quantity`] signs it against the side held. Read a
    /// trade's quantities through [`Trade::flows`], which applies that.
    Expiration,
    /// Shares moved between accounts in kind (an ACATS transfer): no sale,
    /// no cash. A negative quantity leaves the book, a positive one arrives;
    /// the lots travel with their basis, acquisition date and § 1091
    /// adjustments when the engine links the two sides
    /// ([`Trade::transfer`], the `transfer` submodule).
    Transfer,
    /// One row of a stock split, a reverse split, or the cash paid in lieu
    /// of the fractional share one leaves ([`Trade::split`]). Never a sale
    /// or a purchase: before the replay the `split` submodule restates the
    /// book's earlier rows of the instrument in the new shares, so every
    /// open lot keeps its basis and acquisition date at the scaled
    /// quantity, and books the fraction the cash paid for as its sale. The
    /// replay never sees one.
    Split,
}

/// A split's ratio: `new` shares for every `old`, in lowest terms (a
/// 1-for-40 reverse split is 1:40; a 3-for-2 split 3:2; a stated 1.5 for 1
/// is 3:2).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Ratio {
    pub new: i64,
    pub old: i64,
}

impl Ratio {
    /// The ratio `new : old`, reduced; `None` unless both are positive.
    pub fn of(new: i64, old: i64) -> Option<Ratio> {
        if new <= 0 || old <= 0 {
            return None;
        }
        let g = gcd(new, old);
        Some(Ratio {
            new: new / g,
            old: old / g,
        })
    }

    /// `self` then `next`: the ratio of two splits in a row.
    pub fn then(self, next: Ratio) -> Option<Ratio> {
        let new = i128::from(self.new) * i128::from(next.new);
        let old = i128::from(self.old) * i128::from(next.old);
        let g = gcd_128(new, old);
        Ratio::of(i64::try_from(new / g).ok()?, i64::try_from(old / g).ok()?)
    }

    /// `quantity` (millionths) in the new shares, rounded half away from
    /// zero to the millionth.
    pub fn apply(self, quantity: i64) -> i64 {
        let num = i128::from(quantity) * i128::from(self.new);
        let den = i128::from(self.old);
        let half = den / 2;
        let q = if num >= 0 {
            (num + half) / den
        } else {
            (num - half) / den
        };
        i64::try_from(q).unwrap_or(if num >= 0 { i64::MAX } else { i64::MIN })
    }

    /// `quantity` in the new shares (millionths) back in the shares it was
    /// traded in.
    pub fn undo(self, quantity: i64) -> i64 {
        Ratio {
            new: self.old,
            old: self.new,
        }
        .apply(quantity)
    }
}

fn gcd(a: i64, b: i64) -> i64 {
    if b == 0 {
        a.abs().max(1)
    } else {
        gcd(b, a % b)
    }
}

fn gcd_128(a: i128, b: i128) -> i128 {
    if b == 0 {
        a.abs().max(1)
    } else {
        gcd_128(b, a % b)
    }
}

/// What a split row says beyond a trade's fields ([`Effect::Split`]).
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct SplitLeg {
    /// The provider's id for the action, shared by its rows; `None` when the
    /// provider gives none (the rows of one day are then one action).
    pub action: Option<String>,
    /// The ratio, when the row states it.
    pub ratio: Option<Ratio>,
    /// The security's CUSIP, when the row names it by no symbol (the old
    /// shares a reverse split removes, at fid).
    pub cusip: Option<String>,
    /// The cash paid in lieu of a fractional share: the row's
    /// `net_amount`, its quantity zero.
    pub cash_in_lieu: bool,
}

/// A transfer row's identity, for linking its two sides across books.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct TransferLeg {
    /// The provider's own reference for the transfer, when it gives one.
    pub reference: Option<String>,
    /// The link the engine assigned this leg (both sides share it); `None`
    /// until linking, and on a leg no other side was found for.
    pub link: Option<usize>,
    /// The engine inferred this receipt from the receiving account's
    /// positions and sales; no provider record exists for it.
    pub inferred: bool,
}

/// The signed quantity an expiration of `contracts` trades against lots
/// held on `open_side` (+1 long, −1 short): it closes them, so it opposes
/// them. The one place the sign of an expiration is decided.
pub fn expiration_quantity(contracts: i64, open_side: i8) -> i64 {
    -i64::from(open_side) * contracts.abs()
}

/// The share leg of an option exercise or assignment: the shares the
/// event moved, at the strike (Pub 550, "Options"). The engine folds the
/// option's premium into this leg's cash instead of realizing it on the
/// option, so the premium lands in the shares' basis (a long call
/// exercised, a short put assigned) or in the amount realized on them (a
/// long put exercised, a short call assigned).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Delivery {
    /// The underlying the shares are in.
    pub symbol: String,
    /// Signed shares in millionths: positive = received, negative =
    /// delivered.
    pub quantity: i64,
    /// The share leg's signed cash at the strike (negative = paid), net of
    /// any fees the provider deducted.
    pub net_amount: Amount,
}

/// One captured trade, typed — the only shape this module computes from.
/// `quantity` is signed millionths of a unit (contracts/shares; fractional
/// shares carry up to six decimal places), parsed by [`parse_qty`].
#[derive(Debug, Clone)]
pub struct Trade {
    /// ISO `YYYY-MM-DD` trade date (see the module note on intra-day
    /// ordering).
    pub date: String,
    /// The execution instant when the provider's rows carry one (`None`
    /// for a date-only feed). Orders a day's rows; the type admits only
    /// the canonical UTC key, so the order is the instants'.
    pub time: Option<UtcInstant>,
    pub symbol: String,
    /// Signed quantity in millionths: positive = bought, negative = sold —
    /// except an [`Effect::Expiration`], whose quantity is unsigned (see
    /// [`Trade::flows`]).
    pub quantity: i64,
    /// The trade's signed cash flow (negative = cash out), net of fees.
    pub net_amount: Amount,
    pub effect: Effect,
    /// `status == "VALID"` upstream (an absent status reads as valid; any
    /// other status is skipped and counted).
    pub valid: bool,
    /// The instrument's expiration date (options), ISO `YYYY-MM-DD`. Drives
    /// the unresolved-options rail: an open option lot past expiry with no
    /// expiration, exercise or assignment event cannot be resolved.
    pub expires: Option<String>,
    /// How the row's cash flow was signed — a FACT about the data; the
    /// engine owns which checks each provenance gets (see [`CashSigning`]).
    pub signing: CashSigning,
    /// An option exercise or assignment's share leg. The trade closes the
    /// option lots with no gain or loss, and the leg then trades the shares
    /// with the closed lots' premium folded into its cash. Only meaningful
    /// on a closing trade; read it through [`Trade::flows`] /
    /// [`Trade::acquisitions`].
    pub delivery: Option<Delivery>,
    /// The brokerage account inside the provider's login the row belongs
    /// to, when the provider tags rows with it and it is not the login's
    /// default account. `None` is the provider's default book, which is
    /// also where rows from before the tags existed belong. The engine keeps
    /// one FIFO book per account.
    pub account: Option<String>,
    /// Set on an [`Effect::Transfer`] row.
    pub transfer: Option<TransferLeg>,
    /// Set on an [`Effect::Split`] row.
    pub split: Option<SplitLeg>,
    /// The splits since the row traded, when the replay restated it in the
    /// instrument's newer shares (the `split` submodule): its `quantity`
    /// is in those shares, and [`Ratio::undo`] gives what it traded.
    pub restated: Option<Ratio>,
    /// The lot the row opens, or the lot a sale closes, for a provider that
    /// identifies the lot sold (specific identification, Treas. Reg.
    /// § 1.1012-1(c)): a close takes that lot's shares before any other, so
    /// its basis and holding period are the broker's, not FIFO's. `None`
    /// closes first in, first out.
    pub lot: Option<LotRef>,
}

impl Trade {
    /// Every signed quantity the row moves, per instrument: its own (an
    /// expiration signed against `open_side`, the side held on the
    /// contract), then an exercise or assignment's share leg. The one
    /// reading of a row's quantities for code outside the replay.
    pub fn flows(&self, open_side: i8) -> impl Iterator<Item = (&str, i64)> {
        let own = if self.effect == Effect::Expiration {
            expiration_quantity(self.quantity, open_side)
        } else {
            self.quantity
        };
        std::iter::once((self.symbol.as_str(), own)).chain(
            self.delivery
                .as_ref()
                .map(|d| (d.symbol.as_str(), d.quantity)),
        )
    }

    /// What the row acquires, per instrument (positive quantities): a buy
    /// that is not a declared close, and the shares an exercise or
    /// assignment received. An expiration acquires nothing. The
    /// acquisitions a § 1091 replacement can be. A transfer in acquires
    /// nothing: the shares were acquired when first bought.
    pub fn acquisitions(&self) -> impl Iterator<Item = (&str, i64)> {
        let own = (self.quantity > 0
            && !matches!(
                self.effect,
                Effect::Closing | Effect::Expiration | Effect::Transfer | Effect::Split
            ))
        .then_some((self.symbol.as_str(), self.quantity));
        let received = self
            .delivery
            .as_ref()
            .filter(|d| d.quantity > 0)
            .map(|d| (d.symbol.as_str(), d.quantity));
        own.into_iter().chain(received)
    }

    /// An option event (an expiration, or an exercise or assignment moving
    /// shares) rather than an order. Within a day the replay takes these
    /// after the orders: an order that closes a contract on its expiry day
    /// came before the expiration did.
    pub fn is_option_event(&self) -> bool {
        self.effect == Effect::Expiration || self.delivery.is_some()
    }
}

/// Where a trade's signed cash flow came from. The engine maps provenance to
/// the applicable validation, so an adapter states what its data IS, never
/// which check to skip.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CashSigning {
    /// The provider published the signed figure raw (schw's net_amount): the
    /// engine checks that quantity and cash oppose in sign whenever both are
    /// non-zero.
    Raw,
    /// The cash was DERIVED and validated at lift time (a notional signed by
    /// side minus fees; a premium signed by direction and cross-checked):
    /// the raw convention can legitimately fail such rows (fees exceeding a
    /// tiny sell's proceeds; a credit spread's order-level premium), so only
    /// the zero-quantity floor applies here.
    DerivedAtLift,
}

/// Why a multi-leg option order's legs were not priced by their own fills.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum LegEstimateCause {
    /// A leg carried no fills (a capture taken without them).
    NoFills,
    /// A leg's fills cover only part of its contracts.
    PartialFills,
    /// A fill's price or quantity could not be read.
    BadFill,
    /// The legs' fills miss the order's premium by more than fees explain.
    OffPremium,
    /// A leg's cash from its fills would run against its side.
    AgainstSide,
}

impl LegEstimateCause {
    pub fn label(self) -> &'static str {
        match self {
            LegEstimateCause::NoFills => "no per-leg fills",
            LegEstimateCause::PartialFills => "fills short of a leg's contracts",
            LegEstimateCause::BadFill => "an unreadable fill",
            LegEstimateCause::OffPremium => "fills that miss the order's premium",
            LegEstimateCause::AgainstSide => "a leg's fills against its side",
        }
    }
}

/// Executed rows left out for want of a symbol, and their net signed cash.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Unidentified {
    pub rows: usize,
    pub cash: Amount,
}

/// The orders estimated for one cause, and their net premium as magnitudes.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct LegEstimateTally {
    pub orders: usize,
    pub premium: Amount,
}

/// A trade kept off the taxable books that still matters to § 1091: a
/// retirement account's, or one whose account-tax stamp is incomplete. It
/// realizes nothing here. The loss-harvest look-back names its purchases,
/// and the realized wash pass applies the purchases of a return
/// taxpayer's own retirement account as replacements.
#[derive(Debug, Clone)]
pub struct WashOnlyTrade {
    pub trade: Trade,
    /// The provider stamps the account a retirement account. A wash
    /// against a purchase there disallows the loss for good: the IRA's
    /// basis takes none of it (Rev. Rul. 2008-5). `false` is an unstamped
    /// account, which may be either, so the wash pass does not apply it.
    pub retirement: bool,
    /// Whose acquisition its purchases are, decided at capture from the
    /// account's registration (`account_tax::wash_owner`). Only
    /// [`WashOwner::Household`] is applied; an unstamped account's is
    /// [`WashOwner::Unknown`].
    pub owner: WashOwner,
}

impl WashOnlyTrade {
    /// Its purchases replace the taxpayers' loss: a return taxpayer's own
    /// retirement account.
    pub fn applies(&self) -> bool {
        self.retirement && self.owner == WashOwner::Household
    }
}

/// One provider's captured trades plus the parse-level counts the engine
/// reports (rows it never saw as [`Trade`]s, named rather than dropped).
#[derive(Debug, Clone, Default)]
pub struct ProviderTrades {
    pub provider: String,
    /// Chronological (oldest first) — the caller reverses a newest-first feed.
    pub trades: Vec<Trade>,
    /// Rows whose `type` was not TRADE (dividends, transfers, interest…) —
    /// not realized P/L, and named so their absence from the figure is honest.
    pub non_trade_rows: usize,
    /// TRADE rows missing a field the pairing needs (symbol, quantity,
    /// net_amount, or a recognized position_effect).
    pub malformed_rows: usize,
    /// Captured source payloads stored under a schema the reader has no lift
    /// for (a future provider's shape, an old binary reading a newer capture).
    /// Their trades are entirely absent from the figure — a whole-payload gap,
    /// counted here and NAMED in a warning, never a silent `continue`. Not
    /// every payload the reader leaves out: whole-history feeds left out for
    /// want of a year or for repeating are counted in `unscoped_feeds` and
    /// `repeated_feeds`, so a gate on an unreadable capture reads
    /// [`ProviderTrades::unreadable_total`].
    pub unreadable_sources: usize,
    /// Transfer fees the provider charged (an outgoing ACATS fee): a cost of
    /// moving the account, not of any lot, so neither basis nor a deduction
    /// here. Named in `realized_transfer_fees`.
    pub transfer_fees: Vec<TransferFee>,
    /// Rows from the provider's tax-advantaged accounts (a traditional or
    /// Roth IRA), per account kind: their trades realize nothing on the
    /// return, so they are left out and counted.
    pub sheltered_rows: BTreeMap<String, usize>,
    /// Rows from accounts whose registration is not the household's own
    /// (custodial, trust), per account kind: left out and named.
    pub other_registration_rows: BTreeMap<String, usize>,
    /// Rows from a § 529 education account, per account kind: its trades
    /// realize nothing (§ 529(c)(1)) and its purchases replace no loss
    /// (tax-cli's call: docs/estimation.md "529 plans"), so they are left
    /// out of the figure and the wash pass alike, and counted.
    pub education_rows: BTreeMap<String, usize>,
    /// Rows from a stamping provider whose account-tax stamp is incomplete
    /// (no retirement flag or no registration: etrd's transaction rows as
    /// of etrade-cli 0.1.0), per account kind: whose return they land on
    /// is unknown, so they are left out of realized gains and named.
    pub unstamped_rows: BTreeMap<String, usize>,
    /// The trades of the rows left out because their account is a
    /// retirement account or unstamped: no realized gain on the
    /// return, but a purchase there still washes a taxable account's
    /// loss (Rev. Rul. 2008-5). The loss-harvest look-back reads them, and
    /// the wash pass takes a retirement account's purchases as
    /// replacements; it never pairs them.
    pub wash_only: Vec<WashOnlyTrade>,
    /// The provider CLI's integrity warnings on the captured feed
    /// (`crate::feed_warning`): its rows may be incomplete, so the realized
    /// figure and the wash-sale look-back say so.
    pub feed_warnings: Vec<crate::feed_warning::FeedWarning>,
    /// The lot-history years (earlier, or the next) whose capture carried a
    /// feed warning or left rows out (malformed, with no state or no
    /// symbol): lots read from them may be short, so saved gains are not
    /// repriced from them (`crate::trades::check_replay`).
    pub short_history: Vec<u16>,
    /// The account numbers the provider marks as its login's default, from
    /// every capture the rows were read from (the year's and its
    /// neighbours'): a row naming one of them belongs to the default book
    /// even when its own feed does not carry the mark.
    pub default_accounts: BTreeSet<String>,
    /// Per account number the rows name, what their tags say of the account
    /// (its kind, the default mark): what `crate::books` labels the
    /// account's book from.
    pub account_facts: BTreeMap<String, crate::accounts::AccountFacts>,
    /// How the provider's own (default-account) book is shown: its display
    /// name (`crate::books`). `None` shows the provider id.
    pub label: Option<String>,
    /// How each non-default account's book is shown, by account number
    /// (the label rules in `crate::books`). An account missing here is shown
    /// by its last four digits, never its number.
    pub account_labels: BTreeMap<String, String>,
    /// Rows whose state says they never executed (cancelled / resting orders
    /// — Robinhood's consumer contract: only `filled` rows carry realized
    /// data). Legitimately empty, so counted but not warned.
    pub unexecuted_rows: usize,
    /// Rows with NO state at all — unknown, per the provider contract never
    /// silently treated as unexecuted; skipped and NAMED.
    pub unknown_state_rows: usize,
    /// Executed rows whole but for their symbol (a provider CLI that could
    /// not resolve the instrument leaves it out): the pairing cannot tell
    /// which position they trade, so they are left out and NAMED with their
    /// cash.
    pub unidentified: Unidentified,
    /// Multi-leg option orders (spreads, rolls) whose legs the adapter could
    /// not price from their own fills, so it apportioned the net premium
    /// between them by its rule: each leg still opens or closes its own
    /// contract, but the split between them is an estimate, and named. Per
    /// cause, because the remedy differs.
    pub leg_estimates: BTreeMap<LegEstimateCause, LegEstimateTally>,
    /// The ADAPTER's sentence on its apportioning rule and its remedy, for
    /// the estimate warning (the engine names only the data).
    pub leg_estimate_note: Option<String>,
    /// A provider-specific sentence the ADAPTER attaches to the unresolved-
    /// options warning (e.g. which upstream feed is missing) — the engine
    /// stays provider-agnostic; the adapter that owns the gap names it.
    pub caveat: Option<String>,
    /// Non-trade rows (expirations, assignments, exercises) whose instrument
    /// is a § 1256 contract per [`section_1256_kind`]. They never become
    /// [`Trade`]s, but a § 1256 instrument touched only by an expiry is still
    /// a Form 6781 fact, so it reaches the detection.
    pub section_1256_non_trade: Vec<Instrument>,
    /// The adjacent years' captures (`crate::trades::attach_history`), or
    /// `None` when `trades` were read alone. One value, so the engine sees
    /// either no history or a complete one.
    pub history: Option<LotHistory>,
    /// The date the capture these trades were read from is current through
    /// (`crate::trades::capture_as_of`); `None` for trades not read from a
    /// capture. Engine-ignored: it dates the provider's rows for display.
    pub as_of: Option<String>,
    /// The feeds the provider registers that this capture predates (their
    /// schemas, sorted): their rows are absent from it. The reader gathers
    /// each read year's into [`LotHistory::feed_gaps`]; the engine reads
    /// them there.
    pub missing_feeds: Vec<String>,
    /// First required payload absent from this book or its attached history.
    /// An older revision of a present feed is a separate, reported caveat.
    pub absent_feed: Option<&'static str>,
    /// The whole-history feeds (their schemas) left out because the capture
    /// names no year to scope them to (`crate::trades`, `whole_history`),
    /// warned apart with the re-pull that fixes it. Not counted in
    /// `unreadable_sources`; every gate on an unreadable capture reads both
    /// through [`ProviderTrades::unreadable_total`].
    pub unscoped_feeds: Vec<&'static str>,
    /// The whole-history feeds left out because the capture records several
    /// windows and does not say it read them once (`single_read`): a
    /// collector that reads such a feed once per month window and folds the
    /// answers repeats every lot, which the rows cannot show
    /// (`crate::trades`, `whole_history`). Counted with the unreadable ones
    /// in [`ProviderTrades::unreadable_total`].
    pub repeated_feeds: Vec<&'static str>,
}

impl ProviderTrades {
    /// The payloads the reader could not use: those stored under a schema
    /// this build cannot read, and the whole-history feeds left out, of a
    /// capture with no year or read once per window.
    pub fn unreadable_total(&self) -> usize {
        self.unreadable_sources + self.unscoped_feeds.len() + self.repeated_feeds.len()
    }
}
