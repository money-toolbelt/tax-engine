//! **Return of capital against the basis** — whether the broker's cost basis
//! moved for the shares a fund paid a return of capital on, and which sales
//! this year were of shares that received one. Pure: the store layer reads
//! the income rows and the positions captures
//! (`positions::return_of_capital_checks`); this module decides what they
//! show.
//!
//! A return of capital (1099-DIV box 3, a nondividend distribution) is not
//! income: it lowers the basis of the shares it was paid on (IRC
//! § 301(c)(2); § 1016(a)(4)), and only a distribution beyond the basis is
//! gain (§ 301(c)(3)). A basis that misses it overstates a loss or
//! understates a gain when the shares are sold. This module never adjusts a
//! lot: the broker's basis is its own, and adjusting it here could count the
//! return of capital twice. It names what the captures show:
//!
//! - **The broker's basis.** The positions capture just before a symbol's
//!   first return of capital of the year is compared with the newest
//!   capture after its last one, both inside the payment's [`Window`]: a
//!   capture from a later tax year, or one from before the prior year's
//!   adjustment could have been posted, could show another payment's basis
//!   change, so it is not compared. A lot the provider publishes (etrd)
//!   is matched by acquisition date and quantity; without lots, the
//!   position is compared whole when its quantity did not change (a
//!   purchase, sale or reinvestment moves the basis too, so then nothing can
//!   be read). A basis that did not fall is named. A broker can adjust the
//!   basis only after the fund's year-end report, so the caveat says to read
//!   it again then.
//! - **The realized gains.** The realized-gains engine figures each sale's
//!   basis from the trade prices, which a return of capital does not lower.
//!   A slice sold this year that was held when a return of capital was paid
//!   has its gain understated by what those shares received; each such sale
//!   is named.

use std::collections::{BTreeMap, BTreeSet};

use serde_json::{json, Value};

use super::account_tax::Treatment;
use super::amount::Amount;
use super::holdings::SymbolPosition;
use super::investment_income::{IncomeKind, IncomeRow};
use super::realized::{fmt_qty, parse_qty, Pair};

/// One symbol's return of capital at one provider this year.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Payment {
    pub provider: String,
    pub symbol: String,
    /// The year's total (box 3).
    pub amount: Amount,
    /// Each payment's date, oldest first, once each.
    pub dates: Vec<String>,
}

impl Payment {
    pub fn first(&self) -> &str {
        self.dates.first().map_or("", String::as_str)
    }

    pub fn last(&self) -> &str {
        self.dates.last().map_or("", String::as_str)
    }

    /// "2026-03-15" or "2026-03-15 to 2026-09-15".
    fn span(&self) -> String {
        if self.first() == self.last() {
            self.first().to_string()
        } else {
            format!("{} to {}", self.first(), self.last())
        }
    }
}

/// The year's household return of capital, by provider and symbol, and the
/// return of capital no symbol names (per provider). A retirement account's
/// is in neither (its basis decides no tax), and a row the account policy
/// refuses is the policy's to name.
pub fn payments(rows: &[IncomeRow]) -> (Vec<Payment>, Vec<(String, Amount)>) {
    let mut by_symbol: BTreeMap<(String, String), Payment> = BTreeMap::new();
    let mut no_symbol: BTreeMap<String, Amount> = BTreeMap::new();
    for row in rows {
        if row.kind != IncomeKind::ReturnOfCapital
            || !matches!(
                row.account.treatment(),
                Treatment::Taxable | Treatment::AssumedTaxable
            )
        {
            continue;
        }
        match row.symbol.as_deref().filter(|s| !s.is_empty()) {
            Some(symbol) => {
                let p = by_symbol
                    .entry((row.provider.clone(), symbol.to_string()))
                    .or_insert_with(|| Payment {
                        provider: row.provider.clone(),
                        symbol: symbol.to_string(),
                        amount: Amount::ZERO,
                        dates: Vec::new(),
                    });
                p.amount += row.amount;
                p.dates.push(row.date.clone());
            }
            None => *no_symbol.entry(row.provider.clone()).or_default() += row.amount,
        }
    }
    let payments = by_symbol
        .into_values()
        .filter(|p| p.amount.is_positive())
        .map(|mut p| {
            p.dates.sort();
            p.dates.dedup();
            p
        })
        .collect();
    let no_symbol = no_symbol
        .into_iter()
        .filter(|(_, a)| a.is_positive())
        .collect();
    (payments, no_symbol)
}

/// The household's return of capital in the years either side of the one
/// checked, from their income captures: what bounds the captures a payment
/// may be compared across ([`window`]).
#[derive(Debug, Clone, Default)]
pub struct Neighbours {
    /// The providers whose prior-year income captures were read: only for
    /// them is "no prior-year payment" known rather than unseen.
    pub prior_providers: BTreeSet<String>,
    /// The prior year's payments ([`payments`]).
    pub prior: Vec<Payment>,
    /// The next year's payments.
    pub next: Vec<Payment>,
}

impl Neighbours {
    /// From the prior and the next year's income rows, `prior_providers`
    /// the providers whose prior-year captures were read.
    pub fn of(prior_providers: BTreeSet<String>, prior: &[IncomeRow], next: &[IncomeRow]) -> Self {
        Neighbours {
            prior_providers,
            prior: payments(prior).0,
            next: payments(next).0,
        }
    }

    fn find<'a>(set: &'a [Payment], p: &Payment) -> Option<&'a Payment> {
        set.iter()
            .find(|q| q.provider == p.provider && q.symbol == p.symbol)
    }
}

/// Where the earliest "before" capture is bounded.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Floor {
    /// The prior year's adjustment season, through February 15 of the
    /// checked year: the broker adjusts a basis only after the fund's
    /// year-end report, so a capture before then can still lack the prior
    /// year's adjustment. The prior year's return of capital on the symbol
    /// (its last one), or `None` where no prior-year income capture of the
    /// provider was read, so whether there was one is unseen.
    PriorSeason(Option<String>),
    /// The prior year's start: its income captures show no return of
    /// capital on the symbol, so no adjustment can be pending.
    PriorYearStart,
}

/// Where the latest "after" capture is bounded.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Ceiling {
    /// The next year's 1099-B season, through February 15.
    Season,
    /// The symbol's first return of capital of the next year, before the
    /// season's end.
    NextPayment(String),
}

/// The dates a payment's two captures may fall between, so that the basis
/// they compare moved for this year's return of capital and no other. A
/// capture from a later tax year can already reflect that year's return of
/// capital, and one from an earlier year can predate the previous one.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Window {
    /// A "before" capture is dated after this (exclusive).
    pub floor: String,
    pub floor_kind: Floor,
    /// An "after" capture is dated before this (exclusive).
    pub ceiling: String,
    pub ceiling_kind: Ceiling,
}

/// The window for `p`, paid in `year`. "Before" is after the prior year's
/// adjustment season (February 15 of `year`) where the prior year paid a
/// return of capital on the symbol or its income captures were not read,
/// since the broker's adjustment for it may still be pending; anywhere in
/// the prior year or after where they were read and show none. "After" is
/// before the symbol's next return of capital and no later than the next
/// year's February 15.
pub fn window(year: u16, p: &Payment, n: &Neighbours) -> Window {
    // The prior year's adjustment season ends on February 15 (the 1099-B's
    // date, as the ceiling's season does); a capture through then may lack
    // the prior year's adjustment.
    let season_end = format!("{year}-02-15");
    let (floor, floor_kind) = if !n.prior_providers.contains(&p.provider) {
        (season_end, Floor::PriorSeason(None))
    } else if let Some(q) = Neighbours::find(&n.prior, p) {
        let floor = season_end.max(q.last().to_string());
        (floor, Floor::PriorSeason(Some(q.last().to_string())))
    } else {
        (format!("{}-12-31", year - 2), Floor::PriorYearStart)
    };
    let season = format!("{}-02-16", year + 1);
    let (ceiling, ceiling_kind) = match Neighbours::find(&n.next, p).map(Payment::first) {
        Some(next) if next < season.as_str() => {
            (next.to_string(), Ceiling::NextPayment(next.to_string()))
        }
        _ => (season, Ceiling::Season),
    };
    Window {
        floor,
        floor_kind,
        ceiling,
        ceiling_kind,
    }
}

/// Which capture a side of the comparison takes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Pick<'a> {
    /// This capture's date.
    At(&'a str),
    /// No capture on that side of the payments at all.
    Missing,
    /// Captures on that side only outside the window: the nearest one.
    Outside(&'a str),
}

/// The two positions captures that bracket a payment inside `w`, from the
/// provider's capture dates (newest first): the newest strictly before its
/// first date, and the newest strictly after its last. A capture on a
/// payment's own day could be either side of it, so it is neither.
pub fn bracket<'a>(
    dates_newest_first: &'a [String],
    p: &Payment,
    w: &Window,
) -> (Pick<'a>, Pick<'a>) {
    let before = match dates_newest_first.iter().find(|d| d.as_str() < p.first()) {
        Some(d) if d.as_str() > w.floor.as_str() => Pick::At(d),
        Some(d) => Pick::Outside(d),
        None => Pick::Missing,
    };
    let later: Vec<&String> = dates_newest_first
        .iter()
        .filter(|d| d.as_str() > p.last())
        .collect();
    let after = match later.iter().find(|d| d.as_str() < w.ceiling.as_str()) {
        Some(d) => Pick::At(d),
        // The capture nearest the window, the oldest of the later ones.
        None => later.last().map_or(Pick::Missing, |d| Pick::Outside(d)),
    };
    (before, after)
}

/// One positions capture: its date and its per-symbol rows, `None` when
/// the stored file could not be read or lists no per-symbol positions.
#[derive(Debug, Clone, Copy)]
pub struct Snapshot<'a> {
    pub date: &'a str,
    pub rows: Option<&'a [SymbolPosition]>,
}

/// A side of the comparison as the store read it.
#[derive(Debug, Clone, Copy)]
pub enum Side<'a> {
    Capture(Snapshot<'a>),
    Missing,
    /// Only captures outside the window: the nearest one's date.
    Outside(&'a str),
}

impl<'a> Side<'a> {
    fn date(&self) -> Option<&'a str> {
        match self {
            Side::Capture(s) => Some(s.date),
            Side::Missing => None,
            Side::Outside(d) => Some(d),
        }
    }
}

/// Why a "before" capture dated `day` is outside the window.
fn before_outside(p: &Payment, w: &Window, day: &str) -> String {
    let prior_year = w
        .floor
        .get(..4)
        .and_then(|y| y.parse::<u16>().ok())
        .map_or_else(String::new, |y| (y - 1).to_string());
    match &w.floor_kind {
        Floor::PriorSeason(None) => format!(
            "the newest positions capture of {} before {} is as of {day}, on or before {}, \
             and no {prior_year} income capture of {} shows whether {} paid a return of \
             capital in {prior_year}: the broker's adjustment for one may still have been \
             pending, so no capture before the payment is clean",
            p.provider,
            p.first(),
            w.floor,
            p.provider,
            p.symbol
        ),
        Floor::PriorSeason(Some(prior)) => format!(
            "the newest positions capture of {} before {} is as of {day}, on or before {}: \
             the broker's adjustment for the return of capital of {prior} on {} may still \
             have been pending, so no capture before the payment is clean",
            p.provider,
            p.first(),
            w.floor,
            p.symbol
        ),
        Floor::PriorYearStart => format!(
            "the newest positions capture of {} before {} is as of {day}, more than a tax \
             year earlier",
            p.provider,
            p.first()
        ),
    }
}

/// Why the only "after" capture, dated `day`, is outside the window.
fn after_outside(p: &Payment, w: &Window, day: &str) -> String {
    match &w.ceiling_kind {
        Ceiling::Season => format!(
            "the only positions capture of {} after {} is from {day}, which falls in a later \
             tax year past {}: a return of capital paid then could have moved the basis too",
            p.provider,
            p.last(),
            season_end(&w.ceiling)
        ),
        Ceiling::NextPayment(next) => format!(
            "the only positions capture of {} after {} is from {day}, which falls in a later \
             tax year on or after the next return of capital on {} ({next}), which moves the \
             basis too",
            p.provider,
            p.last(),
            p.symbol
        ),
    }
}

/// "2027-02-15" from the exclusive ceiling "2027-02-16".
fn season_end(ceiling: &str) -> String {
    format!("{}-02-15", ceiling.get(..4).unwrap_or(""))
}

/// A lot (or a whole position) whose basis did not fall.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Unmoved {
    /// The lot's acquisition date; `None` for a position compared whole.
    pub acquired: Option<String>,
    pub quantity: String,
    pub basis: Amount,
}

impl Unmoved {
    fn describe(&self) -> String {
        match &self.acquired {
            Some(day) => format!(
                "the lot acquired {day} ({} shares, basis {})",
                self.quantity,
                self.basis.money()
            ),
            None => format!(
                "the position ({} shares, basis {})",
                self.quantity,
                self.basis.money()
            ),
        }
    }
}

/// What the captures show of the broker's basis.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Outcome {
    /// Every lot compared fell, by `drop` in all.
    Moved { drop: Amount },
    /// These lots (or the position) kept the basis they had before.
    NotMoved { unmoved: Vec<Unmoved> },
    /// The captures cannot answer, for this reason.
    Unchecked { reason: String },
}

impl Outcome {
    pub fn status(&self) -> &'static str {
        match self {
            Outcome::Moved { .. } => "moved",
            Outcome::NotMoved { .. } => "not_moved",
            Outcome::Unchecked { .. } => "unchecked",
        }
    }
}

/// One payment checked against the broker's basis.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Check {
    pub payment: Payment,
    /// The dates of the captures compared, the later one as the feed dates
    /// itself (fid serves the export it last imported).
    pub before: Option<String>,
    pub after: Option<String>,
    pub outcome: Outcome,
    /// Lots compared whose basis fell (with `NotMoved`, the others).
    pub moved_lots: usize,
}

/// The household's taxable rows of `symbol` in a capture.
fn held<'a>(rows: &'a [SymbolPosition], symbol: &str) -> Vec<&'a SymbolPosition> {
    rows.iter()
        .filter(|p| {
            p.symbol == symbol
                && matches!(
                    p.account.treatment(),
                    Treatment::Taxable | Treatment::AssumedTaxable
                )
        })
        .collect()
}

/// What a read the checks needed missed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UnreadCode {
    /// The checked year's income captures could not be listed.
    IncomeListing,
    /// A checked-year income capture that does not parse.
    IncomeCapture,
    /// A checked-year income capture no reader takes.
    IncomeRows,
    /// The positions store could not be read.
    PositionsStore,
    /// A neighbouring year's income captures (the window's), listed or
    /// read.
    NeighbourIncome,
}

impl UnreadCode {
    pub fn as_str(self) -> &'static str {
        match self {
            UnreadCode::IncomeListing => "income_listing",
            UnreadCode::IncomeCapture => "income_capture",
            UnreadCode::IncomeRows => "income_rows",
            UnreadCode::PositionsStore => "positions_store",
            UnreadCode::NeighbourIncome => "neighbour_income",
        }
    }
}

/// A read the checks needed that missed: its code, the stored path where
/// one is known, the error, and the sentence the notes and the warning
/// carry (what the check could not see for it).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Unread {
    pub code: UnreadCode,
    pub path: Option<String>,
    pub error: String,
    pub sentence: String,
}

/// Each payment unchecked because the positions store could not be read
/// (`error`): the surfaces still list and name every payment.
pub fn unread_checks(payments: &[Payment], error: &str) -> Vec<Check> {
    payments
        .iter()
        .map(|p| Check {
            payment: p.clone(),
            before: None,
            after: None,
            outcome: Outcome::Unchecked {
                reason: format!("the positions captures could not be read ({error})"),
            },
            moved_lots: 0,
        })
        .collect()
}

/// Check one payment against the captures that bracket it inside its
/// window ([`window`], [`bracket`]).
pub fn check(p: &Payment, w: &Window, before: Side, after: Side) -> Check {
    let mut out = Check {
        payment: p.clone(),
        before: before.date().map(str::to_string),
        after: after.date().map(str::to_string),
        outcome: Outcome::Unchecked {
            reason: String::new(),
        },
        moved_lots: 0,
    };
    let unchecked = |mut out: Check, reason: String| {
        out.outcome = Outcome::Unchecked { reason };
        out
    };
    let before = match before {
        Side::Capture(s) => s,
        Side::Missing => {
            return unchecked(
                out,
                format!(
                    "no positions capture of {} is from before {}",
                    p.provider,
                    p.first()
                ),
            )
        }
        Side::Outside(day) => return unchecked(out, before_outside(p, w, day)),
    };
    let after = match after {
        Side::Capture(s) => s,
        Side::Missing => {
            return unchecked(
                out,
                format!(
                    "no positions capture of {} is from after {}",
                    p.provider,
                    p.last()
                ),
            )
        }
        Side::Outside(day) => return unchecked(out, after_outside(p, w, day)),
    };
    let (Some(before_rows), Some(after_rows)) = (before.rows, after.rows) else {
        let unread = if before.rows.is_none() {
            before.date
        } else {
            after.date
        };
        return unchecked(
            out,
            format!("the positions capture of {unread} could not be read or lists no per-symbol positions"),
        );
    };
    let b = held(before_rows, &p.symbol);
    let a = held(after_rows, &p.symbol);
    // A self-dated feed (fid) is as of its export, which can be older than
    // the capture that stored it.
    if let Some(day) = a.iter().filter_map(|r| r.as_of.as_deref()).min() {
        out.after = Some(day.to_string());
        if day <= p.last() {
            return unchecked(
                out,
                format!(
                    "the newest positions capture of {} is as of {day}, not after {}",
                    p.provider,
                    p.last()
                ),
            );
        }
    }
    if let Some(day) = b.iter().filter_map(|r| r.as_of.as_deref()).min() {
        out.before = Some(day.to_string());
        if day <= w.floor.as_str() {
            return unchecked(out, before_outside(p, w, day));
        }
    }
    let before_day = out.before.clone().unwrap_or_default();
    let after_day = out.after.clone().unwrap_or_default();
    if b.is_empty() {
        return unchecked(
            out,
            format!("the capture of {before_day} holds no {}", p.symbol),
        );
    }
    if a.is_empty() {
        return unchecked(
            out,
            format!(
                "the capture of {after_day} holds no {}: a sale's basis is its 1099-B's",
                p.symbol
            ),
        );
    }
    // A row the store marks basis-unknown; a row merely missing its figure
    // is named by the capture it is missing from (`whole`).
    if b.iter().chain(&a).any(|r| !r.basis_known) {
        return unchecked(out, "the broker states no cost basis for it".to_string());
    }
    let with_lots = b.iter().chain(&a).all(|r| !r.lots.is_empty());
    out.outcome = if with_lots {
        match by_lot(&b, &a) {
            Ok((moved, drop, unmoved)) => {
                out.moved_lots = moved;
                if unmoved.is_empty() {
                    Outcome::Moved { drop }
                } else {
                    Outcome::NotMoved { unmoved }
                }
            }
            Err(reason) => Outcome::Unchecked { reason },
        }
    } else {
        whole((&b, &before_day), (&a, &after_day))
    };
    out
}

/// A lot's identity across two captures: its acquisition date and quantity.
type LotKey = (String, i64);

/// The lots of `rows` by identity; a key seen twice is ambiguous and left
/// out, as is a lot without a date, a quantity or a basis.
fn lots_by_key(rows: &[&SymbolPosition]) -> BTreeMap<LotKey, Amount> {
    let mut seen: BTreeMap<LotKey, Option<Amount>> = BTreeMap::new();
    for lot in rows.iter().flat_map(|r| &r.lots) {
        let (Some(day), Some(qty), Some(basis)) = (
            lot.acquired.clone(),
            lot.quantity.as_deref().and_then(parse_qty),
            lot.cost_basis,
        ) else {
            continue;
        };
        seen.entry((day, qty))
            .and_modify(|b| *b = None)
            .or_insert(Some(basis));
    }
    seen.into_iter()
        .filter_map(|(k, b)| Some((k, b?)))
        .collect()
}

fn by_lot(
    b: &[&SymbolPosition],
    a: &[&SymbolPosition],
) -> Result<(usize, Amount, Vec<Unmoved>), String> {
    let before = lots_by_key(b);
    let after = lots_by_key(a);
    let mut moved = 0;
    let mut drop = Amount::ZERO;
    let mut unmoved = Vec::new();
    for (key, basis_before) in &before {
        let Some(basis_after) = after.get(key) else {
            continue;
        };
        if basis_after < basis_before {
            moved += 1;
            drop += *basis_before - *basis_after;
        } else {
            unmoved.push(Unmoved {
                acquired: Some(key.0.clone()),
                quantity: fmt_qty(key.1),
                basis: *basis_before,
            });
        }
    }
    if moved == 0 && unmoved.is_empty() {
        return Err(
            "no lot is in both captures with the same acquisition date and quantity".to_string(),
        );
    }
    Ok((moved, drop, unmoved))
}

/// The figure a capture's row lacks, so the position cannot be compared.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Missing {
    Quantity,
    Basis,
}

impl Missing {
    fn reason(self, day: &str) -> String {
        match self {
            Missing::Quantity => format!("the capture of {day} states no quantity for it"),
            Missing::Basis => format!("the capture of {day} states no cost basis for it"),
        }
    }
}

/// The rows' total quantity (millionths) and basis.
fn total(rows: &[&SymbolPosition]) -> Result<(i64, Amount), Missing> {
    rows.iter().try_fold((0i64, Amount::ZERO), |(q, basis), r| {
        let qty = r
            .quantity
            .as_deref()
            .and_then(parse_qty)
            .and_then(|n| q.checked_add(n))
            .ok_or(Missing::Quantity)?;
        Ok((qty, basis + r.cost_basis.ok_or(Missing::Basis)?))
    })
}

fn whole(
    (b, before_day): (&[&SymbolPosition], &str),
    (a, after_day): (&[&SymbolPosition], &str),
) -> Outcome {
    let (qty_before, basis_before) = match total(b) {
        Ok(t) => t,
        Err(missing) => {
            return Outcome::Unchecked {
                reason: missing.reason(before_day),
            }
        }
    };
    let (qty_after, basis_after) = match total(a) {
        Ok(t) => t,
        Err(missing) => {
            return Outcome::Unchecked {
                reason: missing.reason(after_day),
            }
        }
    };
    if qty_before != qty_after {
        return Outcome::Unchecked {
            reason: format!(
                "its quantity changed between the captures ({} to {} shares): a purchase, \
                 sale or reinvestment moves the basis too, so the return of capital's part \
                 cannot be read",
                fmt_qty(qty_before),
                fmt_qty(qty_after)
            ),
        };
    }
    if basis_after < basis_before {
        Outcome::Moved {
            drop: basis_before - basis_after,
        }
    } else {
        Outcome::NotMoved {
            unmoved: vec![Unmoved {
                acquired: None,
                quantity: fmt_qty(qty_before),
                basis: basis_before,
            }],
        }
    }
}

/// The holdings caveats: each read that missed, each basis that did not
/// move, each payment the captures cannot check, and the return of capital
/// no symbol names. A basis that moved says nothing. An unreadable
/// positions store is named by each payment's own note, not twice.
pub fn notes(checks: &[Check], no_symbol: &[(String, Amount)], unread: &[Unread]) -> Vec<String> {
    let mut notes: Vec<String> = unread
        .iter()
        .filter(|u| u.code != UnreadCode::PositionsStore)
        .map(|u| u.sentence.clone())
        .collect();
    for c in checks {
        let p = &c.payment;
        match &c.outcome {
            Outcome::Moved { .. } => {}
            Outcome::NotMoved { unmoved } => notes.push(format!(
                "{} of return of capital (1099-DIV box 3) was paid on {} at {} ({}), and the \
                 broker's basis did not fall between its positions captures of {} and {}: {}. \
                 Return of capital lowers the basis of the shares it was paid on (§ 301(c)(2), \
                 § 1016(a)(4)), so a basis that misses it understates the gain on their sale. \
                 A broker can adjust it only after the fund's year-end report, so check the \
                 basis again then. No lot is adjusted here",
                p.amount.money(),
                p.symbol,
                p.provider,
                p.span(),
                c.before.as_deref().unwrap_or("?"),
                c.after.as_deref().unwrap_or("?"),
                unmoved
                    .iter()
                    .map(Unmoved::describe)
                    .collect::<Vec<_>>()
                    .join(", ")
            )),
            Outcome::Unchecked { reason } => notes.push(format!(
                "{} of return of capital paid on {} at {} ({}) is not checked against the \
                 broker's basis: {reason}",
                p.amount.money(),
                p.symbol,
                p.provider,
                p.span()
            )),
        }
    }
    for (provider, amount) in no_symbol {
        notes.push(format!(
            "{} of return of capital at {provider} names no symbol, so no position's basis \
             can be checked against it",
            amount.money()
        ));
    }
    notes
}

/// The JSON every surface reports the checks under: `tax holdings`'
/// `return_of_capital` and `tax estimate`'s `realized.return_of_capital`.
pub fn value(checks: &[Check], no_symbol: &[(String, Amount)], unread: &[Unread]) -> Value {
    let mut block = json!({
        "payments": checks.iter().map(|c| {
            let mut v = json!({
                "provider": c.payment.provider,
                "symbol": c.payment.symbol,
                "return_of_capital": c.payment.amount.money(),
                "dates": c.payment.dates,
                "before": c.before,
                "after": c.after,
                "status": c.outcome.status(),
                "moved_lots": c.moved_lots,
            });
            match &c.outcome {
                Outcome::Moved { drop } => v["basis_drop"] = json!(drop.money()),
                Outcome::NotMoved { unmoved } => {
                    v["unmoved"] = json!(unmoved.iter().map(|u| json!({
                        "acquired": u.acquired,
                        "quantity": u.quantity,
                        "basis": u.basis.money(),
                    })).collect::<Vec<_>>());
                }
                Outcome::Unchecked { reason } => v["reason"] = json!(reason),
            }
            v
        }).collect::<Vec<_>>(),
        "no_symbol": no_symbol.iter().map(|(provider, amount)| json!({
            "provider": provider,
            "return_of_capital": amount.money(),
        })).collect::<Vec<_>>(),
    });
    block["unread"] = unread
        .iter()
        .map(|u| {
            let mut v = json!({ "code": u.code.as_str() });
            if let Some(path) = &u.path {
                v["path"] = json!(path);
            }
            v["error"] = json!(u.error);
            v
        })
        .collect();
    block
}

/// A slice sold this year that was held when a return of capital was paid.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SoldAcross {
    pub provider: String,
    pub symbol: String,
    pub opened: String,
    pub closed: String,
    pub quantity: String,
    /// The payment dates the slice was held through.
    pub dates: Vec<String>,
    /// The symbol's return of capital at the provider for the year.
    pub return_of_capital: Amount,
}

/// The year's sales (`pairs`, the realized engine's matched slices) of
/// shares held when a return of capital was paid: opened before a payment
/// date and closed on or after it. A short sale received none.
pub fn sold_across(payments: &[Payment], pairs: &[Pair]) -> Vec<SoldAcross> {
    let mut out = Vec::new();
    for pair in pairs.iter().filter(|p| !p.short_sale) {
        let provider = crate::accounts::split(&pair.provider).0;
        let Some(p) = payments
            .iter()
            .find(|p| p.provider == provider && p.symbol == pair.symbol)
        else {
            continue;
        };
        let dates: Vec<String> = p
            .dates
            .iter()
            .filter(|d| pair.opened.as_str() < d.as_str() && d.as_str() <= pair.closed.as_str())
            .cloned()
            .collect();
        if dates.is_empty() {
            continue;
        }
        out.push(SoldAcross {
            provider: provider.to_string(),
            symbol: pair.symbol.clone(),
            opened: pair.opened.clone(),
            closed: pair.closed.clone(),
            quantity: fmt_qty(pair.quantity),
            dates,
            return_of_capital: p.amount,
        });
    }
    out
}

/// The realized-gains caveat for those sales, `None` without any.
pub fn sold_note(sold: &[SoldAcross]) -> Option<String> {
    if sold.is_empty() {
        return None;
    }
    let named: Vec<String> = sold
        .iter()
        .map(|s| {
            format!(
                "{} {} shares at {} bought {} and sold {} (held through the return of capital \
                 of {})",
                s.symbol,
                s.quantity,
                s.provider,
                s.opened,
                s.closed,
                s.dates.join(", ")
            )
        })
        .collect();
    Some(format!(
        "The realized gains here figure each sale's basis from the trade prices, which a \
         return of capital does not lower (§ 301(c)(2), § 1016(a)(4)). These sales were of \
         shares held when one was paid, so each gain is understated by the return of capital \
         its shares received: {}. The 1099-B's basis is the broker's; no lot is adjusted here",
        named.join("; ")
    ))
}

/// The JSON for those sales.
pub fn sold_value(sold: &[SoldAcross]) -> Value {
    json!(sold
        .iter()
        .map(|s| json!({
            "provider": s.provider,
            "symbol": s.symbol,
            "opened": s.opened,
            "closed": s.closed,
            "quantity": s.quantity,
            "dates": s.dates,
            "return_of_capital": s.return_of_capital.money(),
        }))
        .collect::<Vec<_>>())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::estimate::account_tax::AccountTax;
    use crate::estimate::holdings::TaxLot;

    fn roc(provider: &str, symbol: Option<&str>, date: &str, cents: i64) -> IncomeRow {
        IncomeRow {
            provider: provider.into(),
            date: date.into(),
            symbol: symbol.map(str::to_string),
            kind: IncomeKind::ReturnOfCapital,
            amount: Amount::from_cents(cents),
            withholding: Amount::ZERO,
            account: AccountTax::Household,
        }
    }

    fn position(symbol: &str, qty: &str, basis_cents: i64) -> SymbolPosition {
        SymbolPosition {
            provider: "fid".into(),
            symbol: symbol.into(),
            quantity: Some(qty.into()),
            market_value: None,
            cost_basis: Some(Amount::from_cents(basis_cents)),
            unrealized: None,
            basis_known: true,
            lots: Vec::new(),
            as_of: None,
            account: AccountTax::Household,
        }
    }

    fn lot(acquired: &str, qty: &str, basis_cents: i64) -> TaxLot {
        TaxLot {
            acquired: Some(acquired.into()),
            quantity: Some(qty.into()),
            cost_basis: Some(Amount::from_cents(basis_cents)),
            market_value: None,
            unrealized: None,
        }
    }

    fn snap<'a>(date: &'a str, rows: &'a [SymbolPosition]) -> Side<'a> {
        Side::Capture(Snapshot {
            date,
            rows: Some(rows),
        })
    }

    /// A 2026 payment checked with nothing known of the years around it.
    fn chk(p: &Payment, before: Side, after: Side) -> Check {
        check(p, &window(2026, p, &Neighbours::default()), before, after)
    }

    #[test]
    fn payments_are_the_households_by_symbol() {
        let mut ira = roc("fid", Some("SMPLT"), "2026-03-15", 500);
        ira.account = AccountTax::Retirement;
        let rows = [
            roc("fid", Some("SMPLT"), "2026-06-15", 700),
            roc("fid", Some("SMPLT"), "2026-03-15", 700),
            ira,
            roc("etrd", None, "2026-04-01", 300),
            IncomeRow {
                kind: IncomeKind::Dividend,
                ..roc("fid", Some("SMPLT"), "2026-03-15", 900)
            },
        ];
        let (payments, no_symbol) = payments(&rows);
        assert_eq!(
            payments,
            [Payment {
                provider: "fid".into(),
                symbol: "SMPLT".into(),
                amount: Amount::from_cents(1_400),
                dates: vec!["2026-03-15".into(), "2026-06-15".into()],
            }]
        );
        assert_eq!(no_symbol, [("etrd".to_string(), Amount::from_cents(300))]);
    }

    #[test]
    fn the_bracket_is_strictly_around_the_payments() {
        let p = Payment {
            provider: "fid".into(),
            symbol: "SMPLT".into(),
            amount: Amount::from_cents(1_400),
            dates: vec!["2026-03-15".into(), "2026-06-15".into()],
        };
        let dates: Vec<String> = ["2026-07-01", "2026-06-15", "2026-03-15", "2026-03-01"]
            .map(String::from)
            .to_vec();
        let w = window(2026, &p, &Neighbours::default());
        assert_eq!(
            bracket(&dates, &p, &w),
            (Pick::At("2026-03-01"), Pick::At("2026-07-01"))
        );
        // A capture on the last payment's day is not after it.
        assert_eq!(
            bracket(&dates[1..], &p, &w),
            (Pick::At("2026-03-01"), Pick::Missing)
        );
        assert_eq!(
            bracket(&dates[..3], &p, &w),
            (Pick::Missing, Pick::At("2026-07-01"))
        );
    }

    fn payment() -> Payment {
        Payment {
            provider: "fid".into(),
            symbol: "SMPLT".into(),
            amount: Amount::from_cents(2_000),
            dates: vec!["2026-03-15".into()],
        }
    }

    /// A position compared whole: unchanged quantity, unchanged basis is
    /// named; a basis that fell is not; a changed quantity cannot be read.
    #[test]
    fn a_whole_position_is_compared_when_its_quantity_held() {
        let p = payment();
        let before = [position("SMPLT", "100", 500_000)];
        let same = [position("SMPLT", "100", 500_000)];
        let c = chk(&p, snap("2026-03-01", &before), snap("2026-04-01", &same));
        assert_eq!(
            c.outcome,
            Outcome::NotMoved {
                unmoved: vec![Unmoved {
                    acquired: None,
                    quantity: "100".into(),
                    basis: Amount::from_cents(500_000),
                }]
            }
        );
        let n = notes(&[c], &[], &[]).join("\n");
        for says in [
            "$20.00 of return of capital (1099-DIV box 3) was paid on SMPLT at fid (2026-03-15)",
            "did not fall between its positions captures of 2026-03-01 and 2026-04-01",
            "the position (100 shares, basis $5000.00)",
            "§ 301(c)(2), § 1016(a)(4)",
            "No lot is adjusted here",
        ] {
            assert!(n.contains(says), "{says}: {n}");
        }

        let fell = [position("SMPLT", "100", 498_000)];
        let c = chk(&p, snap("2026-03-01", &before), snap("2026-04-01", &fell));
        assert_eq!(
            c.outcome,
            Outcome::Moved {
                drop: Amount::from_cents(2_000)
            }
        );
        assert!(notes(&[c], &[], &[]).is_empty());

        let bought = [position("SMPLT", "110", 560_000)];
        let c = chk(&p, snap("2026-03-01", &before), snap("2026-04-01", &bought));
        let Outcome::Unchecked { reason } = &c.outcome else {
            panic!("{c:?}")
        };
        assert!(reason.contains("100 to 110 shares"), "{reason}");
    }

    /// Lots matched by acquisition date and quantity: each lot that kept
    /// its basis is named; a lot bought or sold between is not compared.
    #[test]
    fn published_lots_are_compared_one_by_one() {
        let p = payment();
        let with_lots = |lots: Vec<TaxLot>| SymbolPosition {
            provider: "etrd".into(),
            lots,
            ..position("SMPLT", "150", 0)
        };
        let before = [with_lots(vec![
            lot("2025-01-10", "100", 500_000),
            lot("2025-06-01", "50", 300_000),
        ])];
        let after = [with_lots(vec![
            lot("2025-01-10", "100", 498_700),
            lot("2025-06-01", "50", 300_000),
            lot("2026-03-20", "10", 60_000),
        ])];
        let p = Payment {
            provider: "etrd".into(),
            ..p
        };
        let c = chk(&p, snap("2026-03-01", &before), snap("2026-04-01", &after));
        assert_eq!(c.moved_lots, 1);
        assert_eq!(
            c.outcome,
            Outcome::NotMoved {
                unmoved: vec![Unmoved {
                    acquired: Some("2025-06-01".into()),
                    quantity: "50".into(),
                    basis: Amount::from_cents(300_000),
                }]
            }
        );
        assert!(notes(&[c], &[], &[])[0]
            .contains("the lot acquired 2025-06-01 (50 shares, basis $3000.00)"));

        // No lot in both captures: nothing to read.
        let sold = [with_lots(vec![lot("2026-03-20", "10", 60_000)])];
        let c = chk(&p, snap("2026-03-01", &before), snap("2026-04-01", &sold));
        assert_eq!(c.outcome.status(), "unchecked");
    }

    /// The holes are named, never read as a basis that moved or did not.
    #[test]
    fn what_the_captures_cannot_answer_is_unchecked() {
        let p = payment();
        let before = [position("SMPLT", "100", 500_000)];
        let reason = |c: Check| match c.outcome {
            Outcome::Unchecked { reason } => reason,
            other => panic!("{other:?}"),
        };
        assert!(reason(chk(&p, Side::Missing, snap("2026-04-01", &before)))
            .contains("no positions capture of fid is from before 2026-03-15"));
        assert!(reason(chk(&p, snap("2026-03-01", &before), Side::Missing))
            .contains("from after 2026-03-15"));
        // fid's newest capture serves an export from before the payment.
        let mut stale = position("SMPLT", "100", 500_000);
        stale.as_of = Some("2026-03-10".into());
        let c = chk(
            &p,
            snap("2026-03-01", &before),
            snap("2026-04-01", &[stale]),
        );
        assert_eq!(c.after.as_deref(), Some("2026-03-10"));
        assert!(reason(c).contains("is as of 2026-03-10, not after 2026-03-15"));
        // Sold before the newest capture.
        assert!(reason(chk(
            &p,
            snap("2026-03-01", &before),
            snap("2026-04-01", &[])
        ))
        .contains("holds no SMPLT"));
        // No basis at the broker.
        let mut unknown = position("SMPLT", "100", 500_000);
        unknown.basis_known = false;
        assert!(reason(chk(
            &p,
            snap("2026-03-01", &before),
            snap("2026-04-01", &[unknown])
        ))
        .contains("no cost basis"));
        // An unreadable capture.
        let unread = Side::Capture(Snapshot {
            date: "2026-04-01",
            rows: None,
        });
        assert!(reason(chk(&p, snap("2026-03-01", &before), unread))
            .contains("capture of 2026-04-01 could not be read"));
        // A retirement position is not the household's to compare.
        let mut ira = position("SMPLT", "100", 500_000);
        ira.account = AccountTax::Retirement;
        assert!(reason(chk(
            &p,
            snap("2026-03-01", &[ira]),
            snap("2026-04-01", &before)
        ))
        .contains("holds no SMPLT"));

        let n = notes(&[], &[("etrd".into(), Amount::from_cents(300))], &[]);
        assert_eq!(
            n,
            [
                "$3.00 of return of capital at etrd names no symbol, so no position's basis can \
              be checked against it"
            ]
        );
    }

    /// An unreadable positions store costs the check, not the surface:
    /// every payment is listed unchecked, with the read's error, and the
    /// read is named under `unread` with its code. The notes name it once,
    /// through each payment, while a neighbouring year's miss gets its own.
    #[test]
    fn an_unreadable_positions_store_leaves_each_payment_unchecked() {
        let checks = unread_checks(&[payment()], "listing failed");
        assert_eq!(checks.len(), 1);
        assert_eq!(checks[0].outcome.status(), "unchecked");
        let store = Unread {
            code: UnreadCode::PositionsStore,
            path: Some("positions/".into()),
            error: "listing failed".into(),
            sentence: "the positions captures could not be read (listing failed)".into(),
        };
        let neighbour = Unread {
            code: UnreadCode::NeighbourIncome,
            path: None,
            error: "torn".into(),
            sentence: "the 2025 income capture of fid could not be read".into(),
        };
        assert_eq!(
            notes(&checks, &[], &[store.clone(), neighbour.clone()]),
            [
                "the 2025 income capture of fid could not be read",
                "$20.00 of return of capital paid on SMPLT at fid (2026-03-15) is not checked \
              against the broker's basis: the positions captures could not be read (listing \
              failed)"
            ]
        );
        let v = value(&checks, &[], &[store, neighbour]);
        assert_eq!(v["payments"][0]["status"], "unchecked");
        assert!(v["payments"][0]["before"].is_null());
        assert_eq!(
            v["unread"],
            json!([
                { "code": "positions_store", "path": "positions/", "error": "listing failed" },
                { "code": "neighbour_income", "error": "torn" },
            ])
        );
        assert_eq!(value(&[], &[], &[])["unread"], json!([]));
    }

    /// A missing quantity and a missing basis are told apart, each named
    /// with the capture it is missing from.
    #[test]
    fn a_missing_quantity_and_a_missing_basis_are_named_apart() {
        let p = payment();
        let before = [position("SMPLT", "100", 500_000)];
        let reason = |c: Check| match c.outcome {
            Outcome::Unchecked { reason } => reason,
            other => panic!("{other:?}"),
        };
        let mut no_qty = position("SMPLT", "100", 500_000);
        no_qty.quantity = None;
        let r = reason(chk(
            &p,
            snap("2026-03-01", &before),
            snap("2026-04-01", &[no_qty]),
        ));
        assert_eq!(r, "the capture of 2026-04-01 states no quantity for it");
        let mut no_basis = position("SMPLT", "100", 500_000);
        no_basis.cost_basis = None;
        let r = reason(chk(
            &p,
            snap("2026-03-01", &[no_basis]),
            snap("2026-04-01", &before),
        ));
        assert_eq!(r, "the capture of 2026-03-01 states no cost basis for it");
    }

    /// The store's part, as `positions::return_of_capital_checks` does it:
    /// the window, the bracket, then the check over the captures `rows`.
    fn checked(
        year: u16,
        p: &Payment,
        n: &Neighbours,
        captures: &[(&str, &[SymbolPosition])],
    ) -> Check {
        let w = window(year, p, n);
        let mut dates: Vec<String> = captures.iter().map(|(d, _)| d.to_string()).collect();
        dates.sort_by(|a, b| b.cmp(a));
        let (before, after) = bracket(&dates, p, &w);
        let side = |pick: Pick| match pick {
            Pick::At(d) => {
                let rows = captures.iter().find(|(c, _)| *c == d).map(|(_, r)| *r);
                Side::Capture(Snapshot {
                    date: captures.iter().find(|(c, _)| *c == d).unwrap().0,
                    rows,
                })
            }
            Pick::Missing => Side::Missing,
            Pick::Outside(d) => Side::Outside(captures.iter().find(|(c, _)| *c == d).unwrap().0),
        };
        check(p, &w, side(before), side(after))
    }

    /// A capture from a later tax year can already reflect that year's
    /// return of capital: it never stands in for this year's "after".
    #[test]
    fn a_later_years_capture_does_not_check_this_years_payment() {
        let p = Payment {
            dates: vec!["2026-07-15".into()],
            ..payment()
        };
        let held = [position("SMPLT", "110", 110_000)];
        // The broker lowered the basis by the 2027 return of capital only.
        let dropped = [position("SMPLT", "110", 109_000)];
        let none = Neighbours::default();
        let c = checked(
            2026,
            &p,
            &none,
            &[("2026-07-01", &held), ("2027-03-01", &dropped)],
        );
        assert_eq!(c.outcome.status(), "unchecked", "{c:?}");
        let Outcome::Unchecked { reason } = &c.outcome else {
            unreachable!()
        };
        assert!(
            reason.contains(
                "the only positions capture of fid after 2026-07-15 is from 2027-03-01, which \
                 falls in a later tax year past 2027-02-15"
            ),
            "{reason}"
        );
        assert_eq!(c.after.as_deref(), Some("2027-03-01"));

        // Inside the season, but after the next year's payment on the symbol.
        let next = Neighbours {
            next: vec![Payment {
                dates: vec!["2027-01-10".into()],
                ..payment()
            }],
            ..Neighbours::default()
        };
        let c = checked(
            2026,
            &p,
            &next,
            &[("2026-07-01", &held), ("2027-01-20", &dropped)],
        );
        let Outcome::Unchecked { reason } = &c.outcome else {
            panic!("{c:?}")
        };
        assert!(
            reason.contains("on or after the next return of capital on SMPLT (2027-01-10)"),
            "{reason}"
        );
        // Before the next payment, inside the season: compared.
        let c = checked(
            2026,
            &p,
            &next,
            &[("2026-07-01", &held), ("2027-01-05", &dropped)],
        );
        assert_eq!(c.outcome.status(), "moved", "{c:?}");
        // A capture inside the year is taken over a later one.
        let c = checked(
            2026,
            &p,
            &none,
            &[
                ("2026-07-01", &held),
                ("2026-09-01", &held),
                ("2027-03-01", &dropped),
            ],
        );
        assert_eq!(c.outcome.status(), "not_moved", "{c:?}");
        assert_eq!(c.after.as_deref(), Some("2026-09-01"));
    }

    /// A "before" capture counts only after the prior year's adjustment
    /// season (through February 15) where the prior year paid a return of
    /// capital on the symbol or its income captures were not read: a later
    /// capture can show the broker posting the prior year's adjustment,
    /// which is not this year's payment. A prior year read with none on the
    /// symbol leaves the whole prior year.
    #[test]
    fn a_before_capture_counts_only_after_the_prior_years_adjustment_season() {
        let p = Payment {
            dates: vec!["2026-07-15".into()],
            ..payment()
        };
        // The broker posts the 2025 adjustment between the two captures:
        // the drop is 2025's, not the 2026 payment's.
        let held = [position("SMPLT", "100", 100_000)];
        let fell = [position("SMPLT", "100", 99_000)];
        let late_2025: [(&str, &[SymbolPosition]); 2] =
            [("2025-12-20", &held), ("2026-08-01", &fell)];
        let january: [(&str, &[SymbolPosition]); 2] =
            [("2026-01-20", &held), ("2026-08-01", &fell)];
        let reason = |c: Check| match c.outcome {
            Outcome::Unchecked { reason } => reason,
            other => panic!("{other:?}"),
        };
        // Nothing known of 2025 at fid: a 2025 payment, and its pending
        // adjustment, cannot be ruled out.
        let unread = Neighbours::default();
        for captures in [&late_2025, &january] {
            let r = reason(checked(2026, &p, &unread, captures));
            assert!(
                r.contains(
                    "on or before 2026-02-15, and no 2025 income capture of fid shows \
                            whether SMPLT paid a return of capital in 2025"
                ),
                "{r}"
            );
            assert!(r.contains("no capture before the payment is clean"), "{r}");
        }
        // fid's 2025 captures read, with a return of capital on SMPLT.
        let mut paid = Neighbours::default();
        paid.prior_providers.insert("fid".into());
        paid.prior = vec![Payment {
            dates: vec!["2025-06-20".into(), "2025-09-20".into()],
            ..payment()
        }];
        for captures in [&late_2025, &january] {
            let r = reason(checked(2026, &p, &paid, captures));
            assert!(
                r.contains(
                    "on or before 2026-02-15: the broker's adjustment for the return of \
                            capital of 2025-09-20 on SMPLT may still have been pending"
                ),
                "{r}"
            );
        }
        // The season's last day is still inside it; the day after is clean.
        let on = [("2026-02-15", &held[..]), ("2026-08-01", &fell[..])];
        assert_eq!(checked(2026, &p, &paid, &on).outcome.status(), "unchecked");
        let after = [("2026-02-16", &held[..]), ("2026-08-01", &fell[..])];
        let c = checked(2026, &p, &paid, &after);
        assert_eq!(c.outcome.status(), "moved", "{c:?}");
        assert_eq!(c.before.as_deref(), Some("2026-02-16"));
        // A newer capture inside the window is taken over an older one.
        let both = [
            ("2025-12-20", &held[..]),
            ("2026-03-01", &held[..]),
            ("2026-08-01", &fell[..]),
        ];
        assert_eq!(
            checked(2026, &p, &paid, &both).before.as_deref(),
            Some("2026-03-01")
        );
        // A payment inside the season leaves no clean "before" at all.
        let early = Payment {
            dates: vec!["2026-01-15".into()],
            ..payment()
        };
        let r = reason(checked(2026, &early, &paid, &late_2025));
        assert!(
            r.contains("before 2026-01-15 is as of 2025-12-20, on or before 2026-02-15"),
            "{r}"
        );
        // Read, with no 2025 return of capital on SMPLT: nothing is pending,
        // so the late-2025 capture is compared.
        let mut none = paid.clone();
        none.prior.clear();
        assert_eq!(
            checked(2026, &p, &none, &late_2025).outcome.status(),
            "moved"
        );
        // ...but not one from before the prior year.
        let r = reason(checked(
            2026,
            &p,
            &none,
            &[("2024-12-01", &held), ("2026-08-01", &fell)],
        ));
        assert!(
            r.contains("is as of 2024-12-01, more than a tax year earlier"),
            "{r}"
        );
        // A self-dated export older than the floor is outside it too.
        let mut stale = position("SMPLT", "100", 100_000);
        stale.as_of = Some("2026-02-01".into());
        let stale = [stale];
        let r = reason(checked(
            2026,
            &p,
            &paid,
            &[("2026-03-01", &stale), ("2026-08-01", &fell)],
        ));
        assert!(
            r.contains("is as of 2026-02-01, on or before 2026-02-15: the broker's adjustment"),
            "{r}"
        );
    }

    #[test]
    fn sales_of_shares_held_through_a_payment_are_named() {
        let payments = [Payment {
            provider: "fid".into(),
            symbol: "SMPLT".into(),
            amount: Amount::from_cents(2_000),
            dates: vec!["2026-03-15".into(), "2026-06-15".into()],
        }];
        let pair = |opened: &str, closed: &str| Pair {
            provider: "fid:1111".into(),
            symbol: "SMPLT".into(),
            opened: opened.into(),
            closed: closed.into(),
            quantity: 10_000_000,
            open_cash: Amount::ZERO,
            close_cash: Amount::ZERO,
            short_sale: false,
            term: crate::estimate::realized::Term::Short,
            section_1256: None,
            wash_disallowed: Amount::ZERO,
            wash_basis: Amount::ZERO,
            wash_tacked_days: 0,
            span: crate::estimate::realized::Span::Year,
            transfer: false,
            restated: None,
        };
        let sold = sold_across(
            &payments,
            &[
                pair("2026-01-05", "2026-04-01"), // through the first
                pair("2026-03-20", "2026-05-01"), // between: none
                pair("2026-03-15", "2026-07-01"), // opened on the first: the second only
            ],
        );
        assert_eq!(sold.len(), 2);
        assert_eq!(sold[0].dates, ["2026-03-15"]);
        assert_eq!(sold[0].provider, "fid");
        assert_eq!(sold[1].dates, ["2026-06-15"]);
        let n = sold_note(&sold).unwrap();
        for says in [
            "from the trade prices, which a return of capital does not lower",
            "SMPLT 10 shares at fid bought 2026-01-05 and sold 2026-04-01 (held through the \
             return of capital of 2026-03-15)",
            "no lot is adjusted here",
        ] {
            assert!(n.contains(says), "{says}: {n}");
        }
        assert!(sold_note(&[]).is_none());
    }
}
