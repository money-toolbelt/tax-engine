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

mod carried;
mod split;
mod transfer;
mod wash;

#[cfg(test)]
mod events_tests;
#[cfg(test)]
mod history_tests;
#[cfg(test)]
mod retirement_tests;
#[cfg(test)]
mod scale_tests;
#[cfg(test)]
mod section_1256_tests;
#[cfg(test)]
mod split_tests;
#[cfg(test)]
mod transfer_tests;

pub use split::SplitRecord;
pub use transfer::{TransferFee, TransferRecord};
// Named by consumers matching on `TransferRecord::found`; only tests do yet.
#[cfg_attr(not(test), allow(unused_imports))]
pub use transfer::TransferFound;
use wash::{
    wash_pass, CloseEvent, Held, LotState, OpenClaim, OpenEvent, WashLog, WASH_WINDOW_DAYS,
};
pub use wash::{WashIdentity, WashSales, WashTotals, SHARES_PER_CONTRACT};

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
    /// The capture exists but cannot be read (torn, or a schema this build
    /// has no reader for), rather than being absent.
    pub unreadable: bool,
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
    /// Its purchases replace the household's loss: a return taxpayer's own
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
    /// counted here and NAMED in a warning, never a silent `continue`.
    pub unreadable_sources: usize,
    /// Transfer fees the provider charged (an outgoing ACATS fee): a cost of
    /// moving the account, not of any lot, so neither basis nor a deduction
    /// here. Named in `realized_transfer_fees`.
    pub transfer_fees: Vec<TransferFee>,
    /// Rows from the provider's tax-advantaged accounts (a traditional or
    /// Roth IRA), per account kind: their trades realize nothing on the
    /// household's return, so they are left out and counted.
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
    /// retirement account or unstamped: no realized gain of the
    /// household's, but a purchase there still washes a taxable account's
    /// loss (Rev. Rul. 2008-5). The loss-harvest look-back reads them, and
    /// the wash pass takes a retirement account's purchases as
    /// replacements; it never pairs them.
    pub wash_only: Vec<WashOnlyTrade>,
    /// The provider CLI's integrity warnings on the captured feed
    /// (`crate::feed_warning`): its rows may be incomplete, so the realized
    /// figure and the wash-sale look-back say so.
    pub feed_warnings: Vec<crate::feed_warning::FeedWarning>,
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
}

/// A year whose capture predates feeds the provider registers: rows only
/// those feeds record (an option event, a transfer in kind) are not in the
/// replay for that year.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FeedGap {
    pub year: u16,
    /// The missing feeds' schemas, sorted.
    pub feeds: Vec<String>,
}

/// A provider's captures around the tax year: what the engine replays to
/// find the lots `trades` close (IRC § 1222) and the washes that cross the
/// year boundary (§ 1091, § 1223(3)).
#[derive(Debug, Clone)]
pub struct LotHistory {
    /// The tax year the provider's `trades` belong to. It bounds the
    /// year-end reading of the open lots and how far into `later` a
    /// replacement can sit.
    pub year: u16,
    /// The trades of the captures of the years before `year`,
    /// chronological, contiguous back to `gap`. Replayed for their lots and
    /// wash deferrals; their sales are not this year's.
    pub earlier: Vec<Trade>,
    /// Where `earlier` stops: the latest prior year with no readable capture.
    pub gap: HistoryGap,
    /// The trades of the next year's capture. Only openings within the wash
    /// window of the year end are read, as replacements.
    pub later: Vec<Trade>,
    /// The [`ProviderTrades::wash_only`] trades of the captures `earlier`
    /// comes from, chronological: an earlier year's retirement purchase
    /// replaces a loss sold in the first days of the year, and the earlier
    /// years' own washes use it up in order.
    pub earlier_wash_only: Vec<WashOnlyTrade>,
    /// The next year's [`ProviderTrades::wash_only`] trades. Only
    /// purchases within the wash window of the year end are read.
    pub later_wash_only: Vec<WashOnlyTrade>,
    /// Whether the next year's capture was read.
    pub next_year: NextYear,
    /// What the provider's positions capture says it held: the evidence the
    /// lots carried in from `earlier` are reconciled against.
    pub holdings: Holdings,
    /// The years read (the earlier ones and `year` itself) whose capture
    /// predates a feed the provider registers, oldest first. A lot the
    /// replay still holds across such a year may have left by a row only
    /// the missing feed records, so the phantom warnings name them.
    pub feed_gaps: Vec<FeedGap>,
}

/// The holdings evidence for one provider's carried lots, as the reader
/// found it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Holdings {
    /// A positions capture the trades cover: between the year start and its
    /// day, every trade of the provider is in a capture the engine reads.
    Snapshot(HeldBook),
    /// No usable capture, and why. The carried lots are kept as they are,
    /// and named as unverified.
    Unverified(UnverifiedReason),
}

/// Why carried lots could not be checked against holdings.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub enum UnverifiedReason {
    /// The provider has no positions capture.
    NoCapture,
    /// No capture falls where the trades captures cover every trade
    /// between it and the year start.
    OutsideCoverage,
    /// The capture has no per-symbol holdings feed (account totals only).
    NoPerSymbolFeed { as_of: String },
    /// The capture's per-symbol feed was page-capped: an unlisted symbol
    /// would read as sold.
    PageCapped { as_of: String },
    /// The capture file does not parse, or is not a tagged snapshot.
    Unreadable { as_of: String },
    /// The capture carries no option positions.
    NoOptionFeed { as_of: String },
    /// An option row has no contract identity, so it could be any carried
    /// contract.
    UnkeyedOptionRow { as_of: String },
    /// A holding's quantity does not parse.
    UnparsedQuantity { as_of: String },
    /// A trade of the symbol is undated, so the quantity between the
    /// capture and the year start is unknown.
    UndatedTrade,
    /// The capture does not tag its rows with their accounts, so it cannot
    /// say what one account other than the default held.
    NoAccountTags { as_of: String },
}

impl UnverifiedReason {
    pub fn label(&self) -> &'static str {
        match self {
            UnverifiedReason::NoCapture => "no_capture",
            UnverifiedReason::OutsideCoverage => "outside_coverage",
            UnverifiedReason::NoPerSymbolFeed { .. } => "no_per_symbol_feed",
            UnverifiedReason::PageCapped { .. } => "page_capped",
            UnverifiedReason::Unreadable { .. } => "unreadable",
            UnverifiedReason::NoOptionFeed { .. } => "no_option_feed",
            UnverifiedReason::UnkeyedOptionRow { .. } => "unkeyed_option_row",
            UnverifiedReason::UnparsedQuantity { .. } => "unparsed_quantity",
            UnverifiedReason::UndatedTrade => "undated_trade",
            UnverifiedReason::NoAccountTags { .. } => "no_account_tags",
        }
    }
}

impl std::fmt::Display for UnverifiedReason {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            UnverifiedReason::NoCapture => write!(f, "no positions capture"),
            UnverifiedReason::OutsideCoverage => write!(
                f,
                "no positions capture falls where the trades captures cover every trade \
                 between it and the year start"
            ),
            UnverifiedReason::NoPerSymbolFeed { as_of } => write!(
                f,
                "the positions capture of {as_of} has no per-symbol holdings feed"
            ),
            UnverifiedReason::PageCapped { as_of } => write!(
                f,
                "the positions capture of {as_of} has a page-capped per-symbol feed"
            ),
            UnverifiedReason::Unreadable { as_of } => {
                write!(f, "the positions capture of {as_of} is unreadable")
            }
            UnverifiedReason::NoOptionFeed { as_of } => write!(
                f,
                "the positions capture of {as_of} has no option positions, so carried \
                 option lots are not checked"
            ),
            UnverifiedReason::UnkeyedOptionRow { as_of } => write!(
                f,
                "the positions capture of {as_of} has an option row with no contract \
                 identity, so carried option lots are not checked"
            ),
            UnverifiedReason::UnparsedQuantity { as_of } => write!(
                f,
                "the positions capture of {as_of} lists a quantity that does not parse"
            ),
            UnverifiedReason::UndatedTrade => write!(
                f,
                "an undated trade leaves the quantity between the capture and the year \
                 start unknown"
            ),
            UnverifiedReason::NoAccountTags { as_of } => write!(
                f,
                "the positions capture of {as_of} does not tag its rows with their accounts"
            ),
        }
    }
}

/// What one positions capture held, per symbol.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HeldBook {
    /// The capture's day, ISO `YYYY-MM-DD`.
    pub as_of: String,
    /// Equity symbol → signed quantity in millionths (a short reads
    /// negative). A symbol the capture does not list was held at zero.
    pub equities: BTreeMap<String, i64>,
    /// Option contract key (the key the trades lifts give the contract) →
    /// signed contracts in millionths, or why the capture cannot check
    /// option lots (they are then not reconciled).
    pub options: Result<BTreeMap<String, i64>, UnverifiedReason>,
    /// Symbols the capture lists with a quantity that does not parse: held,
    /// but by how much is unknown, so they are not reconciled.
    pub unknown: BTreeSet<String>,
    /// The other accounts of the provider's login the capture tags its rows
    /// with, each its own book (the engine keeps one FIFO book per account,
    /// [`Trade::account`]). Empty for a capture that reads one account.
    pub accounts: BTreeMap<String, HeldBook>,
    /// The capture tags its rows with their accounts. An untagged capture
    /// cannot bound a non-default account's lots.
    pub tagged: bool,
    /// The numbers its rows mark as the login's default account: a
    /// trades row naming one of them belongs to the default book.
    pub default_accounts: BTreeSet<String>,
}

/// A lot carried in from an earlier year that was gone by the year start.
/// Either the holdings evidence ruled it out — closed at the boundary as an
/// unknown disposition: not a sale (no gain or loss, no Form 8949 row) and
/// not replacement capacity for a wash — or it is an option that expired
/// before the year with no closing row, listed as it is
/// ([`PhantomClass::ExpiredBefore`]): its own year's to resolve, so the
/// replay leaves it alone.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PhantomLot {
    pub provider: String,
    pub symbol: String,
    /// Opened by a sell (a short sale or a written option).
    pub short: bool,
    /// The opening trade's date.
    pub opened: String,
    /// Positive millionths.
    pub quantity: i64,
    /// The cash outlay the shares carried: positive for a long lot's cost,
    /// negative for a short's proceeds.
    pub basis: Amount,
    pub expires: Option<String>,
    /// What the lot's dates say about how it left.
    pub class: PhantomClass,
    /// The years it could have left in whose capture predates a feed the
    /// provider registers ([`LotHistory::feed_gaps`]): a row only that feed
    /// records may be its disposition. Empty when every such capture
    /// carries every feed.
    pub feed_gap_years: Vec<u16>,
}

/// How a phantom lot most likely left, read from its expiry against the
/// year. [`PhantomClass::ExpiresInYear`] and [`PhantomClass::Unrecorded`]
/// leave a question the captures cannot answer ([`PhantomClass::asks`]);
/// [`PhantomClass::ExpiredBefore`] is information.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum PhantomClass {
    /// An option expiring during the year that the positions capture rules
    /// out, with no expiration, exercise or assignment row before the
    /// capture. It expired, or was exercised or assigned, and if that
    /// happened in the year its premium is realized on this year's return.
    ExpiresInYear,
    /// Shares, or an option expiring after the year, that the positions
    /// capture rules out. A long left by a route the order feed does not
    /// record (a transfer out, a corporate action, an exercise or
    /// assignment that delivered the shares). A short is a sale the replay
    /// booked as opening one, because the shares it sold arrived by such a
    /// route or before the lot history starts.
    Unrecorded,
    /// An option that expired before the year with no closing row. It left
    /// by expiry, or by an exercise or assignment at it, in an earlier
    /// year, whose return its premium belonged to; it moves no figure of
    /// this year.
    ExpiredBefore,
}

impl PhantomClass {
    /// The class of a lot carried into `year`, from its option expiry.
    pub fn of(expires: Option<&str>, year: u16) -> PhantomClass {
        let year_start = format!("{year}-01-01");
        let year_end = format!("{year}-12-31");
        match expires.filter(|e| !e.is_empty()) {
            Some(e) if e < year_start.as_str() => PhantomClass::ExpiredBefore,
            Some(e) if e <= year_end.as_str() => PhantomClass::ExpiresInYear,
            _ => PhantomClass::Unrecorded,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            PhantomClass::ExpiresInYear => "expires_in_year",
            PhantomClass::Unrecorded => "unrecorded_route",
            PhantomClass::ExpiredBefore => "expired_before_year",
        }
    }

    /// Whether the lot leaves a question the captures cannot answer: how
    /// and when it left.
    pub fn asks(self) -> bool {
        self != PhantomClass::ExpiredBefore
    }

    /// What the class's lots are, after their count: the class line of the
    /// text view.
    pub fn summary(self) -> &'static str {
        match self {
            PhantomClass::ExpiresInYear => {
                "option lot(s) expiring in the year with no event row (can change the figure)"
            }
            PhantomClass::Unrecorded => {
                "lot(s) that left, or a short's shares that arrived, by a route the order feed \
                 does not record"
            }
            PhantomClass::ExpiredBefore => {
                "option lot(s) that expired before the year (no figure moves)"
            }
        }
    }
}

/// One symbol's phantom lots of one direction and class, across the books
/// that carried it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PhantomGroup {
    pub symbol: String,
    pub short: bool,
    pub class: PhantomClass,
    pub lots: usize,
    /// Positive millionths.
    pub quantity: i64,
    /// Σ [`PhantomLot::basis`].
    pub basis: Amount,
    /// The book ids, sorted.
    pub books: Vec<String>,
    /// The earliest and latest opening dates.
    pub opened_from: String,
    pub opened_to: String,
    pub expires: Option<String>,
}

/// The phantom lots grouped by symbol, direction and class, the largest
/// basis first (by magnitude: a short's basis is its proceeds, negative),
/// ties by symbol.
pub fn phantom_groups<'a>(lots: impl IntoIterator<Item = &'a PhantomLot>) -> Vec<PhantomGroup> {
    let mut by: BTreeMap<(&str, bool, PhantomClass), PhantomGroup> = BTreeMap::new();
    for lot in lots {
        let g = by
            .entry((lot.symbol.as_str(), lot.short, lot.class))
            .or_insert_with(|| PhantomGroup {
                symbol: lot.symbol.clone(),
                short: lot.short,
                class: lot.class,
                lots: 0,
                quantity: 0,
                basis: Amount::ZERO,
                books: Vec::new(),
                opened_from: lot.opened.clone(),
                opened_to: lot.opened.clone(),
                expires: lot.expires.clone(),
            });
        g.lots += 1;
        g.quantity += lot.quantity;
        g.basis += lot.basis;
        if let Err(at) = g.books.binary_search(&lot.provider) {
            g.books.insert(at, lot.provider.clone());
        }
        if lot.opened < g.opened_from {
            g.opened_from = lot.opened.clone();
        }
        if lot.opened > g.opened_to {
            g.opened_to = lot.opened.clone();
        }
    }
    let mut groups: Vec<PhantomGroup> = by.into_values().collect();
    groups.sort_by(|a, b| {
        b.basis
            .abs()
            .cmp(&a.basis.abs())
            .then_with(|| a.symbol.cmp(&b.symbol))
            .then_with(|| a.short.cmp(&b.short))
    });
    groups
}

/// Phantom lots totalled: one class's, or one book's.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct PhantomSum {
    pub lots: usize,
    /// Distinct symbols.
    pub symbols: usize,
    /// Positive millionths.
    pub quantity: i64,
    /// The long lots' cost (positive) and the short lots' proceeds
    /// (negative), apart: netting them would hide both.
    pub long_basis: Amount,
    pub short_basis: Amount,
}

impl PhantomSum {
    pub fn of<'a>(lots: impl IntoIterator<Item = &'a PhantomLot>) -> PhantomSum {
        let mut sum = PhantomSum::default();
        let mut symbols: BTreeSet<&str> = BTreeSet::new();
        for lot in lots {
            sum.lots += 1;
            sum.quantity += lot.quantity;
            if lot.short {
                sum.short_basis += lot.basis;
            } else {
                sum.long_basis += lot.basis;
            }
            symbols.insert(lot.symbol.as_str());
        }
        sum.symbols = symbols.len();
        sum
    }
}

/// Each class present among `lots` with its totals, in [`PhantomClass`]
/// order.
pub fn phantom_classes(lots: &[PhantomLot]) -> Vec<(PhantomClass, PhantomSum)> {
    let classes: BTreeSet<PhantomClass> = lots.iter().map(|l| l.class).collect();
    classes
        .into_iter()
        .map(|c| (c, PhantomSum::of(lots.iter().filter(|l| l.class == c))))
        .collect()
}

/// The state of the next year's capture, as the reader found it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NextYear {
    Read,
    /// No capture yet: the year has not started, or was never pulled.
    Missing,
    /// The capture exists but cannot be read; a December loss replaced in
    /// January goes unseen, and a warning names the file.
    Unreadable,
}

impl NextYear {
    pub fn label(self) -> &'static str {
        match self {
            NextYear::Read => "read",
            NextYear::Missing => "missing",
            NextYear::Unreadable => "unreadable",
        }
    }
}

/// An instrument as the adapter lifted it: the symbol (the canonical option
/// contract key for options) and whether it is an option.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Instrument {
    pub symbol: String,
    pub is_option: bool,
}

/// Why an instrument is a § 1256 contract (IRC § 1256(b)(1)).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Section1256Kind {
    /// A nonequity option on a broad-based index (§ 1256(g)(3)).
    IndexOption,
    /// A regulated futures contract (§ 1256(g)(1)).
    Future,
    /// An option on a futures contract — also a nonequity option.
    FutureOption,
}

impl Section1256Kind {
    pub fn label(self) -> &'static str {
        match self {
            Section1256Kind::IndexOption => "broad-based index option",
            Section1256Kind::Future => "futures contract",
            Section1256Kind::FutureOption => "futures option",
        }
    }
}

/// Option roots of cash-settled broad-based index options: Cboe S&P 500
/// (with weeklies, PM-settled and the mini XSP), Nasdaq-100 (with the
/// reduced-value XND), Russell 2000 (with the mini MRUT), VIX, the Dow, the
/// S&P 100, MSCI EAFE/EM. A recognizer, not the statute: an unlisted index
/// product reads as an equity option, so the list grows when a new product
/// shows up. ETF options (SPY, QQQ, IWM) and leveraged-ETF options (SPXL,
/// UVIX) are EQUITY options, not § 1256, and are deliberately absent. Not
/// year-specific: § 1256 is statute, not an annual parameter.
const BROAD_INDEX_OPTION_ROOTS: &[&str] = &[
    "SPX", "SPXW", "SPXPM", "XSP", "NDX", "NDXP", "XND", "RUT", "RUTW", "MRUT", "VIX", "VIXW",
    "DJX", "OEX", "XEO", "MXEA", "MXEF",
];

/// Classify an instrument as a § 1256 contract from its lifted symbol. The
/// root is the symbol's first token: the chain of an option contract key
/// (`SPX 2026-12-18 call 5000.00`) or of a strategy key (`SPX [..]`), the
/// ticker of an equity. A leading `/` is the futures convention (`/ESZ26`;
/// `./` prefixes a futures option), and every such instrument is § 1256.
/// Index roots count only for OPTIONS: an index itself is not tradable, and
/// a same-named equity ticker must not be misread.
pub fn section_1256_kind(symbol: &str, is_option: bool) -> Option<Section1256Kind> {
    let root = symbol.split_whitespace().next().unwrap_or("");
    if root.strip_prefix("./").is_some_and(|r| !r.is_empty()) {
        return Some(Section1256Kind::FutureOption);
    }
    if root.strip_prefix('/').is_some_and(|r| !r.is_empty()) {
        return Some(if is_option {
            Section1256Kind::FutureOption
        } else {
            Section1256Kind::Future
        });
    }
    let upper = root.to_ascii_uppercase();
    (is_option && BROAD_INDEX_OPTION_ROOTS.contains(&upper.as_str()))
        .then_some(Section1256Kind::IndexOption)
}

/// The § 1256 contracts in the year's captures and how the figure treats
/// them. Their net P/L on the year's closes (expiries, cash settlements and
/// offsetting trades alike, § 1256(c)(1)) leaves the holding-period split
/// and is 60% long-term / 40% short-term (§ 1256(a)(3)); they are outside
/// the § 1091 scan (§ 1256(f)(5)). Lots still open at the year end are not
/// marked to market (§ 1256(a)(1)): no capture holds their Dec 31 value.
#[derive(Debug, Clone, Default)]
pub struct Section1256 {
    /// One entry per (provider, root, kind), sorted.
    pub instruments: Vec<Section1256Instrument>,
    /// Valid trade rows on § 1256 instruments.
    pub trade_rows: usize,
    /// Non-trade rows (expirations/assignments) on § 1256 instruments.
    pub non_trade_rows: usize,
    /// Net P/L of the year's closed § 1256 slices (Form 6781 line 3): Σ
    /// [`Pair::gain`] over the pairs whose `section_1256` is set. No § 1091
    /// adjustment rides them, so it is also their cash P/L.
    pub matched_pl: Amount,
    /// The 60% of `matched_pl` in `long_term` (Form 6781 line 9), rounded
    /// half away from zero to the cent.
    pub long_term: Amount,
    /// The rest of `matched_pl`, in `short_term` (Form 6781 line 8).
    pub short_term: Amount,
    /// Closed § 1256 slices of the year.
    pub pairs: usize,
    /// Of those, the slices whose lot was opened before the year. A lot
    /// open at an earlier year's end was marked to market then
    /// (§ 1256(a)(1)), and § 1256(a)(2) adjusts this year's gain by that
    /// mark; the captures hold no mark, so their P/L runs from the cost.
    pub carried_pairs: usize,
    /// The P/L of `carried_pairs`, inside `matched_pl`.
    pub carried_pl: Amount,
    /// § 1256 lots still open (not past expiry) at capture end. § 1256(a)(1)
    /// marks them to market at the year's last business day; with no value
    /// for that day the engine carries them as untaxed basis.
    pub open_lots: usize,
    /// The cash those open lots carry, inside `open_cost_basis` (positive
    /// for a long's cost, negative for a written option's premium).
    pub open_basis: Amount,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Section1256Instrument {
    pub provider: String,
    /// The symbol's root (`SPX`, `/ESZ26`).
    pub root: String,
    pub kind: Section1256Kind,
    pub trade_rows: usize,
    pub non_trade_rows: usize,
    /// The year's closed slices on this instrument.
    pub pairs: usize,
    /// Their net P/L, inside [`Section1256::matched_pl`].
    pub pl: Amount,
}

/// The 60% long-term part of a net § 1256 gain or loss (§ 1256(a)(3)),
/// rounded half away from zero to the cent; the caller's 40% is the rest,
/// so the two always sum to the net. Statute, not a yearly parameter.
pub fn section_1256_long_part(net: Amount) -> Amount {
    prorate(net, 60, 100)
}

/// The realized gain of the pairs NOT on a § 1256 contract, by holding
/// period: (short-term, long-term), an Unknown term counting as short.
fn holding_period_sums<'a>(pairs: impl IntoIterator<Item = &'a Pair>) -> (Amount, Amount) {
    let (mut short, mut long) = (Amount::ZERO, Amount::ZERO);
    for pair in pairs.into_iter().filter(|p| p.section_1256.is_none()) {
        if pair.term == Term::Long {
            long += pair.gain();
        } else {
            short += pair.gain();
        }
    }
    (short, long)
}

/// The realized figure by character over a subset of the year's pairs (a
/// date window): (short-term, long-term). A pair on a § 1256 contract
/// leaves the holding-period split: those pairs' net is split 60% long /
/// 40% short (§ 1256(a)(3), Form 6781 lines 7–9). Every other pair goes by
/// its [`Pair::term`] (an Unknown term counts as short). The year's own
/// figure takes its § 1256 part from [`RealizedYtd::section_1256`] instead,
/// where that net is computed once.
pub fn split_by_character<'a>(pairs: impl IntoIterator<Item = &'a Pair>) -> (Amount, Amount) {
    let pairs: Vec<&Pair> = pairs.into_iter().collect();
    let (short, long) = holding_period_sums(pairs.iter().copied());
    let s1256: Amount = pairs
        .iter()
        .filter(|p| p.section_1256.is_some())
        .map(|p| p.gain())
        .sum();
    let s1256_long = section_1256_long_part(s1256);
    (short + s1256 - s1256_long, long + s1256_long)
}

/// (trade rows, non-trade rows, closed slices, their P/L) per (provider,
/// root, kind), folded into [`Section1256::instruments`] at the end.
type Section1256Tally =
    std::collections::BTreeMap<(String, String, Section1256Kind), (usize, usize, usize, Amount)>;

fn root_of(symbol: &str) -> String {
    symbol.split_whitespace().next().unwrap_or("").to_string()
}

/// The year's realized-gains analysis over every captured provider.
#[derive(Debug, Clone)]
pub struct RealizedYtd {
    /// Realized P/L of the matched pairs whose [`Pair::term`] is not
    /// Long (an Unknown holding period counts here), plus the 40% of the
    /// § 1256 net ([`Section1256::short_term`]).
    pub short_term: Amount,
    /// Realized P/L of the matched pairs held more than a year (§ 1222),
    /// counting lots opened in earlier years' captures, plus the 60% of the
    /// § 1256 net ([`Section1256::long_term`]).
    pub long_term: Amount,
    /// VALID TRADE rows considered across providers.
    pub trades: usize,
    /// Closing↔lot match events (a close consuming two lots counts twice).
    pub matched_pairs: usize,
    /// CLOSING rows with any portion no OPENING could be matched to.
    pub unmatched_closes: usize,
    /// Closing cash flow excluded from the P/L because it could not be paired
    /// (unmatched closes' unmatched share + sign-violating closes).
    pub excluded_cash_flow: Amount,
    /// Remaining net cash outlay of lots still open at the end of the capture
    /// (a long lot contributes its unreturned cost positively; an open short's
    /// proceeds contribute negatively). Carried, not taxed.
    pub open_cost_basis: Amount,
    /// Net premium cash of option positions the capture CANNOT resolve: open
    /// option lots past their expiration (no closing order and no
    /// expiration, exercise or assignment event visible — worthless expiry
    /// cannot be told apart from assignment), plus mixed open/close (roll)
    /// orders whose net
    /// premium cannot be split. Equals the would-be P/L under the
    /// worthless-expiry reading for the expired lots; deliberately NOT in
    /// `short_term`, and named in `warnings[]`.
    pub unresolved_options: Amount,
    /// Expired-unresolved option lots + mixed orders behind that figure.
    pub unresolved_option_lots: usize,
    /// Rows skipped for a non-VALID status.
    pub skipped_invalid: usize,
    /// Rows excluded by the sign/shape validation (same-sign quantity and
    /// cash, or a zero quantity).
    pub sign_violations: usize,
    /// The books the figure is computed from (its scope): one per provider,
    /// and one per further account of a provider that tags its rows.
    pub providers: Vec<String>,
    /// How each book is shown (`crate::books`): book id → label.
    pub labels: BTreeMap<String, String>,
    /// The § 1091 wash-sale analysis over the whole household book (all
    /// providers and accounts the capture sees, their retirement accounts'
    /// purchases included) — `short_term` above is ALREADY adjusted by
    /// `deferred_into_open_basis` and `disallowed_by_retirement`.
    pub wash_sales: WashSales,
    /// The § 1256 contracts (Form 6781) and their 60/40 split, stated in
    /// the `realized_section_1256` warning when anything is found.
    pub section_1256: Section1256,
    /// Every matched slice: one lot (or the part of it) closed by one
    /// trade, with its § 1091 adjustments and its holding period. Σ
    /// [`Pair::gain`] over the pairs is `short_term + long_term`. The Form
    /// 8949 export (`crate::export::rows`) writes one row per pair, so the
    /// figure and the rows are one computation. The year's sales only.
    pub pairs: Vec<Pair>,
    /// The lots open at the end of the year, one entry per run of shares
    /// with one basis and one holding period. Σ ([`OpenLot::cost`] +
    /// [`OpenLot::wash_basis`]) is `open_cost_basis`.
    pub open_lots: Vec<OpenLot>,
    /// Lots carried in from earlier years that were gone by the year start:
    /// those the holdings evidence ruled out, closed at the boundary as an
    /// unknown disposition, and the options that expired before the year
    /// with no closing row. In no figure and no row; each carries its
    /// [`PhantomClass`], and the warnings name them by symbol
    /// (`realized_phantom_lots` for the classes that ask,
    /// `realized_phantom_lots_expired` for the expired options).
    pub phantom_lots: Vec<PhantomLot>,
    /// Shares moved between accounts in kind (ACATS), one entry per transfer
    /// out: where the lots went and how the receiving side was found. No
    /// transfer is a sale; an unmatched one is named, never booked.
    pub transfers: Vec<TransferRecord>,
    /// Incoming transfers no sending side was found for: their shares have
    /// no basis here.
    pub unmatched_incoming: Vec<TransferRecord>,
    /// The splits and reverse splits the books' rows carried, as applied
    /// (the `split` submodule). One with any problem is named in the
    /// `realized_splits` warning.
    pub splits: Vec<SplitRecord>,
    /// Every provider's transfer fees ([`ProviderTrades::transfer_fees`]).
    pub transfer_fees: Vec<TransferFee>,
    /// Rows left out because their account is tax-advantaged, per account
    /// kind, across providers.
    pub sheltered_rows: BTreeMap<String, usize>,
    /// Rows left out because their account is registered to someone other
    /// than the household, per account kind, across providers.
    pub other_registration_rows: BTreeMap<String, usize>,
    /// Rows left out because their account is a 529 education account, per
    /// account kind, across providers.
    pub education_rows: BTreeMap<String, usize>,
    /// Rows left out because their account-tax stamp is incomplete, per
    /// account kind, across providers.
    pub unstamped_rows: BTreeMap<String, usize>,
    /// The lot history each provider's figure was computed with.
    pub history: Vec<ProviderHistory>,
    pub warnings: Vec<Warning>,
}

/// Shares of one lot open at the end of the year, with one basis and one
/// holding period: what the next year's sale of them starts from.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OpenLot {
    pub provider: String,
    pub symbol: String,
    /// Opened by a sell (a short sale or a written option).
    pub short: bool,
    /// The opening trade's date.
    pub opened: String,
    /// Positive millionths.
    pub quantity: i64,
    /// The cash outlay these shares still carry: positive for a long lot's
    /// cost, negative for an open short's proceeds.
    pub cost: Amount,
    /// Loss disallowed on a washed sale and deferred into these shares
    /// (§ 1091(d)), from this year or an earlier one.
    pub wash_basis: Amount,
    /// Days of holding period taken on from the washed shares (§ 1223(3)).
    pub wash_tacked_days: i64,
    /// The option's expiration, when it is one.
    pub expires: Option<String>,
}

impl OpenLot {
    /// The date the holding period runs from: `opened`, moved back by the
    /// tacked days. A short position has none until it is covered.
    pub fn acquired(&self) -> Option<String> {
        if self.short {
            return None;
        }
        iso_days(&self.opened)
            .and_then(|day| iso_from_days(day - self.wash_tacked_days))
            .or_else(|| Some(self.opened.clone()))
    }

    /// The last day a sale is still short-term (the first anniversary of
    /// [`OpenLot::acquired`]); a sale after it is long-term (§ 1222).
    pub fn short_term_through(&self) -> Option<String> {
        anniversary(&self.acquired()?)
    }
}

/// One provider's lot history: which years the engine replayed, where it
/// stopped, and how many of the year's sales still found no lot.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProviderHistory {
    pub provider: String,
    /// The earliest year whose capture was replayed (`None`: no earlier
    /// capture).
    pub from_year: Option<u16>,
    /// Where the history stops (`None` when no history was looked up).
    pub gap: Option<HistoryGap>,
    /// The year's sales closing a lot from an earlier year's capture.
    pub prior_lots_closed: usize,
    /// The year's closes with no matched opening.
    pub unmatched_closes: usize,
    /// The provider's trades in the next year's capture that the engine read
    /// as replacements.
    pub later_openings: usize,
    /// The next year's capture (`None` when no history was looked up).
    pub next_year: Option<NextYear>,
    /// The tax year the history was read around (`None`: no history).
    pub year: Option<u16>,
    /// The day of the positions capture the carried lots were reconciled
    /// against (`None`: no usable capture, or nothing carried).
    pub holdings_as_of: Option<String>,
    /// The carried shares closed as an unknown disposition (the options
    /// that expired before the year, listed but not closed, are not in it).
    pub phantom: PhantomTotals,
    /// The read years whose capture predates a feed the provider
    /// registers ([`LotHistory::feed_gaps`]; empty with no history).
    pub feed_gaps: Vec<FeedGap>,
    /// Carried symbols the evidence could not check, and why (`None`: every
    /// carried symbol was checked, or nothing was carried).
    pub unverified: Option<Unverified>,
    /// The adapter's sentence on what its feed does not record (the
    /// provider's [`ProviderTrades::caveat`]), for the phantom warning.
    pub caveat: Option<String>,
    /// Instruments whose year's trades net to zero, with no lot carried
    /// into the year, that the book still holds lots on at the year end.
    pub flat_with_open_lots: usize,
    /// The cash check (`None` when no lot history was read).
    pub cash_check: Option<CashCheck>,
}

/// A provider's year realizes the cash its trades moved, adjusted for the
/// lots at either end: its cash P/L equals its net trading cash, less the
/// basis of the lots it carried into the year and closed, plus the cash in
/// the lots it opened and still holds at the engine's clock. An account
/// flat at both ends (no lot carried in once the phantom guard has run, none
/// held at the clock) has neither adjustment. The figures side by side, and
/// what the book could not resolve.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CashCheck {
    /// The year's matched pairs' cash P/L, before § 1091 (a wash
    /// adjustment moves P/L between sales; it moves no cash).
    pub realized: Amount,
    /// The signed cash of every trade row of the year, an exercise or
    /// assignment's share leg included.
    pub net_cash: Amount,
    /// The signed cash the year drew out of the lots carried into it: what
    /// they held entering the year less what they still hold at the clock
    /// (a long's basis is negative cash). A carried option that expired
    /// unresolved this year counts as drawn, as a year-opened one does.
    pub carried: Amount,
    /// The signed cash still in the lots the year opened and holds at the
    /// clock (a long's cost is negative cash).
    pub held: Amount,
    /// The signed lot cash the year's transfers in kind moved into the
    /// account, less what they moved out (a long's basis is negative cash):
    /// lots that arrive realize their basis when sold, and lots that leave
    /// take their cost with them, with no trading cash either way.
    pub transferred: Amount,
    /// No lot carried in, none held at the clock and none transferred:
    /// `carried`, `held` and `transferred` are zero, and the warning keeps
    /// the flat account's wording.
    pub flat: bool,
    /// Option lots past expiry the book could not resolve.
    pub unresolved_lots: usize,
    /// Their remaining premium (signed cash).
    pub unresolved_cash: Amount,
    /// Closes no lot was found for.
    pub unmatched_closes: usize,
    /// The cash of those closes' unmatched shares.
    pub unmatched_cash: Amount,
}

impl CashCheck {
    /// The gap past which the check fires: rounding across a year of
    /// pro-rata slices stays far below it, and a missed trade does not.
    pub const TOLERANCE: Amount = Amount::from_cents(5_000);

    /// What the year should have realized: net trading cash, plus the cash
    /// drawn from carried lots, less the cash still in the year's own, plus
    /// the lot cash transfers moved in (net of what they moved out).
    pub fn expected(&self) -> Amount {
        self.net_cash + self.carried - self.held + self.transferred
    }

    /// Realized less expected (less net cash, for a flat account).
    pub fn difference(&self) -> Amount {
        self.realized - self.expected()
    }

    pub fn fires(&self) -> bool {
        self.difference().abs() > Self::TOLERANCE
    }
}

/// One provider's carried shares closed as an unknown disposition.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct PhantomTotals {
    /// Symbols with any phantom shares.
    pub symbols: usize,
    /// Shares and contracts together, in millionths.
    pub quantity: i64,
    /// The cash outlay they carried ([`PhantomLot::basis`]).
    pub basis: Amount,
}

/// Carried symbols left unreconciled.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Unverified {
    pub symbols: usize,
    /// Each cause once, sorted.
    pub reasons: Vec<UnverifiedReason>,
}

/// One matched slice: `quantity` of one opening lot closed by one trade.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Pair {
    pub provider: String,
    pub symbol: String,
    /// The opening trade's date.
    pub opened: String,
    /// The closing trade's date.
    pub closed: String,
    /// Positive millionths.
    pub quantity: i64,
    /// The opening trade's cash for this slice (signed, net of fees).
    pub open_cash: Amount,
    /// The closing trade's cash for this slice (signed, net of fees).
    pub close_cash: Amount,
    /// The lot was opened by a sell (a short sale or a written option).
    pub short_sale: bool,
    /// The holding period, from [`Pair::acquired`] to `closed`.
    pub term: Term,
    /// The instrument is a § 1256 contract (Form 6781, not Form 8949).
    pub section_1256: Option<Section1256Kind>,
    /// The loss on this slice that § 1091 disallows (zero or positive).
    pub wash_disallowed: Amount,
    /// Loss disallowed on an EARLIER sale and deferred into this slice's
    /// lot as a replacement: it raises this slice's basis (zero or positive).
    pub wash_basis: Amount,
    /// Days of holding period this slice takes on from the washed shares
    /// whose loss it absorbed (IRC § 1223(3); Pub 550, "Wash Sales": the
    /// new shares' holding period includes the old ones'). Zero unless
    /// `wash_basis` came from a long-side wash. A chain adds up: the washed
    /// shares' own tacked days ride along.
    pub wash_tacked_days: i64,
    /// The capture the closing trade came from. Only [`Span::Year`] pairs
    /// leave the engine; the earlier years' are replayed for their washes.
    pub span: Span,
    /// The slice was closed by an option exercise or assignment: no sale,
    /// no gain or loss — its premium moved into the share leg. Kept in the
    /// lot's share order for the wash pass, which never reads it as
    /// replacement capacity; it never leaves the engine.
    pub transfer: bool,
    /// The splits since the closing trade, when the replay restated its
    /// quantity in the instrument's newer shares ([`Trade::restated`]):
    /// `quantity` is in those shares, [`Pair::traded_quantity`] what was
    /// sold.
    pub restated: Option<Ratio>,
}

impl Pair {
    /// The acquisition date the holding period runs from. A short sale's
    /// property is acquired when the position is covered, so the closing
    /// date (the Form 8949 instructions for short sales). A replacement
    /// slice's date moves back by its [`Pair::wash_tacked_days`] (§ 1223(3)),
    /// so Form 8949 column (b) agrees with the row's box.
    pub fn acquired(&self) -> String {
        if self.short_sale {
            return self.closed.clone();
        }
        iso_days(&self.opened)
            .filter(|_| self.wash_tacked_days > 0)
            .and_then(|day| iso_from_days(day - self.wash_tacked_days))
            .unwrap_or_else(|| self.opened.clone())
    }

    /// Splits the slice at `at` shares (0 < at < quantity): `self` keeps
    /// the first `at`, the returned pair holds the rest. Every amount is
    /// prorated by quantity with the remainder on the second part, so the
    /// two always sum to the original exactly. Only valid while the shares
    /// are uniform (one basis, one holding period), which the wash pass
    /// guarantees by splitting a replacement where each deferral lands.
    fn split_off(&mut self, at: i64) -> Pair {
        let whole = self.quantity;
        let mut rest = self.clone();
        let part = |field: &mut Amount, other: &mut Amount| {
            let first = prorate(*field, at, whole);
            *other = *field - first;
            *field = first;
        };
        part(&mut self.open_cash, &mut rest.open_cash);
        part(&mut self.close_cash, &mut rest.close_cash);
        part(&mut self.wash_basis, &mut rest.wash_basis);
        part(&mut self.wash_disallowed, &mut rest.wash_disallowed);
        self.quantity = at;
        rest.quantity = whole - at;
        rest
    }

    /// The shares the slice's sale traded, in the units it traded them
    /// (`quantity` itself is in the newer shares of any split since).
    pub fn traded_quantity(&self) -> i64 {
        self.restated
            .map_or(self.quantity, |r| r.undo(self.quantity))
    }

    /// The slice's cash P/L, before any § 1091 adjustment.
    pub fn pl(&self) -> Amount {
        self.open_cash + self.close_cash
    }

    /// The slice's realized gain after § 1091: a disallowed loss added
    /// back, a deferred loss from an earlier sale subtracted.
    pub fn gain(&self) -> Amount {
        self.pl() + self.wash_disallowed - self.wash_basis
    }
}

/// A pair's holding period.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Term {
    Short,
    Long,
    /// A date does not parse, so the holding period cannot be known.
    Unknown,
}

impl Term {
    /// Held more than one year: sold after the first anniversary of the
    /// acquisition date (Pub 550, "Holding Period"). A lot bought on Feb 29
    /// reaches its anniversary on Feb 28 of the next year. Both dates must
    /// pass [`iso_days`], or the term is Unknown.
    pub fn of(acquired: &str, sold: &str) -> Term {
        let Some(anniversary) = anniversary(acquired) else {
            return Term::Unknown;
        };
        if iso_days(sold).is_none() {
            return Term::Unknown;
        }
        if &sold[..10] > anniversary.as_str() {
            Term::Long
        } else {
            Term::Short
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Term::Short => "short",
            Term::Long => "long",
            Term::Unknown => "unknown",
        }
    }
}

/// The first anniversary of an acquisition date, the last day a sale is
/// still short-term (Pub 550, "Holding Period"). Feb 29 reaches it on Feb 28.
/// `None` when the date does not pass [`iso_days`].
fn anniversary(acquired: &str) -> Option<String> {
    iso_days(acquired)?;
    let year: u16 = acquired[..4].parse().ok()?;
    let rest = &acquired[4..10];
    Some(if rest == "-02-29" {
        format!("{}-02-28", year + 1)
    } else {
        format!("{}{rest}", year + 1)
    })
}

/// The first day a sale of a lot acquired on `acquired` is long-term: the
/// day after its first anniversary ([`Term::of`]).
pub fn long_term_from(acquired: &str) -> Option<String> {
    crate::core::time::iso_from_days(iso_days(&anniversary(acquired)?)? + 1)
}

/// Parse a signed decimal quantity string (`"400"`, `"-400"`, `"0.5"`) into
/// millionths. Exact integer arithmetic, at most six fraction digits — the
/// same discipline as [`Amount::parse`], scaled for share/contract counts.
pub fn parse_qty(raw: &str) -> Option<i64> {
    let s = raw.trim();
    let (negative, rest) = match s.strip_prefix('-') {
        Some(r) => (true, r),
        None => (false, s.strip_prefix('+').unwrap_or(s)),
    };
    let (whole, frac) = match rest.split_once('.') {
        Some((w, f)) => (w, f),
        None => (rest, ""),
    };
    if (whole.is_empty() && frac.is_empty())
        || !whole.chars().all(|c| c.is_ascii_digit())
        || !frac.chars().all(|c| c.is_ascii_digit())
        || frac.len() > 6
    {
        return None;
    }
    let whole: i64 = if whole.is_empty() {
        0
    } else {
        whole.parse().ok()?
    };
    let mut millionths = whole.checked_mul(1_000_000)?;
    if !frac.is_empty() {
        let scale = 10i64.pow(6 - frac.len() as u32);
        millionths = millionths.checked_add(frac.parse::<i64>().ok()? * scale)?;
    }
    Some(if negative { -millionths } else { millionths })
}

/// Millionths → the shortest signed decimal string (`2_500_000` → `"2.5"`,
/// `-500_000` → `"-0.5"`) — the inverse of [`parse_qty`].
pub fn fmt_qty(millionths: i64) -> String {
    let sign = if millionths < 0 { "-" } else { "" };
    let abs = millionths.unsigned_abs();
    let (whole, frac) = (abs / 1_000_000, abs % 1_000_000);
    if frac == 0 {
        return format!("{sign}{whole}");
    }
    let digits = format!("{frac:06}");
    format!("{sign}{whole}.{}", digits.trim_end_matches('0'))
}

/// An open lot awaiting closes: what remains of one OPENING trade.
#[derive(Debug, Clone)]
struct Lot {
    /// The GLOBAL id in the wash log (index into `WashLog::lots`).
    id: usize,
    /// +1 long (opened by a buy), −1 short (opened by a sell).
    direction: i8,
    /// The instrument's expiration date, when it has one (options).
    expires: Option<String>,
    /// Unmatched quantity, positive millionths.
    qty_remaining: i64,
    qty_total: i64,
    /// The opening trade's full cash flow — the pro-rata base.
    net_total: Amount,
    /// Cash flow not yet consumed by matches. Tracking the remainder (instead
    /// of re-prorating) keeps a fully-consumed lot's shares summing exactly to
    /// its `net_total`, so no rounding drift leaks into the total.
    net_remaining: Amount,
    /// A § 1256 contract: open at year end means marked to market.
    section_1256: bool,
    /// The opening trade's date.
    date: String,
    /// The capture the opening came from.
    span: Span,
    /// The lot arrived in this book by a transfer in kind: its cash was
    /// carried in by the transfer, not by the book's own trades or its
    /// earlier years (the cash check counts it apart).
    received: bool,
}

/// A lot open at the end of the year, as the FIFO book left it — the cash
/// side of an [`OpenLot`]; the wash pass supplies the rest.
struct LotEnd {
    id: usize,
    provider: String,
    symbol: String,
    short: bool,
    opened: String,
    expires: Option<String>,
    /// Shares of the lot sold before the end, so the open shares are
    /// `[closed, closed + open)` in the lot's share order.
    closed: i64,
    open: i64,
    net_remaining: Amount,
}

/// Day number of a 10-char ISO date, for window arithmetic — the shared
/// grammar in `core::time` (impossible dates rejected, never normalized);
/// here a `None` lands in the counted-and-named undated rail like every
/// other unparseable date.
use crate::core::time::{iso_days, iso_from_days};

/// `net × part / whole`, rounded half away from zero — the pro-rata share of a
/// cash flow for a partial match. `whole` is never zero (a zero-quantity row
/// fails the shape check before matching).
fn prorate(net: Amount, part: i64, whole: i64) -> Amount {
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

fn sign(n: i64) -> i8 {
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
        skips.unreadable += source.unreadable_sources;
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
        if let Some(c) = &source.caveat {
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
enum Unapplied {
    /// The feed does not state the account's tax status.
    Unstamped,
    /// A retirement account that is someone else's: a minor's or custodial
    /// IRA, or one a trust or an estate inherited.
    NotHousehold,
    /// A retirement account whose registration tax-cli does not place.
    Unplaced,
}

/// A purchase kept off the taxable books ([`ProviderTrades::wash_only`])
/// that entered the wash log and is not applied: what the warnings name it
/// by.
struct WashOnlyOpen {
    lot: usize,
    why: Unapplied,
    /// The account's registration, when the row names one and it matters
    /// to why.
    registration: String,
    /// How its account is shown (`crate::books`).
    shown: String,
    symbol: String,
    date: String,
    /// Positive millionths.
    quantity: i64,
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
fn wash_only_opens(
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
fn account_shown(book: &ProviderTrades, account: Option<&str>) -> String {
    match account {
        Some(number) => book.account_labels.get(number).cloned().unwrap_or_else(|| {
            crate::accounts::bare_label(book.label.as_deref().unwrap_or(&book.provider), number)
        }),
        None => book_name(book),
    }
}

/// How many purchases the unapplied-purchases warning names for each reason
/// before "and N more".
const UNSTATED_BUYS_NAMED: usize = 8;

/// The unapplied purchases the pass met inside a loss's window, one line
/// each, grouped by why they were not applied (each group in date order,
/// the first [`UNSTATED_BUYS_NAMED`], then a count of the rest).
fn unstated_buys(wash: &WashSales, opens: &[WashOnlyOpen]) -> BTreeMap<Unapplied, Vec<String>> {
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
fn section_1256_closes(out: &mut RealizedYtd, mut tally: Section1256Tally) {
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
enum Count {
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
struct YearCounts {
    trades: usize,
    skipped_invalid: usize,
    sign_violations: usize,
    excluded_cash_flow: Amount,
    matched_pairs: usize,
    prior_lots_closed: usize,
    unmatched_closes: usize,
    /// The unmatched closes' share of `excluded_cash_flow`.
    unmatched_cash: Amount,
    section_1256_rows: Vec<(String, Section1256Kind)>,
}

impl YearCounts {
    fn record(&mut self, span: Span, count: Count) {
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

    fn fold_into(
        self,
        out: &mut RealizedYtd,
        history: &mut ProviderHistory,
        tally: &mut Section1256Tally,
    ) {
        out.trades += self.trades;
        out.skipped_invalid += self.skipped_invalid;
        out.sign_violations += self.sign_violations;
        out.excluded_cash_flow += self.excluded_cash_flow;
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
struct SliceClose<'a> {
    provider: &'a str,
    trade: &'a Trade,
    short_sale: bool,
    section_1256: Option<Section1256Kind>,
    span: Span,
}

impl Pair {
    /// One slice of `close`: `quantity` of the lot opened on `opened`, at
    /// the two cash shares. The § 1091 fields start empty (the wash pass
    /// fills them) and the term is decided once, in `compute_with`.
    fn slice(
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
fn transfer_slices(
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
fn share_leg(trade: &Trade, delivery: &Delivery, premium: Amount) -> Trade {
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
    }
}

fn compute_provider(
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
                    let Some(at) = queue
                        .iter()
                        .position(|lot| lot.direction == closes_direction)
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
fn trading_cash(trades: &[Trade], pairs: &[Pair]) -> (Amount, Amount) {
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
struct LotCash {
    /// A lot that can still trade entered the year (after the phantom guard).
    carried_live: bool,
    /// The signed cash those lots held entering the year.
    carried_in: Amount,
    /// Lots open at the clock, and the signed cash in them by where they
    /// were opened.
    open_lots: usize,
    carried_open: Amount,
    held: Amount,
    /// Option lots past expiry this year the book could not resolve.
    unresolved_lots: usize,
    unresolved_cash: Amount,
    /// The signed lot cash the year's transfers moved into the book (less
    /// what they moved out), and how many transfer rows moved any.
    transferred: Amount,
    transfers: usize,
}

impl LotCash {
    /// A transfer row of the year moved `cash` of lots into the book
    /// (negative: out of it).
    fn transfer(&mut self, cash: Amount) {
        self.transfers += 1;
        self.transferred += cash;
    }

    /// The year's start: the book after the phantom guard. An option lot
    /// that expired before `year_start` is an earlier year's unresolved
    /// position, not a holding.
    fn enter(&mut self, lots: &BTreeMap<String, VecDeque<Lot>>, year_start: Option<&str>) {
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
    fn open(&mut self, lot: &Lot) {
        self.open_lots += 1;
        if lot.span == Span::Earlier && !lot.received {
            self.carried_open += lot.net_remaining;
        } else {
            self.held += lot.net_remaining;
        }
    }

    /// An option lot that expired this year with no event to resolve it.
    fn unresolved(&mut self, lot: &Lot) {
        self.unresolved_lots += 1;
        self.unresolved_cash += lot.net_remaining;
    }

    fn check(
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
fn violates_shape(trade: &Trade) -> bool {
    trade.quantity == 0
        || (trade.signing == CashSigning::Raw
            && !trade.net_amount.is_zero()
            && sign(trade.quantity) == sign(trade.net_amount.cents()))
}

/// Whether the replay acts on a row at all: valid and of a matchable shape.
fn replayable(trade: &Trade) -> bool {
    trade.valid && !violates_shape(trade)
}

/// Whether a row must wait for a later row of its day to open the lot it
/// closes, given the `available` quantity the book holds in the direction
/// it would close: a close the book cannot cover yet, or an undeclared
/// sell that would open a short. A date-only feed does not say which came
/// first, and a close never precedes its opening. An opening never waits;
/// neither does an undeclared buy with nothing to cover, which opens a long.
fn must_wait(effect: Effect, quantity: i64, available: i64) -> bool {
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
enum Pass {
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
type Row<'t> = std::borrow::Cow<'t, Trade>;

/// A provider's trades in replay order, a day at a time: by capture, then
/// by date; within a day by execution time when every row of the day has
/// one, else in the caller's order. A row the replay [`Schedule::defer`]s
/// comes back once, after the rest of its day.
struct Schedule<'t> {
    rows: Vec<(Span, &'t Trade)>,
    /// The next row of the current day's first pass.
    next: usize,
    /// One past the current day's last row.
    day_end: usize,
    deferred: VecDeque<(Span, Row<'t>)>,
    /// A share leg an event handed on, replayed before anything else.
    handed: Option<(Span, Row<'t>, Option<usize>)>,
}

impl<'t> Schedule<'t> {
    fn new(mut rows: Vec<(Span, &'t Trade)>) -> Self {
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
    fn first(&self) -> Option<(Span, &'t Trade)> {
        self.rows.first().copied()
    }

    /// The next row, and which visit it is.
    fn next(&mut self) -> Option<(Span, Row<'t>, Pass)> {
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

    fn defer(&mut self, span: Span, row: Row<'t>) {
        self.deferred.push_back((span, row));
    }

    /// Replay `leg` next, as the share leg of the event at index `at`
    /// (`None` for an event already deferred past its day's rows).
    fn hand_on(&mut self, span: Span, leg: Trade, at: Option<usize>) {
        self.handed = Some((span, Row::Owned(leg), at));
    }

    /// Whether a row after `at` on its day could open a lot of `symbol` in
    /// `direction`: a replayable buy opens a long, a sell a short, unless it
    /// declares itself a close (an expiration always does). An exercise or
    /// assignment's share leg counts too: it trades the shares like an
    /// undeclared order.
    fn supplied_later(&self, at: usize, symbol: &str, direction: i8) -> bool {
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
fn held_symbols(lots: &BTreeMap<String, VecDeque<Lot>>) -> BTreeSet<String> {
    lots.iter()
        .filter(|(_, queue)| !queue.is_empty())
        .map(|(symbol, _)| symbol.clone())
        .collect()
}

/// The open lots at the end of the year, split where a wash deferral
/// covers only some of a lot's shares, so each entry has one basis and one
/// holding period. A lot's remaining cash splits over its entries by
/// quantity, the last taking the remainder, so the entries sum exactly.
fn open_lots(ends: &[LotEnd], claims: &[OpenClaim]) -> Vec<OpenLot> {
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
struct SkipCounts {
    /// Non-TRADE transactions (dividends/interest/transfers).
    non_trade: usize,
    /// TRADE rows missing a field the pairing needs.
    malformed: usize,
    /// Captured payloads under a schema this build cannot read.
    unreadable: usize,
    /// Order rows that carried no state at all.
    unknown_state: usize,
    /// Per provider, its multi-leg option orders apportioned by rule
    /// ([`leg_estimate_line`]).
    leg_estimates: Vec<String>,
    /// Per provider, its executed rows with no symbol and their cash.
    unidentified: Vec<String>,
    /// Wash-log events dropped for unparseable dates.
    undated_wash: wash::Undated,
    /// The purchases kept off the taxable books that sit inside a loss's
    /// window and that the wash pass did not apply, by why
    /// ([`unstated_buys`]).
    unstated_buys: BTreeMap<Unapplied, Vec<String>>,
}

/// The scope sentence's account of the lot history: which years each
/// provider's lots come from.
fn history_scope(history: &[ProviderHistory], labels: &BTreeMap<String, String>) -> String {
    if history.iter().all(|h| h.gap.is_none()) {
        return "lots come from this year's capture only (no earlier year was read), so a \
                lot opened before it cannot be matched or recognized as long-term"
            .into();
    }
    let per: Vec<String> = history
        .iter()
        .map(|h| {
            let lots = match (h.from_year, h.gap) {
                (Some(from), _) => format!("{} lots from {from}", shown(labels, &h.provider)),
                (None, Some(gap)) => {
                    format!(
                        "{} lots from this year (no {} capture)",
                        shown(labels, &h.provider),
                        gap.year
                    )
                }
                (None, None) => format!("{} lots from this year", shown(labels, &h.provider)),
            };
            let next = match h.next_year {
                Some(NextYear::Read) => "next year's capture read",
                Some(NextYear::Missing) => "no next-year capture",
                Some(NextYear::Unreadable) => "next year's capture UNREADABLE",
                None => "next year not read",
            };
            format!("{lots}, {next}")
        })
        .collect();
    format!(
        "lots opened in earlier years come from those years' captures, and a replacement \
         bought in the first 30 days of the next year from its capture where one was read \
         ({})",
        per.join("; ")
    )
}

/// The `realized_section_1256` statement: each instrument with its rows and
/// net, the 60/40 split the figure carries, the § 1091 exemption, and what
/// stays unmodeled (a carried lot's prior-year mark, the year-end mark of
/// the lots still open).
fn section_1256_statement(s: &Section1256, labels: &BTreeMap<String, String>) -> String {
    let listed: Vec<String> = s
        .instruments
        .iter()
        .map(|i| {
            let mut rows = format!("{} trade row(s)", i.trade_rows);
            if i.non_trade_rows > 0 {
                rows.push_str(&format!(", {} expiry/assignment row(s)", i.non_trade_rows));
            }
            let closed = if i.pairs > 0 {
                format!("; net {} on {} closed slice(s)", i.pl.money(), i.pairs)
            } else {
                String::new()
            };
            format!(
                "{} ({}, {}: {rows}{closed})",
                i.root,
                i.kind.label(),
                shown(labels, &i.provider)
            )
        })
        .collect();
    let mut text = format!(
        "§ 1256 contracts (Form 6781) in the captured trades: {}. Their net {} on the \
         year's closes is split 60% long-term ({}) / 40% short-term ({}) whatever the \
         holding period (IRC § 1256(a)(3); Form 6781 lines 7–9, Schedule D lines 11 and \
         4), and the realized figure carries it that way. § 1091 does not apply to them \
         (§ 1256(f)(5), with § 1256(c)(1) for closes during the year), so they are \
         outside the wash-sale scan",
        listed.join("; "),
        s.matched_pl.money(),
        s.long_term.money(),
        s.short_term.money(),
    );
    if s.carried_pairs > 0 {
        text.push_str(&format!(
            ". {} closed slice(s) ({} net) close a lot opened before the year: the prior \
             year marked it to market and § 1256(a)(2) adjusts this year's gain by that \
             mark, which the captures do not hold, so their P/L runs from the original cost",
            s.carried_pairs,
            s.carried_pl.money(),
        ));
    }
    if s.open_lots > 0 {
        text.push_str(&format!(
            ". {} § 1256 lot(s) are open at capture end, carried as untaxed basis ({}): \
             § 1256(a)(1) marks them to market at the year's last business day, which \
             needs a price for that day the captures do not hold, so that mark is NOT \
             modeled",
            s.open_lots,
            s.open_basis.money(),
        ));
    }
    text.push_str(
        ". Reconcile against the broker's 1099-B section 1256 boxes (8–11) and Form 6781",
    );
    text
}

/// A book's label as a warning names it (`books` id → label, else
/// [`crate::accounts::fallback_label`]).
fn shown(labels: &BTreeMap<String, String>, book: &str) -> String {
    labels
        .get(book)
        .cloned()
        .unwrap_or_else(|| crate::accounts::fallback_label(book))
}

/// A book's own label, before the year's labels are collected.
fn book_name(source: &ProviderTrades) -> String {
    source
        .label
        .clone()
        .unwrap_or_else(|| crate::accounts::fallback_label(&source.provider))
}

/// One provider's rule-apportioned multi-leg orders for the estimate
/// warning: the counts and premium per cause, then the adapter's own note
/// on its rule and remedy. `None` when it estimated none.
fn leg_estimate_line(source: &ProviderTrades) -> Option<String> {
    if source.leg_estimates.is_empty() {
        return None;
    }
    let orders: usize = source.leg_estimates.values().map(|t| t.orders).sum();
    let premium: Amount = source.leg_estimates.values().map(|t| t.premium).sum();
    let causes: Vec<String> = source
        .leg_estimates
        .iter()
        .map(|(cause, t)| format!("{}: {}", cause.label(), t.orders))
        .collect();
    let mut line = format!(
        "{}: {orders} order(s), {} of net premium ({})",
        book_name(source),
        premium.money(),
        causes.join(", ")
    );
    if let Some(note) = &source.leg_estimate_note {
        line.push_str(&format!(" — {note}"));
    }
    Some(line)
}

/// How many symbols a phantom warning names before "and N more".
const PHANTOM_SYMBOLS_NAMED: usize = 8;

/// The phantom lots' warnings: `realized_phantom_lots` for the lots that
/// leave a question (named per book, then by symbol, largest basis first,
/// then what each class means, what the captures could not show, and what
/// to do), and `realized_phantom_lots_expired`, information only, for the
/// options that expired before the year.
fn phantom_warnings(out: &RealizedYtd) -> Vec<(&'static str, String)> {
    let mut warnings = Vec::new();
    let year = out
        .history
        .iter()
        .find_map(|h| h.year)
        .map_or_else(|| "the year".to_string(), |y| y.to_string());
    let (asking, expired): (Vec<&PhantomLot>, Vec<&PhantomLot>) =
        out.phantom_lots.iter().partition(|l| l.class.asks());
    if !asking.is_empty() {
        let books = phantom_books(out, &asking, true);
        let mut text = format!(
            "lots carried in from earlier years' captures exceed what the positions capture \
             allows (held on its day, less the year's trades before it): {}. By symbol, \
             largest basis first: {}.",
            books.join("; "),
            phantom_symbols(out, &asking),
        );
        let class = |c: PhantomClass, short: bool| {
            PhantomSum::of(
                asking
                    .iter()
                    .copied()
                    .filter(|l| l.class == c && l.short == short),
            )
        };
        let long = class(PhantomClass::Unrecorded, false);
        if long.lots > 0 {
            text.push_str(&format!(
                " {} long lot(s) in {} symbol(s), {} of cost, are shares the replay still held \
                 that left by a route the order feed does not record: a transfer out, a \
                 corporate action, or an exercise or assignment that delivered them (shares \
                 called away).",
                long.lots,
                long.symbols,
                long.long_basis.money(),
            ));
        }
        let short = class(PhantomClass::Unrecorded, true);
        if short.lots > 0 {
            text.push_str(&format!(
                " {} short lot(s) in {} symbol(s), {} of proceeds, are sales the replay booked \
                 as opening a short, because the shares they sold arrived by such a route (a \
                 transfer in, a corporate action, a stock reward, an exercise or assignment \
                 that delivered them) or before the lot history starts: unless the account \
                 really sold short, each sale's gain or loss belonged to its own year's return, \
                 on a basis the captures never saw.",
                short.lots,
                short.symbols,
                (-short.short_basis).money(),
            ));
        }
        let in_year: Vec<&PhantomLot> = asking
            .iter()
            .copied()
            .filter(|l| l.class == PhantomClass::ExpiresInYear)
            .collect();
        if !in_year.is_empty() {
            let s = PhantomSum::of(in_year.iter().copied());
            let premium: Amount = in_year.iter().map(|l| -l.basis).sum();
            text.push_str(&format!(
                " {} option lot(s) in {} contract(s) expire during {year} with no expiration, \
                 exercise or assignment row before the positions capture: each expired or was \
                 exercised or assigned, and if that happened in {year} its premium is realized \
                 on this year's return, so these CAN change the figure (under the \
                 worthless-expiry reading they would realize {}).",
                s.lots,
                s.symbols,
                premium.money(),
            ));
        }
        let routes = expired_routes(&asking, &expired);
        if !routes.is_empty() {
            text.push_str(&format!(
                " The same book holds option contracts that expired before {year} with no \
                 event row (`realized_phantom_lots_expired`) on {} of these symbol(s): {}. An \
                 exercise or assignment at expiry moves {SHARES_PER_CONTRACT} shares a \
                 contract, so those contracts are the likeliest route.",
                routes.len(),
                routes.join(", "),
            ));
        }
        text.push_str(
            " The excess was closed oldest-first at the year boundary as an UNKNOWN \
             DISPOSITION: no realized gain or loss, not matched against this year's sales, not \
             a wash replacement, and its basis is in no figure (`phantom_lots` lists every \
             lot).",
        );
        let gaps = feed_gap_lines(out, &asking);
        if gaps.is_empty() {
            text.push_str(
                " Every capture these lots span carries all of its provider's feeds, and the \
                 replay applies each option event and transfer row in them, so no captured row \
                 records these dispositions. Find each one in the broker's records and its \
                 1099-B",
            );
        } else {
            text.push_str(&format!(
                " The captures cannot rule a recorded route out yet: {}. Re-pull those years \
                 first — the replay applies every row a re-pull adds, and each lot such a row \
                 explains stops being phantom — then find the rest in the broker's records and \
                 its 1099-B",
                gaps.join("; "),
            ));
        }
        warnings.push(("realized_phantom_lots", text));
    }
    if !expired.is_empty() {
        let s = PhantomSum::of(expired.iter().copied());
        let mut text = format!(
            "{} option lot(s) in {} contract(s) carried in from earlier years' captures expired \
             before {year} with no closing, expiration, exercise or assignment row: {}. By \
             contract, largest premium first: {}. Each left by expiry, or by an exercise or \
             assignment at it, in an earlier year, whose return its premium belonged to: no \
             figure of {year} moves, and they are listed in `phantom_lots` (class \
             `expired_before_year`) but left as they were.",
            s.lots,
            s.symbols,
            phantom_books(out, &expired, false).join("; "),
            phantom_symbols(out, &expired),
        );
        let gaps = feed_gap_lines(out, &expired);
        if !gaps.is_empty() {
            text.push_str(&format!(
                " A re-pull would date each one's expiry, exercise or assignment: {}",
                gaps.join("; "),
            ));
        }
        warnings.push(("realized_phantom_lots_expired", text));
    }
    warnings
}

/// One line per book holding any of `lots`: its lot, symbol and quantity
/// counts, the long cost and short proceeds apart, the positions capture
/// it was checked against (`checked`), and its adapter's caveat.
fn phantom_books(out: &RealizedYtd, lots: &[&PhantomLot], checked: bool) -> Vec<String> {
    out.history
        .iter()
        .filter_map(|h| {
            let s = PhantomSum::of(lots.iter().copied().filter(|l| l.provider == h.provider));
            if s.lots == 0 {
                return None;
            }
            let mut line = format!(
                "{}: {} lot(s) in {} symbol(s), {} share(s) or contract(s), {}",
                shown(&out.labels, &h.provider),
                s.lots,
                s.symbols,
                fmt_qty(s.quantity),
                basis_phrase(&s),
            );
            if checked {
                line.push_str(&format!(
                    " (positions capture of {})",
                    h.holdings_as_of.as_deref().unwrap_or("?")
                ));
                if let Some(c) = &h.caveat {
                    line.push_str(&format!(" — {c}"));
                }
            }
            Some(line)
        })
        .collect()
}

/// "$X of cost on long lots and $Y of proceeds on short lots", each part
/// only when there are such lots.
fn basis_phrase(s: &PhantomSum) -> String {
    let mut parts = Vec::new();
    if !s.long_basis.is_zero() || s.short_basis.is_zero() {
        parts.push(format!("{} of cost on long lots", s.long_basis.money()));
    }
    if !s.short_basis.is_zero() {
        parts.push(format!(
            "{} of proceeds on short lots",
            (-s.short_basis).money()
        ));
    }
    parts.join(" and ")
}

/// The lots grouped by symbol, largest basis first, the first
/// [`PHANTOM_SYMBOLS_NAMED`] named and the rest counted. A symbol held in
/// more than one book names them.
fn phantom_symbols(out: &RealizedYtd, lots: &[&PhantomLot]) -> String {
    let groups = phantom_groups(lots.iter().copied());
    let many_books = groups
        .iter()
        .flat_map(|g| &g.books)
        .collect::<BTreeSet<_>>()
        .len()
        > 1;
    let mut named: Vec<String> = groups
        .iter()
        .take(PHANTOM_SYMBOLS_NAMED)
        .map(|g| {
            let (side, kind) = if g.short {
                ("short", "proceeds")
            } else {
                ("long", "cost")
            };
            let mut line = format!(
                "{}: {} {side}, {} of {kind}, {} lot(s) opened {}",
                g.symbol,
                fmt_qty(g.quantity),
                g.basis.abs().money(),
                g.lots,
                g.opened_from,
            );
            if g.opened_to != g.opened_from {
                line.push_str(&format!(" to {}", g.opened_to));
            }
            if many_books {
                let labels: Vec<String> = g.books.iter().map(|b| shown(&out.labels, b)).collect();
                line.push_str(&format!(", in {}", labels.join(" and ")));
            }
            line
        })
        .collect();
    if groups.len() > PHANTOM_SYMBOLS_NAMED {
        named.push(format!(
            "and {} more (`phantom_lots.by_symbol`)",
            groups.len() - PHANTOM_SYMBOLS_NAMED
        ));
    }
    named.join("; ")
}

/// The asking lots' symbols on which the same book also holds an option
/// that expired before the year: an assignment or exercise at that expiry
/// would have moved the shares. Sorted, each once.
fn expired_routes(asking: &[&PhantomLot], expired: &[&PhantomLot]) -> Vec<String> {
    let roots: BTreeSet<(&str, String)> = expired
        .iter()
        .map(|l| (l.provider.as_str(), root_of(&l.symbol)))
        .collect();
    asking
        .iter()
        .filter(|l| l.expires.is_none() && roots.contains(&(l.provider.as_str(), l.symbol.clone())))
        .map(|l| l.symbol.clone())
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect()
}

/// Per provider, the years `lots` could have left in whose capture
/// predates a feed, grouped by the feeds missing, with the re-pull that
/// fills them. The captures are the provider's, whichever of its books a
/// lot is in.
fn feed_gap_lines(out: &RealizedYtd, lots: &[&PhantomLot]) -> Vec<String> {
    // Provider → the years its lots span that miss a feed.
    let mut years: BTreeMap<&str, BTreeSet<u16>> = BTreeMap::new();
    for l in lots {
        years
            .entry(crate::accounts::split(&l.provider).0)
            .or_default()
            .extend(l.feed_gap_years.iter().copied());
    }
    let mut lines = Vec::new();
    for (provider, years) in years.iter().filter(|(_, y)| !y.is_empty()) {
        // Every book of a provider carries the same gaps; read the first.
        let Some(h) = out
            .history
            .iter()
            .find(|h| crate::accounts::split(&h.provider).0 == *provider)
        else {
            continue;
        };
        // Feeds → the years missing exactly them.
        let mut by_feeds: BTreeMap<&[String], Vec<u16>> = BTreeMap::new();
        for gap in h.feed_gaps.iter().filter(|g| years.contains(&g.year)) {
            by_feeds.entry(&gap.feeds).or_default().push(gap.year);
        }
        for (feeds, years) in by_feeds {
            lines.push(format!(
                "the `{provider}` trades capture(s) of {} predate its {} feed(s), so rows only \
                 those feeds record are not in the replay (`tax pull --year <year> --only \
                 trades --provider {provider} --force` re-pulls a year with every feed)",
                year_runs(&years),
                feeds.join(" and "),
            ));
        }
    }
    lines
}

/// Sorted years as runs: "2019–2021, 2023".
fn year_runs(years: &[u16]) -> String {
    let mut runs: Vec<(u16, u16)> = Vec::new();
    for &y in years {
        match runs.last_mut() {
            Some((_, end)) if *end + 1 == y => *end = y,
            _ => runs.push((y, y)),
        }
    }
    runs.iter()
        .map(|&(a, b)| {
            if a == b {
                a.to_string()
            } else {
                format!("{a}–{b}")
            }
        })
        .collect::<Vec<_>>()
        .join(", ")
}

fn push_warnings(out: &mut RealizedYtd, skips: &SkipCounts, caveats: &[String]) {
    let SkipCounts {
        non_trade,
        malformed,
        unreadable,
        unknown_state,
        ref leg_estimates,
        ref unidentified,
        undated_wash,
        ref unstated_buys,
    } = *skips;
    // Carried lots gone by the year start, by class.
    let phantom = phantom_warnings(out);
    let mut push = |code: &str, message: String| {
        out.warnings.push(Warning {
            code: code.into(),
            message,
        });
    };
    let wash = &out.wash_sales;
    let mut wash_msg = format!(
        "§ 1091 wash sales ARE detected ({} identity): {} of losses disallowed across \
         {} sale(s), of which {} deferred into still-open replacement shares RAISED \
         the short-term figure (a replacement closed within the year nets out inside \
         the same figure) and {} was a chained cascade (a loss deferred from an \
         earlier wash that washed again). Each sold lot is tested on its own, \
         replacement shares are matched in purchase order and used once, and a \
         deferral rides the specific replacement shares still held after the sale \
         (the earliest first). Matched ACROSS every captured brokerage and account, \
         which each broker's own 1099-B will miss.",
        wash.identity.label(),
        wash.disallowed_total.money(),
        wash.pairs_affected,
        wash.deferred_into_open_basis.money(),
        wash.chained_disallowed.money(),
    );
    if wash.identity == WashIdentity::Exact {
        wash_msg.push_str(&format!(
            " Identity is the same instrument — an equity replaces its ticker, an \
             option only the exact contract — plus a call bought on stock sold at a loss \
             ({SHARES_PER_CONTRACT} shares a contract, Pub 550), DELIBERATELY NARROWER \
             than the IRS could assert. Under the broader reading (any strike or expiry \
             of the same root and type; a call sold at a loss replaced by the stock) {} \
             would be disallowed across {} sale(s), {} of it deferred into open shares. \
             Where substantially identical ends is unsettled; the broader totals are not \
             a ceiling, because a different replacement match changes which later sales \
             chain.",
            wash.broad.disallowed_total.money(),
            wash.broad.pairs_affected,
            wash.broad.deferred_into_open_basis.money(),
        ));
    } else {
        wash_msg.push_str(&format!(
            " The figure uses the BROADER reading (any strike or expiry of the same root \
             and type; a stock and its long calls replace each other at \
             {SHARES_PER_CONTRACT} shares a contract), the stricter reading of a line \
             that is unsettled."
        ));
    }
    if !wash.deferred_into_next_year.is_zero() || !wash.carried_in.is_zero() {
        wash_msg.push_str(&format!(
            " Across the year boundary: {} of this year's disallowed loss moved into shares \
             bought in the first 30 days of the next year (it raises this year's figure and \
             those shares' basis), and {} disallowed in an earlier year raised the basis of \
             shares sold this year, carrying the washed shares' holding period with it \
             (§ 1223(3)).",
            wash.deferred_into_next_year.money(),
            wash.carried_in.money(),
        ));
    }
    if !out.sheltered_rows.is_empty() || !wash.disallowed_by_retirement.is_zero() {
        wash_msg.push_str(&format!(
            " Purchases in a return taxpayer's own captured retirement accounts, an \
             inherited IRA among them, replace a loss too (Rev. Rul. 2008-5): {} of the \
             disallowed loss washed against one and is lost for good, \
             since the account's basis takes none of it, so it RAISED the figure and rides \
             no replacement's basis or holding period.",
            wash.disallowed_by_retirement.money(),
        ));
        if !out.sheltered_rows.is_empty() {
            let kinds: Vec<String> = out
                .sheltered_rows
                .iter()
                .map(|(kind, n)| format!("{kind}: {n}"))
                .collect();
            wash_msg.push_str(&format!(
                " Those accounts' own rows ({}) realize nothing on the return and stay out of \
                 the figure; their holdings are in the positions view.",
                kinds.join(", ")
            ));
        }
    }
    wash_msg.push_str(
        " The spouse's unlinked accounts ALSO count toward § 1091 but cannot be \
         scanned — the hand-entered unlinked_short_term_gains folds in UN-adjusted — \
         and a wash across the year boundary is seen only where the adjacent year's \
         capture exists.",
    );
    if undated_wash.year > 0 {
        wash_msg.push_str(&format!(
            " {} trade event(s) carried unparseable dates and were EXCLUDED \
             from the wash scan — a loss among them goes un-checked, and such an open \
             supplies no replacement capacity.",
            undated_wash.year
        ));
    }
    if undated_wash.adjacent > 0 {
        wash_msg.push_str(&format!(
            " {} trade event(s) in the earlier or next years' captures carried \
             unparseable dates and were left out of the scan: a deferral they would \
             carry into this year, or a replacement they would supply, is not seen.",
            undated_wash.adjacent
        ));
    }
    wash_msg.push_str(" Reconcile against the brokers' 1099-Bs");
    push("realized_wash_sales", wash_msg);
    push(
        "realized_scope",
        format!(
            "realized gains are computed only from the captured trades of: {} — other \
             brokerages are not included; a matched pair is long-term when held more than \
             a year (§ 1222), counting a wash replacement's tacked holding period \
             (§ 1223(3)); {}; within a day trades follow \
             the execution time where the feed has one, else capture order, with a close \
             placed after the same-day opening it closes; a provider that declares no \
             open/close effect has it inferred from the running position; {}",
            out.providers
                .iter()
                .map(|b| shown(&out.labels, b))
                .collect::<Vec<_>>()
                .join(", "),
            history_scope(&out.history, &out.labels),
            if out.section_1256.instruments.is_empty() {
                "no § 1256 contract (broad-based index option such as SPX/XSP/NDX/RUT/VIX, \
                 futures contract, or futures option) appears in these captures"
            } else {
                "§ 1256 contracts DO appear in these captures (see realized_section_1256)"
            }
        ),
    );
    if !out.section_1256.instruments.is_empty() {
        push(
            "realized_section_1256",
            section_1256_statement(&out.section_1256, &out.labels),
        );
    }
    if out.unmatched_closes > 0 {
        push(
            "realized_unmatched_closes",
            format!(
                "{} closing trade(s) had no matched opening in the captures read (the \
                 position predates them) — their P/L is NOT computable and {} of closing \
                 cash flow is EXCLUDED from the figure",
                out.unmatched_closes,
                out.excluded_cash_flow.money()
            ),
        );
    }
    // Which capture would supply those lots, per provider: the latest year
    // the history could not read. Named only where a close went unmatched —
    // a provider whose first year this is has nothing to find.
    let missing: Vec<String> = out
        .history
        .iter()
        .filter(|h| h.unmatched_closes > 0)
        .filter_map(|h| {
            let gap = h.gap?;
            let provider = crate::accounts::split(&h.provider).0;
            Some(format!(
                "{}: {} unmatched close(s); trades/{}/{}.json is {} — run `tax pull --year {} \
                 --only trades --provider {} --force` (no scenario needed for that year; or \
                 repair the file) and their lots, basis and holding period come from it",
                shown(&out.labels, &h.provider),
                h.unmatched_closes,
                gap.year,
                provider,
                if gap.unreadable {
                    "unreadable"
                } else {
                    "missing"
                },
                gap.year,
                provider,
            ))
        })
        .collect();
    if !missing.is_empty() {
        push(
            "realized_missing_history",
            format!(
                "the lot history stops at a missing prior-year capture, so closes of lots \
                 opened before it stay unmatched: {}",
                missing.join("; ")
            ),
        );
    }
    for (code, message) in phantom {
        push(code, message);
    }
    let unverified: Vec<String> = out
        .history
        .iter()
        .filter_map(|h| {
            let u = h.unverified.as_ref()?;
            let reasons: Vec<String> = u.reasons.iter().map(ToString::to_string).collect();
            Some(format!(
                "{}: {} carried symbol(s) — {}",
                shown(&out.labels, &h.provider),
                u.symbols,
                reasons.join("; ")
            ))
        })
        .collect();
    if !unverified.is_empty() {
        push(
            "realized_carried_lots_unverified",
            format!(
                "lots carried in from earlier years' captures could not be checked against \
                 holdings, so they are used as they are: {}. Shares that left the account \
                 by a route the order feed does not record (an option exercise or \
                 assignment, a transfer out) would still read as open and match this \
                 year's sales; a positions capture (`tax pull`) lets the next run check them",
                unverified.join("; ")
            ),
        );
    }
    // The year-end self-check, per provider. Generic wording: the
    // instruments are the data's.
    let unflat: Vec<String> = out
        .history
        .iter()
        .filter(|h| h.flat_with_open_lots > 0)
        .map(|h| {
            format!(
                "{}: {}",
                shown(&out.labels, &h.provider),
                h.flat_with_open_lots
            )
        })
        .collect();
    if !unflat.is_empty() {
        push(
            "realized_flat_open_lots",
            format!(
                "instrument(s) whose trades this year net to zero, with no lot carried in \
                 from an earlier year, still hold open lots at the year end ({}). A flat \
                 position holds no lot, so a close was paired with the wrong opening — most \
                 likely a same-day order the date-only feed leaves ambiguous — or the \
                 position predates the captures; the basis split between their sales, and \
                 any wash sale among them, may be wrong. Reconcile those positions against \
                 the broker's 1099-B",
                unflat.join("; ")
            ),
        );
    }
    // A torn next-year capture hides a December loss's January replacement:
    // named, like a torn earlier one, never silently read as "no buys".
    let torn_next: Vec<String> = out
        .history
        .iter()
        .filter(|h| h.next_year == Some(NextYear::Unreadable))
        .map(|h| match h.year {
            Some(y) => format!(
                "trades/{}/{}.json",
                u32::from(y) + 1,
                crate::accounts::split(&h.provider).0
            ),
            None => shown(&out.labels, &h.provider),
        })
        .collect();
    if !torn_next.is_empty() {
        push(
            "realized_next_year_unreadable",
            format!(
                "the next year's trades capture is unreadable ({}) — a loss sold in the \
                 last 30 days of the year and replaced in January is not seen as a wash \
                 (IRC § 1091(a)), so the figure may carry a loss that is disallowed; \
                 re-run `tax pull` for the next year or repair the file",
                torn_next.join(", ")
            ),
        );
    }
    if out.sign_violations > 0 {
        push(
            "realized_sign_violations",
            format!(
                "{} trade row(s) failed the sign-convention check (quantity and net_amount \
                 must have opposite signs; quantity must be non-zero) and were EXCLUDED \
                 rather than mis-signed — inspect the capture file",
                out.sign_violations
            ),
        );
    }
    if out.skipped_invalid > 0 {
        push(
            "realized_invalid_rows",
            format!(
                "{} trade row(s) with a non-VALID status were skipped",
                out.skipped_invalid
            ),
        );
    }
    if non_trade > 0 {
        push(
            "realized_non_trade_rows",
            format!(
                "{non_trade} non-TRADE transaction(s) (dividends/interest/transfers) are not \
                 part of realized P/L — dividend and interest income enter the scenario \
                 through their own figures"
            ),
        );
    }
    if malformed > 0 {
        push(
            "realized_malformed_rows",
            format!(
                "{malformed} TRADE row(s) were missing a field the pairing needs (symbol, \
                 quantity, net_amount, or a recognized position_effect) and were skipped"
            ),
        );
    }
    if unreadable > 0 {
        push(
            "realized_unreadable_capture",
            format!(
                "{unreadable} captured source payload(s) are stored under a schema this \
                 engine cannot read — their trades are entirely ABSENT from the realized \
                 figure (a newer capture shape, or a provider this build has no lift for); \
                 upgrade `tax` or inspect the capture file"
            ),
        );
    }
    if unknown_state > 0 {
        push(
            "realized_unknown_state",
            format!(
                "{unknown_state} order row(s) carried NO state — unknown is not \
                 \"not filled\" (the provider contract), so they were skipped and are \
                 named here rather than silently dropped; inspect the capture file"
            ),
        );
    }
    if !unidentified.is_empty() {
        push(
            "realized_unidentified_rows",
            format!(
                "executed trade rows carried no symbol, so the pairing cannot tell which \
                 position they trade and left them out of the realized figure: {}. Their \
                 cash is in neither figure of the cash check; a sale among them leaves its \
                 lot open, and a purchase leaves a later sale unmatched. A current provider \
                 CLI resolves each order's instrument: re-run `tax pull --only trades \
                 --refresh-trades`. A row that still carries none names its \
                 `instrument_id` in the capture, to look up in the broker's records",
                unidentified.join("; "),
            ),
        );
    }
    if !out.unresolved_options.is_zero() || out.unresolved_option_lots > 0 {
        push(
            "realized_unresolved_options",
            format!(
                "{} option position(s) with {} of net premium cash CANNOT be resolved and \
                 are EXCLUDED from short_term: option lots past expiration with no closing \
                 order and no expiration, exercise or assignment event visible — without \
                 one, a worthless expiry \
                 (full-premium gain on a short, full-premium loss on a long) cannot be \
                 told apart from an assignment or exercise, which changes the P/L. The \
                 figure shown is the would-be P/L under the worthless-expiry reading; \
                 reconcile against the broker's own records{}",
                out.unresolved_option_lots,
                out.unresolved_options.money(),
                if caveats.is_empty() {
                    String::new()
                } else {
                    format!(" ({})", caveats.join("; "))
                }
            ),
        );
    }
    if !leg_estimates.is_empty() {
        push(
            "realized_option_legs_estimated",
            format!(
                "multi-leg option orders (spreads or rolls) whose legs could not be priced \
                 by their own fills had their net premium apportioned between the legs by \
                 the provider adapter's rule: {}. Each leg still opens or closes its own \
                 contract, and over the legs' lives the orders realize exactly their \
                 premium; the split between the legs, and so the year and the wash test \
                 each lands in, is ESTIMATED",
                leg_estimates.join("; "),
            ),
        );
    }
    let firing: Vec<(String, CashCheck)> = out
        .history
        .iter()
        .filter_map(|h| {
            Some((
                shown(&out.labels, &h.provider),
                h.cash_check.filter(CashCheck::fires)?,
            ))
        })
        .collect();
    if !firing.is_empty() {
        let off: Vec<String> = firing
            .iter()
            .map(|(provider, check)| cash_check_line(provider, check))
            .collect();
        // Every firing account flat at both ends keeps the flat account's
        // wording; any other states the general identity.
        let identity = if firing.iter().all(|(_, c)| c.flat) {
            format!(
                "an account that held no lot entering the year and holds none now has \
                 realized exactly the cash its trades moved, but the realized P/L (before \
                 § 1091 adjustments) differs from the net trading cash by more than {}",
                CashCheck::TOLERANCE.money(),
            )
        } else {
            format!(
                "an account's realized P/L (before § 1091 adjustments) equals its net \
                 trading cash, less the basis of the lots it carried into the year and \
                 closed, plus the cash in the lots it opened and still holds, but the \
                 realized P/L differs from that expected figure by more than {}",
                CashCheck::TOLERANCE.money(),
            )
        };
        push(
            "realized_cash_check",
            format!(
                "{identity} — {}. The difference is cash the pairing did not realize: \
                 unresolved option positions, closes with no lot, rows excluded by a \
                 check, or trades the capture does not hold. Rows the reader could not \
                 lift are in neither figure. Reconcile against the broker's records and \
                 its 1099-B",
                off.join("; "),
            ),
        );
    }
    transfer::push_warnings(out);
    push_account_warnings(out, unstated_buys);
}

/// The rows left out because of their account: the purchases kept off the
/// taxable books that the wash pass did not apply (`unstated_buys`), the
/// unstamped rows, and the rows registered to someone other than the
/// household. A return taxpayer's own retirement account's purchases are
/// applied, and the wash warning names those accounts' rows.
fn push_account_warnings(out: &mut RealizedYtd, unstated_buys: &BTreeMap<Unapplied, Vec<String>>) {
    let kinds = |rows: &BTreeMap<String, usize>| {
        rows.iter()
            .map(|(kind, n)| format!("{kind}: {n}"))
            .collect::<Vec<_>>()
            .join(", ")
    };
    let other = kinds(&out.other_registration_rows);
    let unstamped = kinds(&out.unstamped_rows);
    if !unstated_buys.is_empty() {
        let mut message = "purchases the wash pass does not apply sit within 30 days of a loss \
                           sale this year, so the figure keeps those losses."
            .to_string();
        for (why, lines) in unstated_buys {
            let buys = lines.join("; ");
            message.push_str(&match why {
                Unapplied::Unstamped => format!(
                    " In accounts whose tax status the feed does not state: {buys}. Such a \
                     purchase washes the loss if the account is a return taxpayer's own \
                     retirement account (lost for good, Rev. Rul. 2008-5) or the household's \
                     taxable one, and the feed does not say which. Update the provider CLI so \
                     each row carries `registration` and `is_retirement`, then re-run `tax pull`."
                ),
                Unapplied::NotHousehold => format!(
                    " In retirement accounts that are someone else's (a minor's or custodial \
                     IRA, or one a trust or an estate inherited): {buys}. Such a purchase is its \
                     owner's acquisition, not a return taxpayer's: § 1091 reaches a spouse's \
                     purchase (Pub 550) but is not extended to a child's, so the loss stands."
                ),
                Unapplied::Unplaced => format!(
                    " In retirement accounts whose registration tax-cli does not place: {buys}. \
                     If the account is a return taxpayer's own, the purchase washes the loss \
                     for good (Rev. Rul. 2008-5); tax-cli's map of the provider's registrations \
                     (src-tauri/src/stamps.rs) needs the registration before the pass can \
                     apply it."
                ),
            });
        }
        // Like every warning, no closing full stop.
        message.pop();
        out.warnings.push(Warning {
            code: "realized_sheltered_accounts".into(),
            message,
        });
    }
    if !unstamped.is_empty() {
        out.warnings.push(Warning {
            code: "realized_unstamped_accounts".into(),
            message: format!(
                "rows whose account-tax stamp is incomplete are left out of realized gains \
                 ({unstamped}): the provider CLI does not say whether the account is a \
                 retirement account or whose it is, so their sales could be this return's or \
                 none of it, and the wash pass does not apply their purchases. Update the \
                 provider CLI so each row carries `registration` and `is_retirement`, then \
                 re-run `tax pull`"
            ),
        });
    }
    let education = kinds(&out.education_rows);
    if !education.is_empty() {
        out.warnings.push(Warning {
            code: "realized_education_accounts".into(),
            message: format!(
                "rows from 529 education accounts are left out of realized gains and the wash \
                 pass ({education}): a qualified tuition program's trades realize nothing on \
                 the owner's return (§ 529(c)(1)), and its purchases are no acquisition of the \
                 underlying fund by the owner, who holds an interest in the state's trust, so \
                 they replace no taxable loss (§ 1091; tax-cli's call, docs/estimation.md \
                 \"529 plans\"). A withdrawal is a Form 1099-Q event"
            ),
        });
    }
    if !other.is_empty() {
        out.warnings.push(Warning {
            code: "realized_other_registration_accounts".into(),
            message: format!(
                "rows from accounts not registered to the household are left out of realized \
                 gains ({other}): whose return they land on is a decision, not a reading"
            ),
        });
    }
}

/// One provider's clause of the cash-check warning. A flat account names
/// realized against net trading cash; any other names each term of the
/// expected figure and the cash the book could not resolve.
fn cash_check_line(provider: &str, check: &CashCheck) -> String {
    if check.flat {
        return format!(
            "{provider}: realized {} against net trading cash {}, a difference of {}, with {} \
             unresolved option position(s) and {} unmatched close(s)",
            check.realized.money(),
            check.net_cash.money(),
            check.difference().money(),
            check.unresolved_lots,
            check.unmatched_closes,
        );
    }
    format!(
        "{provider}: realized {} against an expected {} (net trading cash {}, less the basis \
         of carried-in lots the year closed {}, plus the cash in lots the year opened and \
         still holds {}), a difference of {}, with {} unresolved option position(s) holding \
         {} and {} unmatched close(s) carrying {}",
        check.realized.money(),
        check.expected().money(),
        check.net_cash.money(),
        (-check.carried).money(),
        (-check.held).money(),
        check.difference().money(),
        check.unresolved_lots,
        check.unresolved_cash.money(),
        check.unmatched_closes,
        check.unmatched_cash.money(),
    )
}

impl RealizedYtd {
    /// How a book is shown ([`RealizedYtd::labels`]); a book not among them
    /// by [`crate::accounts::fallback_label`].
    pub fn label(&self, book: &str) -> String {
        shown(&self.labels, book)
    }

    /// Engine-side consistency rail: when the scenario's `short_term_gains`
    /// or `long_term_gains` differs numerically from the trades-computed
    /// figure, say so — the derived pull fills never clobber an existing
    /// figure, so a stale or hand-entered value can silently diverge from the
    /// captured trades. The long-term side is checked only when the trades
    /// hold a long-term figure: `long_term_gains` also carries gains the
    /// captures never see (a fund's distributions, another brokerage), and
    /// the pull fills it only when there is a figure to fill.
    pub fn note_scenario_figure(
        &mut self,
        scenario_short_term: Amount,
        scenario_long_term: Amount,
    ) {
        let checks = [
            (
                "short_term_gains",
                scenario_short_term,
                self.short_term,
                true,
            ),
            (
                "long_term_gains",
                scenario_long_term,
                self.long_term,
                !self.long_term.is_zero(),
            ),
        ];
        for (field, scenario, computed, applies) in checks {
            if applies && scenario != computed {
                self.warnings.push(Warning {
                    code: "realized_scenario_divergence".into(),
                    message: format!(
                        "the scenario's {field} ({}) differs from the figure computed from \
                         captured trades ({}) — the estimate above uses the scenario's; \
                         update it by hand, or clear it to 0 and re-run `tax pull` to \
                         refresh the derived fill",
                        scenario.money(),
                        computed.money()
                    ),
                });
            }
        }
    }

    /// The year's gains realized on a closing date in `[start, end]` (ISO
    /// dates, inclusive), split `(short-term, long-term)` the same way as
    /// the year's figures ([`split_by_character`]): a pair whose holding
    /// period is not Long counts as short-term, and the window's § 1256 net
    /// is split 60/40. Each pair's § 1091 adjustments ride with it, so the
    /// two windows either side of a date add up to the year's figures
    /// exactly, except that each window rounds its own § 1256 60% to the
    /// cent (a cent at most between the two). The MA part-year fill slices
    /// the residency period with this.
    pub fn closed_within(&self, start: &str, end: &str) -> (Amount, Amount) {
        let inside = |p: &&Pair| crate::core::time::date_within(&p.closed, start, end);
        split_by_character(self.pairs.iter().filter(inside))
    }
}

#[cfg(test)]
mod tests {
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
                unreadable: false,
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
}
