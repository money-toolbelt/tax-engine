//! The rental Schedule E worksheet's **rest-of-year projection**.
//!
//! `tax pull` fills the worksheet with year-to-date actuals, complete or
//! refused (`estimate::schedule_e`). In October that worksheet holds ten
//! months of rent and no property tax, because the county tax leaves escrow
//! in November. Wages and interest are projected to December 31, so the
//! estimate would otherwise compare a full year of income with part of a
//! year of rental. This module projects each ledger-fed line from the
//! capture date to the year's end, or to the sale's close. It reads the same
//! ledger rows the worksheet summed and states the basis of every projected
//! figure.
//!
//! Pure: typed rows, dates and the loan summary in; dated items out. [`land`]
//! projects every property and adds each projection to a copy of the
//! scenario — on the lines the stored worksheet holds exactly as the ledgers
//! sum them ([`apply`]), divided by ownership into the spouse blocks — and
//! the MA window's share to `ma.schedule_e_net`. The command layer
//! (`commands::rental_projection`) only reads the captures, calls [`land`]
//! and renders. The stored worksheet stays the actuals.
//!
//! | Line | Projected from |
//! | --- | --- |
//! | `rents` | the recurring monthly rent in the owner ledger, for each month after the capture month (and what is still due for the capture month), stopping at a recorded `lease-end` fact |
//! | `management` | the ledger's management fees ÷ its rents to date, applied to the projected rent |
//! | `repairs`, `other` | a charge in the owner ledger that recurs at a steady amount on a monthly or quarterly cadence |
//! | `mortgage_interest` | the loan's amortization from the captured balance (`amortization::remaining_loan`), for the installments due through the end; at a sale, the payoff's per-diem interest too |
//! | `mortgage_insurance` | the latest monthly mortgage-insurance disbursement, once a month |
//! | `property_tax` | the servicer's escrow schedule (`pmac escrow`: each escrowed tax's next disbursement date and amount) when a disbursement falls inside the window; else as `insurance`, with the prior year's Form 1098 box 10 between the ledgers and the prior worksheet |
//! | `insurance` | the most recent disbursement of that kind in the loan ledgers (this year's and the prior year's capture), expected twelve months later; else the prior year's worksheet figure; else nothing, said so |
//!
//! `hoa`, `maintenance` and the `owner_paid` adders are hand lines no
//! captured row dates, and `depreciation` is computed for the whole year:
//! none of them is projected.
//!
//! At a sale's close the projection also settles the closing statement's
//! prorations ([`super::closing`]): the year's property tax is split under
//! § 164(d) — the bills the escrow paid by the close, the ones it pays
//! after, or an undated prior-year figure — so `property_tax` carries the
//! seller's share alone, and the closing month's rent for the days from
//! the close on comes off `rents`. Both are lines of their own
//! (`source: closing`), and what they computed rides on the projected
//! scenario's `rental_sale` for the engine's cash and amount realized.

use std::collections::BTreeMap;

use super::amortization::{amortize, per_diem, remaining_loan, CapturedLoan, RowKind, Ymd};
use super::amount::{percent, Amount, Rate};
use super::closing::{
    Bill, BillStatus, Computed, PropertyClosing, RentProration, TaxApportionment,
};
use super::ownership::{holds, part, Side};
use super::scenario::{OwnerPaid, RentalSale, Scenario, ScheduleEProperty};
use super::schedule_e::{
    assemble, assemble_property, escrow_line, expense_line, is_rent, side_worksheet, LoanRow,
    OwnerRow, OwnerRowKind, PropertyInputs, PropertyKey, PropertyLedger,
};
use super::state_ma::Window;
use crate::core::time::iso_from_days;
use crate::store::norm;

/// Where the projection runs to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum End {
    /// December 31 of the tax year.
    YearEnd,
    /// The rental sale's close (`rental_sale.close_date`).
    SaleClose,
}

impl End {
    pub fn as_str(self) -> &'static str {
        match self {
            End::YearEnd => "year_end",
            End::SaleClose => "sale_close",
        }
    }
}

/// The household's projection window: the tax year and the last day a
/// projected item may fall on.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Horizon {
    pub year: u16,
    pub through: Ymd,
    pub end: End,
    /// The year has ended (filing time) and a sale closed in it: nothing is
    /// projected, and only the closing statement's prorations apply to the
    /// year's actuals.
    pub closing_only: bool,
}

/// Why nothing is projected for the year.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Skip {
    /// The estimate is dated after the tax year: filing time, when the
    /// worksheet is the year's actuals from the 1098 and owner statements.
    PastYear,
    /// `rental_disposed` with no `rental_sale.close_date`: there is no date
    /// to project to.
    NoCloseDate,
    /// The sale closed before the tax year began.
    ClosedBefore(Ymd),
}

impl Skip {
    pub fn as_str(&self) -> &'static str {
        match self {
            Skip::PastYear => "past_year",
            Skip::NoCloseDate => "no_close_date",
            Skip::ClosedBefore(_) => "closed_before",
        }
    }

    pub fn note(&self, year: u16) -> String {
        match self {
            Skip::PastYear => format!(
                "{year} has ended: the worksheet is the year's actuals (at filing time, the \
                 1098 and the owner statements), so nothing is projected"
            ),
            Skip::NoCloseDate => "rental_disposed is set but rental_sale has no close_date, so \
                                  the projection has no end date and nothing is projected — set \
                                  rental_sale.close_date"
                .into(),
            Skip::ClosedBefore(d) => format!(
                "rental_sale closed {} — before {year} began, so nothing is projected",
                d.iso()
            ),
        }
    }
}

/// The year's horizon: December 31, or the sale's close when the rental is
/// disposed of. `as_of` is the estimate's date: once it is past the tax
/// year, nothing is projected — but a sale that closed in the year keeps
/// its closing statement's prorations (`closing_only`).
pub fn horizon(year: u16, as_of: Ymd, disposed: bool, close: Option<Ymd>) -> Result<Horizon, Skip> {
    if as_of.year > year {
        return match close {
            Some(c) if c.year == year => Ok(Horizon {
                year,
                through: c,
                end: End::SaleClose,
                closing_only: true,
            }),
            _ => Err(Skip::PastYear),
        };
    }
    let year_end = Ymd {
        year,
        month: 12,
        day: 31,
    };
    match close {
        Some(c) if c.year < year => Err(Skip::ClosedBefore(c)),
        Some(c) if c <= year_end => Ok(Horizon {
            year,
            through: c,
            end: End::SaleClose,
            closing_only: false,
        }),
        None if disposed => Err(Skip::NoCloseDate),
        _ => Ok(Horizon {
            year,
            through: year_end,
            end: End::YearEnd,
            closing_only: false,
        }),
    }
}

/// A recorded fact that stops part of one property's projection early.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Stop {
    pub date: Ymd,
    /// The fact's id, named in the basis.
    pub fact: String,
}

/// One escrowed tax's next disbursement on the servicer's escrow schedule
/// (`pmac escrow`'s `tax_disbursements[]`). A field the servicer left out
/// is `None`, and the row is not read.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ScheduledTax {
    /// The taxing authority as the servicer names it (`County`, `City`).
    pub authority: String,
    pub date: Option<Ymd>,
    pub amount: Option<Amount>,
}

/// The servicer's escrow schedule, captured beside the loan ledger
/// (`escrow-detail/v1` in `rental/<Y>/pmac.json`).
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct EscrowSchedule {
    pub taxes: Vec<ScheduledTax>,
    /// The loan summary's `escrow_enrolled`: `Some(false)` means the
    /// servicer pays nothing from escrow, so its tax rows are not read.
    pub escrowed: Option<bool>,
}

/// The prior year's Form 1098 from the loan's servicer: its box 10 when the
/// lender labels it as the real estate taxes paid from escrow, read from the
/// filed document.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PriorForm1098 {
    pub year: u16,
    /// The data-root path of the document read.
    pub path: String,
    pub real_estate_taxes: Amount,
}

/// The mortgage servicer's side of one property.
#[derive(Debug, Clone, Copy)]
pub struct LoanFeed<'a> {
    /// This year's loan ledger.
    pub rows: &'a [LoanRow],
    /// The prior year's loan ledger (its stored capture), for the date of
    /// the last annual escrow disbursement. Empty without one.
    pub prior_rows: &'a [LoanRow],
    /// The loan capture's date.
    pub as_of: Option<Ymd>,
    /// The captured `loan-summary/v1`, typed.
    pub summary: Option<&'a CapturedLoan>,
    /// The servicer's escrow schedule from the same capture, when it was
    /// captured.
    pub schedule: Option<&'a EscrowSchedule>,
    /// The prior year's Form 1098 box 10, when the caller read one.
    pub prior_1098: Option<&'a PriorForm1098>,
}

/// Everything one property's projection reads.
#[derive(Debug, Clone)]
pub struct PropertyFeed<'a> {
    /// The owner-ledger rows that route to this property, the whole year.
    pub owner_rows: &'a [OwnerRow],
    /// The owner ledger's capture date.
    pub owner_as_of: Option<Ymd>,
    /// `None` when no loan ledger feeds the worksheet (its loan lines are
    /// hand lines).
    pub loan: Option<LoanFeed<'a>>,
    /// The prior year's worksheet for this property, for an escrow line no
    /// ledger row dates.
    pub prior: Option<&'a ScheduleEProperty>,
    /// The stored worksheet's out-of-ledger adders. A tax or premium the
    /// owner pays outside escrow (`owner_paid.property_tax`, `.insurance`)
    /// is not projected from the prior year's worksheet: the adder already
    /// carries it.
    pub owner_paid: Option<&'a OwnerPaid>,
    /// A `lease-end` fact: no rent is projected after its date.
    pub rent_stop: Option<Stop>,
    /// A `property-sold` fact: nothing is projected after its date.
    pub sold: Option<Stop>,
    /// The settlement statement's `rent_credit_to_buyer`, when the sale's
    /// statement states it and this property alone closes with the sale: it
    /// replaces the computed rent proration.
    pub stated_rent_credit: Option<Amount>,
}

/// One projected amount and the date it is expected.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Item {
    pub date: Ymd,
    pub amount: Amount,
}

/// Where a projected line's figure comes from: the machine-readable twin of
/// its basis (`source` in the DTO).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Source {
    /// Rows of the owner ledger that recur (rent, management, a charge).
    OwnerLedger,
    /// The loan's amortization from the captured summary.
    Amortization,
    /// A disbursement in the loan ledgers, expected again.
    LoanLedger,
    /// The servicer's escrow schedule.
    EscrowSchedule,
    /// The prior year's Form 1098 box 10.
    Form1098,
    /// The prior year's worksheet.
    PriorWorksheet,
    /// The closing statement's prorations at a sale: the § 164(d) split of
    /// the property tax, the rent credited to the buyer.
    Closing,
}

impl Source {
    pub fn as_str(self) -> &'static str {
        match self {
            Source::OwnerLedger => "owner_ledger",
            Source::Amortization => "amortization",
            Source::LoanLedger => "loan_ledger",
            Source::EscrowSchedule => "escrow_schedule",
            Source::Form1098 => "form_1098",
            Source::PriorWorksheet => "prior_worksheet",
            Source::Closing => "closing",
        }
    }
}

/// One projected line: the amount added to the stored line, its basis in
/// words, the dated items it sums and where its figure comes from.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProjectedLine {
    pub line: &'static str,
    pub amount: Amount,
    pub basis: String,
    pub items: Vec<Item>,
    pub source: Source,
}

/// One property's projection.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PropertyProjection {
    /// The last day projected for this property: the horizon, or an earlier
    /// `property-sold` fact.
    pub through: Ymd,
    pub lines: Vec<ProjectedLine>,
    /// What was not projected and why.
    pub notes: Vec<String>,
    /// `property_tax` reached the prior year's Form 1098 and none was
    /// given: the caller may read the filed 1098 and project again
    /// ([`Landing::wants_prior_1098`]). Reading a document costs a text
    /// extraction, so it is read only when the projection would use it.
    pub wants_prior_1098: bool,
    /// At a sale's close: the closing statement's prorations, whose
    /// worksheet effects are the `closing` lines.
    pub closing: Option<PropertyClosing>,
}

impl PropertyProjection {
    /// The projected (not the closing) line of that name.
    #[cfg(test)]
    pub fn line(&self, line: &str) -> Option<&ProjectedLine> {
        self.lines
            .iter()
            .find(|l| l.line == line && l.source != Source::Closing)
    }

    /// The closing-statement line of that name.
    #[cfg(test)]
    pub fn closing_line(&self, line: &str) -> Option<&ProjectedLine> {
        self.lines
            .iter()
            .find(|l| l.line == line && l.source == Source::Closing)
    }
}

/// The lines no captured row dates — never projected, said once per
/// property.
const HAND_NOTE: &str = "hoa, maintenance and the owner_paid adders are hand lines no captured \
                         row dates, so they are taken as entered; depreciation is computed for \
                         the full year (prorated to a sale's close), not projected";

/// Project one property from `feed` over `h`.
pub fn project(h: &Horizon, feed: &PropertyFeed) -> PropertyProjection {
    let mut notes: Vec<String> = Vec::new();
    let mut through = h.through;
    let mut sale_end = h.end == End::SaleClose;
    if let Some(sold) = &feed.sold {
        if sold.date < through {
            through = sold.date;
            sale_end = true;
            notes.push(format!(
                "the property-sold fact `{}` ends this property's projection at {}",
                sold.fact,
                sold.date.iso()
            ));
        }
    }
    let mut lines: Vec<ProjectedLine> = Vec::new();
    let mut wants_prior_1098 = false;
    if h.closing_only {
        notes.push(format!(
            "{} has ended: nothing is projected — the worksheet is the year's actuals, and only \
             the closing statement's prorations at the {} close apply",
            h.year,
            through.iso()
        ));
    } else {
        project_lines(
            h,
            feed,
            through,
            sale_end,
            &mut lines,
            &mut notes,
            &mut wants_prior_1098,
        );
    }
    let closing = sale_end
        .then(|| closing_prorations(h, through, feed, &lines, &mut notes, &mut wants_prior_1098));
    if let Some(c) = &closing {
        lines.extend(closing_lines(c, through));
    }
    notes.push(HAND_NOTE.into());
    lines.retain(|l| !l.amount.is_zero());
    PropertyProjection {
        through,
        lines,
        notes,
        wants_prior_1098,
        closing,
    }
}

/// The rest of the year from the captures, line by line: the owner
/// ledger's lines from its capture date, the loan's from its own.
fn project_lines(
    h: &Horizon,
    feed: &PropertyFeed,
    through: Ymd,
    sale_end: bool,
    lines: &mut Vec<ProjectedLine>,
    notes: &mut Vec<String>,
    wants_prior_1098: &mut bool,
) {
    match feed.owner_as_of {
        None => notes.push(
            "the owner ledger's capture carries no date, so its lines (rents, management, \
             repairs, other) are not projected"
                .into(),
        ),
        Some(as_of) if as_of >= through => notes.push(format!(
            "the owner ledger was captured {}, on or after {} — its lines are complete",
            as_of.iso(),
            through.iso()
        )),
        Some(as_of) => {
            let rent_through = match &feed.rent_stop {
                Some(stop) if stop.date < through => {
                    notes.push(format!(
                        "the lease-end fact `{}` stops the projected rent after {}",
                        stop.fact,
                        stop.date.iso()
                    ));
                    stop.date
                }
                _ => through,
            };
            if let Some(rent) = rents(feed.owner_rows, as_of, rent_through, notes) {
                let fees = management(feed.owner_rows, &rent);
                lines.push(rent);
                lines.extend(fees);
            }
            for l in recurring_charges(feed.owner_rows, as_of, through) {
                merge(lines, l);
            }
        }
    }

    match &feed.loan {
        None => notes.push(
            "no loan ledger feeds this worksheet: mortgage_interest, property_tax, insurance \
             and mortgage_insurance are hand lines, taken as entered"
                .into(),
        ),
        Some(loan) => match loan.as_of {
            None => notes.push(
                "the loan ledger's capture carries no date, so its lines are not projected".into(),
            ),
            Some(as_of) if as_of >= through => notes.push(format!(
                "the loan ledger was captured {}, on or after {} — its lines are complete",
                as_of.iso(),
                through.iso()
            )),
            Some(as_of) => {
                let payoff = sale_end.then_some(through);
                lines.extend(interest(h.year, loan, through, payoff, notes));
                lines.extend(mortgage_insurance(loan, as_of, through, notes));
                for line in ["property_tax", "insurance"] {
                    let paid_outside = feed
                        .owner_paid
                        .is_some_and(|o| o.lines().iter().any(|(l, v)| *l == line && !v.is_zero()));
                    let fallback = if paid_outside {
                        Fallback::PaidOutside
                    } else {
                        Fallback::Prior(feed.prior)
                    };
                    let span = Span {
                        h,
                        as_of,
                        through,
                        sale_end,
                    };
                    lines.extend(escrow(&span, line, loan, fallback, notes, wants_prior_1098));
                }
            }
        },
    }
}

/// Fold `l` into the line of the same name, joining the bases.
fn merge(lines: &mut Vec<ProjectedLine>, l: ProjectedLine) {
    match lines.iter_mut().find(|x| x.line == l.line) {
        Some(x) => {
            x.amount += l.amount;
            x.basis = format!("{}; {}", x.basis, l.basis);
            x.items.extend(l.items);
            x.items.sort_by_key(|i| i.date);
        }
        None => lines.push(l),
    }
}

// ------------------------------------------------------------- dates

fn plus_days(d: Ymd, n: i64) -> Ymd {
    iso_from_days(d.days() + n)
        .and_then(|s| Ymd::parse(&s).ok())
        .unwrap_or(d)
}

fn first_of(year: u16, month: u8) -> Ymd {
    Ymd {
        year,
        month,
        day: 1,
    }
}

const MONTHS: [&str; 12] = [
    "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
];

fn month_name(month: u8) -> &'static str {
    MONTHS[usize::from(month.clamp(1, 12)) - 1]
}

fn months_label(items: &[Item]) -> String {
    items
        .iter()
        .map(|i| month_name(i.date.month))
        .collect::<Vec<_>>()
        .join(", ")
}

fn dated(raw: &str) -> Option<Ymd> {
    raw.get(..10).and_then(|d| Ymd::parse(d).ok())
}

// ------------------------------------------------------------- the owner ledger

/// The monthly rent that recurs in the ledger: of the last three months
/// with rent, the latest when it equals the month before, else a figure two
/// of them share, else their median (the latest of two). `None` with fewer
/// than two months of rent.
fn recurring_rent(months: &BTreeMap<(u16, u8), Amount>) -> Option<(Amount, String)> {
    let last: Vec<(&(u16, u8), &Amount)> = months.iter().rev().take(3).collect();
    if last.len() < 2 {
        return None;
    }
    let label = last
        .iter()
        .rev()
        .map(|((_, m), a)| format!("{} {}", month_name(*m), a.money()))
        .collect::<Vec<_>>()
        .join(", ");
    let (latest, prev) = (*last[0].1, *last[1].1);
    if latest == prev {
        return Some((latest, format!("the recurring receipt ({label})")));
    }
    if let Some(third) = last.get(2).map(|(_, a)| **a) {
        if third == latest || third == prev {
            return Some((
                third,
                format!("the figure two of the last three months share ({label})"),
            ));
        }
        let mut three = [latest, prev, third];
        three.sort();
        return Some((
            three[1],
            format!("the median of the last three months, which differ ({label})"),
        ));
    }
    Some((
        latest,
        format!("the latest month's receipt; the two months differ ({label})"),
    ))
}

/// The projected rent: what is still due for the capture month, and the
/// recurring rent for each later month whose first day is on or before
/// `through`. Rent that last posted before the month preceding the capture
/// is not current (a vacancy, a tenant gone): nothing is projected.
fn rents(
    rows: &[OwnerRow],
    as_of: Ymd,
    through: Ymd,
    notes: &mut Vec<String>,
) -> Option<ProjectedLine> {
    let mut months: BTreeMap<(u16, u8), Amount> = BTreeMap::new();
    for r in rows {
        if r.kind != OwnerRowKind::CashIn || !is_rent(&r.description) {
            continue;
        }
        if let Some(d) = dated(&r.date).filter(|d| *d <= as_of) {
            *months.entry((d.year, d.month)).or_default() += r.amount;
        }
    }
    if let Some(&(y, m)) = months.keys().next_back() {
        if first_of(y, m).months_until(as_of) > 1 && through > as_of {
            notes.push(format!(
                "rent last posted in {} {y} and not since (to the {} capture), so no current \
                 monthly rent is evident and none is projected",
                month_name(m),
                as_of.iso()
            ));
            return None;
        }
    }
    let Some((monthly, why)) = recurring_rent(&months) else {
        if through > as_of {
            notes.push(format!(
                "rent has posted in {} month(s), so no monthly rent is evident and none is \
                 projected",
                months.len()
            ));
        }
        return None;
    };
    let mut items: Vec<Item> = Vec::new();
    let posted = months
        .get(&(as_of.year, as_of.month))
        .copied()
        .unwrap_or(Amount::ZERO);
    let mut remainder = None;
    if posted < monthly && as_of < through {
        let due = monthly - posted;
        items.push(Item {
            date: plus_days(as_of, 1),
            amount: due,
        });
        remainder = Some(due);
    }
    let mut month = first_of(as_of.year, as_of.month).add_months(1);
    let mut later: Vec<Item> = Vec::new();
    while month <= through && month.year == as_of.year {
        later.push(Item {
            date: month,
            amount: monthly,
        });
        month = month.add_months(1);
    }
    let mut basis = Vec::new();
    if let Some(due) = remainder {
        basis.push(format!(
            "{} still due for {} ({} of the monthly rent posted by the {} capture)",
            due.money(),
            month_name(as_of.month),
            posted.money(),
            as_of.iso()
        ));
    }
    if !later.is_empty() {
        basis.push(format!(
            "{} × monthly rent {} ({}) — {why}",
            later.len(),
            monthly.money(),
            months_label(&later)
        ));
    }
    items.extend(later);
    if items.is_empty() {
        return None;
    }
    Some(ProjectedLine {
        line: "rents",
        amount: items.iter().map(|i| i.amount).sum(),
        basis: basis.join("; "),
        items,
        source: Source::OwnerLedger,
    })
}

/// Management at the ledger's own rate: its management fees ÷ its rents to
/// date, applied to each projected rent item.
fn management(rows: &[OwnerRow], rent: &ProjectedLine) -> Option<ProjectedLine> {
    let rent_ytd: Amount = rows
        .iter()
        .filter(|r| r.kind == OwnerRowKind::CashIn && is_rent(&r.description))
        .map(|r| r.amount)
        .sum();
    let fees: Amount = rows
        .iter()
        .filter(|r| r.kind == OwnerRowKind::CashOut && expense_line(&r.description) == "management")
        .map(|r| r.amount)
        .sum();
    if fees.is_zero() {
        return None;
    }
    let rate = Rate::ratio(fees, rent_ytd)?;
    let items: Vec<Item> = rent
        .items
        .iter()
        .map(|i| Item {
            date: i.date,
            amount: rate.apply(i.amount),
        })
        .collect();
    Some(ProjectedLine {
        line: "management",
        amount: items.iter().map(|i| i.amount).sum(),
        basis: format!(
            "{} of the projected rent — the ledger's management fees {} ÷ rents {} to date",
            percent(rate),
            fees.money(),
            rent_ytd.money()
        ),
        items,
        source: Source::OwnerLedger,
    })
}

/// A description reduced to its words: lowercase letters, one space apart
/// (dates and amounts in the text dropped), so a monthly charge's rows group.
fn charge_key(description: &str) -> String {
    description
        .to_lowercase()
        .split(|c: char| !c.is_alphabetic())
        .filter(|w| !w.is_empty())
        .collect::<Vec<_>>()
        .join(" ")
}

/// Owner-ledger charges (other than management, which follows the rent)
/// that recur: three or more rows under one description at a steady
/// monthly (25–35 days apart) or quarterly (85–98 days) cadence, the last
/// two at the same amount, the latest no more than one period and fifteen
/// days before the capture. Each projects at that amount on the cadence,
/// on the line the assembler puts it on.
fn recurring_charges(rows: &[OwnerRow], as_of: Ymd, through: Ymd) -> Vec<ProjectedLine> {
    let mut groups: BTreeMap<String, Vec<(Ymd, Amount, &str)>> = BTreeMap::new();
    for r in rows {
        if r.kind != OwnerRowKind::CashOut || expense_line(&r.description) == "management" {
            continue;
        }
        if let Some(d) = dated(&r.date).filter(|d| *d <= as_of) {
            groups.entry(charge_key(&r.description)).or_default().push((
                d,
                r.amount,
                r.description.as_str(),
            ));
        }
    }
    let mut out = Vec::new();
    for (key, mut charges) in groups {
        if key.is_empty() || charges.len() < 3 {
            continue;
        }
        charges.sort_by_key(|c| c.0);
        let gaps: Vec<i64> = charges
            .windows(2)
            .map(|w| w[1].0.days() - w[0].0.days())
            .collect();
        let (step, period_days, cadence) = if gaps.iter().all(|g| (25..=35).contains(g)) {
            (1, 31, "monthly")
        } else if gaps.iter().all(|g| (85..=98).contains(g)) {
            (3, 92, "quarterly")
        } else {
            continue;
        };
        let n = charges.len();
        let (latest, amount, description) = charges[n - 1];
        if charges[n - 2].1 != amount || !amount.is_positive() {
            continue;
        }
        if as_of.days() - latest.days() > period_days + 15 {
            continue;
        }
        let mut items = Vec::new();
        let mut k = 1;
        loop {
            let next = latest.add_months(step * k);
            if next > through {
                break;
            }
            if next > as_of {
                items.push(Item { date: next, amount });
            }
            k += 1;
        }
        if items.is_empty() {
            continue;
        }
        out.push(ProjectedLine {
            line: expense_line(description),
            amount: items.iter().map(|i| i.amount).sum(),
            basis: format!(
                "{} × {cadence} `{description}` {} ({}) — {n} rows in the ledger, the latest {}",
                items.len(),
                amount.money(),
                months_label(&items),
                latest.iso()
            ),
            items,
            source: Source::OwnerLedger,
        });
    }
    out
}

// ------------------------------------------------------------- the loan ledger

/// The interest of the installments due from the captured next due date
/// through `through` (in the tax year), from the loan's amortization; with
/// a `payoff` (a sale), the per-diem interest from the last installment to
/// the payoff too.
fn interest(
    year: u16,
    loan: &LoanFeed,
    through: Ymd,
    payoff: Option<Ymd>,
    notes: &mut Vec<String>,
) -> Option<ProjectedLine> {
    let Some(c) = loan.summary else {
        notes.push(
            "mortgage_interest is not projected: the loan capture carries no loan-summary/v1"
                .into(),
        );
        return None;
    };
    let missing: Vec<&str> = [
        ("principal_balance", c.principal_balance.is_none()),
        ("interest_rate", c.rate.is_none()),
        ("monthly_principal_interest", c.payment.is_none()),
        ("due_date", c.next_due.is_none()),
    ]
    .iter()
    .filter(|(_, gone)| *gone)
    .map(|(k, _)| *k)
    .collect();
    let (Some(balance), Some(rate), Some(payment), Some(next_due)) =
        (c.principal_balance, c.rate, c.payment, c.next_due)
    else {
        notes.push(format!(
            "mortgage_interest is not projected: the loan summary lacks {}, which the \
             amortization needs",
            missing.join(", ")
        ));
        return None;
    };
    if !balance.is_positive() {
        notes.push("the loan's captured balance is zero — no interest is projected".into());
        return None;
    }
    // A payoff before the next installment: no installment is due, but the
    // interest accrued since the last one (which the next would have paid)
    // is paid at the close, per diem.
    if let Some(p) = payoff.filter(|p| *p < next_due) {
        let since = next_due.add_months(-1);
        let days = (p.days() - since.days()).max(0);
        let amount = Amount::from_cents(per_diem(balance, rate).cents() * days);
        if amount.is_zero() {
            return None;
        }
        return Some(ProjectedLine {
            line: "mortgage_interest",
            amount,
            basis: format!(
                "payoff interest {} at the {} close ({days} days per diem on the {} balance at \
                 {} since {}, before the {} installment)",
                amount.money(),
                p.iso(),
                balance.money(),
                percent(rate),
                since.iso(),
                next_due.iso()
            ),
            items: vec![Item { date: p, amount }],
            source: Source::Amortization,
        });
    }
    let mut terms = remaining_loan(balance, rate, payment, next_due, c.maturity);
    terms.payoff = payoff;
    let schedule = match amortize(&terms) {
        Ok(s) => s,
        Err(e) => {
            notes.push(format!(
                "mortgage_interest is not projected: the captured loan does not amortize ({e})"
            ));
            return None;
        }
    };
    let mut installments: Vec<Item> = Vec::new();
    let mut payoff_item: Option<(Item, i64)> = None;
    for row in &schedule.rows {
        if row.due.year != year || row.due > through {
            continue;
        }
        if row.kind == RowKind::Payoff {
            let since = installments.last().map_or(next_due, |i| i.date);
            payoff_item = Some((
                Item {
                    date: row.due,
                    amount: row.interest,
                },
                row.due.days() - since.days(),
            ));
        } else {
            installments.push(Item {
                date: row.due,
                amount: row.interest,
            });
        }
    }
    let mut basis = Vec::new();
    if !installments.is_empty() {
        basis.push(format!(
            "{} installment(s) due {} — the amortization of the {} balance at {} with P&I {} \
             from the {} capture",
            installments.len(),
            installments
                .iter()
                .map(|i| i.date.iso())
                .collect::<Vec<_>>()
                .join(", "),
            balance.money(),
            percent(rate),
            payment.money(),
            loan.as_of.map(Ymd::iso).unwrap_or_default()
        ));
    }
    let mut items = installments;
    if let Some((p, days)) = payoff_item {
        basis.push(format!(
            "payoff interest {} at the {} close ({days} days per diem)",
            p.amount.money(),
            p.date.iso()
        ));
        items.push(p);
    }
    if items.is_empty() {
        return None;
    }
    Some(ProjectedLine {
        line: "mortgage_interest",
        amount: items.iter().map(|i| i.amount).sum(),
        basis: basis.join("; "),
        items,
        source: Source::Amortization,
    })
}

/// The disbursements of `line` in the loan ledgers (the prior year's and
/// this year's), oldest first, as `(date, outflow)`.
fn disbursements(loan: &LoanFeed, line: &str, as_of: Ymd) -> Vec<(Ymd, Amount)> {
    let mut out: Vec<(Ymd, Amount)> = loan
        .prior_rows
        .iter()
        .chain(loan.rows)
        .filter(|r| r.escrow_disbursement && escrow_line(&r.description) == Some(line))
        .filter_map(|r| {
            let d = dated(&r.date)?;
            let outflow = -r.escrow;
            (outflow.is_positive() && d <= as_of).then_some((d, outflow))
        })
        .collect();
    out.sort_by_key(|(d, _)| *d);
    out
}

/// Mortgage insurance: once the loan ledger shows it disbursed monthly (two
/// or more disbursements, the last two 25–35 days apart, the latest within
/// a month and a half of the capture), the latest amount once a month
/// through the end.
fn mortgage_insurance(
    loan: &LoanFeed,
    as_of: Ymd,
    through: Ymd,
    notes: &mut Vec<String>,
) -> Option<ProjectedLine> {
    let history = disbursements(loan, "mortgage_insurance", as_of);
    let (latest, amount) = *history.last()?;
    let monthly = history.len() >= 2 && {
        let gap = latest.days() - history[history.len() - 2].0.days();
        (25..=35).contains(&gap)
    };
    if !monthly || as_of.days() - latest.days() > 46 {
        notes.push(format!(
            "mortgage_insurance is not projected: the loan ledger shows no current monthly \
             disbursement (latest {} on {})",
            amount.money(),
            latest.iso()
        ));
        return None;
    }
    let mut items = Vec::new();
    let mut next = latest.add_months(1);
    while next <= through {
        if next > as_of {
            items.push(Item { date: next, amount });
        }
        next = next.add_months(1);
    }
    if items.is_empty() {
        return None;
    }
    Some(ProjectedLine {
        line: "mortgage_insurance",
        amount: items.iter().map(|i| i.amount).sum(),
        basis: format!(
            "{} × monthly mortgage insurance {} ({}) — the latest disbursement, {}",
            items.len(),
            amount.money(),
            months_label(&items),
            latest.iso()
        ),
        items,
        source: Source::LoanLedger,
    })
}

/// What stands in for an escrow line no ledger disbursement dates.
#[derive(Clone, Copy)]
enum Fallback<'a> {
    /// The prior year's worksheet, if there is one.
    Prior(Option<&'a ScheduleEProperty>),
    /// Nothing: the owner pays the line outside the ledgers (an
    /// `owner_paid` adder carries it), so last year's figure would count
    /// the bill twice.
    PaidOutside,
}

/// The span an escrow line projects over: the household's horizon, the
/// loan capture's date, the property's last projected day and whether
/// that day is a sale's close.
struct Span<'a> {
    h: &'a Horizon,
    as_of: Ymd,
    through: Ymd,
    sale_end: bool,
}

/// A scheduled tax disbursement this many days or fewer after one the loan
/// ledger already shows is that disbursement, paid ahead of its due date
/// (a county's early-payment discount) before the servicer rolled its
/// schedule forward. Installments of one tax fall months apart.
const PAID_AHEAD_DAYS: i64 = 62;

/// What the servicer's escrow schedule says about the year's property tax.
enum Scheduled {
    /// The disbursements it schedules inside the span.
    Line(ProjectedLine),
    /// It schedules none inside the span (the next one falls after it, or
    /// already left escrow): nothing is projected, and nothing older stands
    /// in.
    Nothing,
    /// No schedule, or none that can be read for the span: the ledgers and
    /// the fallbacks decide.
    Undecided,
}

/// The property tax from the servicer's escrow schedule: each escrowed
/// tax's next disbursement dated after the capture and on or before the
/// span's end, on its date and at the servicer's projected amount. A
/// disbursement after the end (the next year's, or one after a sale's
/// close) projects nothing; one dated on or before the capture is past or
/// late, which the loan ledger decides. Not read for a loan the summary says
/// is not escrowed, nor for a tax the owner pays outside escrow: the
/// schedule lists the taxes on the property, escrowed or not.
fn scheduled_tax(
    s: &Span,
    loan: &LoanFeed,
    paid_outside: bool,
    notes: &mut Vec<String>,
) -> Scheduled {
    let Some(schedule) = loan.schedule.filter(|sc| !sc.taxes.is_empty()) else {
        return Scheduled::Undecided;
    };
    if paid_outside {
        notes.push(
            "the servicer's escrow schedule is not read for property_tax: the owner pays it \
             outside escrow (owner_paid.property_tax)"
                .into(),
        );
        return Scheduled::Undecided;
    }
    if schedule.escrowed == Some(false) {
        notes.push(
            "the servicer's escrow schedule is not read for property_tax: the loan summary \
             says the loan is not escrowed"
                .into(),
        );
        return Scheduled::Undecided;
    }
    let paid: Vec<(Ymd, Amount)> = loan
        .rows
        .iter()
        .filter(|r| r.escrow_disbursement && escrow_line(&r.description) == Some("property_tax"))
        .filter_map(|r| {
            let d = dated(&r.date)?;
            let outflow = -r.escrow;
            (outflow.is_positive() && d <= s.as_of).then_some((d, outflow))
        })
        .collect();
    let mut items: Vec<Item> = Vec::new();
    let mut parts: Vec<String> = Vec::new();
    let mut decided = false;
    for t in &schedule.taxes {
        let who = if t.authority.trim().is_empty() {
            "escrowed"
        } else {
            t.authority.trim()
        };
        let (Some(date), Some(amount)) = (t.date, t.amount.filter(|a| a.is_positive())) else {
            notes.push(format!(
                "the escrow schedule's {who} tax row carries no next date or amount — not read"
            ));
            continue;
        };
        if date <= s.as_of {
            notes.push(format!(
                "the escrow schedule's {who} tax disbursement of {} is on or before the {} \
                 capture, so the loan ledger decides",
                date.iso(),
                s.as_of.iso()
            ));
            continue;
        }
        decided = true;
        if date > s.through {
            if date.year == s.h.year {
                notes.push(format!(
                    "property_tax is not projected: the servicer's escrow schedule disburses the \
                     {who} tax {} on {}, after the projection ends {} — the buyer pays it, and \
                     the closing apportionment takes the seller's share (§ 164(d))",
                    amount.money(),
                    date.iso(),
                    s.through.iso()
                ));
            } else {
                notes.push(format!(
                    "property_tax: the servicer's escrow schedule next disburses the {who} tax \
                     on {}, in {} — nothing more is scheduled for {}",
                    date.iso(),
                    date.year,
                    s.h.year
                ));
            }
            continue;
        }
        if let Some((d, a)) = paid
            .iter()
            .find(|(d, _)| *d <= date && date.days() - d.days() <= PAID_AHEAD_DAYS)
        {
            notes.push(format!(
                "the escrow schedule's {who} tax disbursement of {} already left escrow ({} on \
                 {} in the loan ledger) — not projected again",
                date.iso(),
                a.money(),
                d.iso()
            ));
            continue;
        }
        items.push(Item { date, amount });
        parts.push(format!("{who} {} on {}", amount.money(), date.iso()));
    }
    if items.is_empty() {
        return if decided {
            Scheduled::Nothing
        } else {
            Scheduled::Undecided
        };
    }
    items.sort_by_key(|i| i.date);
    Scheduled::Line(ProjectedLine {
        line: "property_tax",
        amount: items.iter().map(|i| i.amount).sum(),
        basis: format!(
            "the next disbursement on the servicer's escrow schedule (the {} loan capture): {}",
            s.as_of.iso(),
            parts.join("; ")
        ),
        items,
        source: Source::EscrowSchedule,
    })
}

/// An annual escrow disbursement (`property_tax` or `insurance`). For
/// `property_tax`, the servicer's escrow schedule first ([`scheduled_tax`]).
/// Then the most recent disbursement in the loan ledgers, expected again
/// twelve months later; with none, for `property_tax` the prior year's Form
/// 1098 box 10, then the `fallback` — the prior year's worksheet figure
/// (both undated: taken as due by the end, so never against a sale's
/// close); with none of them, nothing — said so. A line the owner pays
/// outside escrow takes nothing from the schedule, the 1098 or the prior
/// worksheet. `wants_prior_1098` is set when the 1098 would be read and the
/// feed carries none.
fn escrow(
    s: &Span,
    line: &'static str,
    loan: &LoanFeed,
    fallback: Fallback,
    notes: &mut Vec<String>,
    wants_prior_1098: &mut bool,
) -> Option<ProjectedLine> {
    let (h, as_of, through, sale_end) = (s.h, s.as_of, s.through, s.sale_end);
    let paid_outside = matches!(fallback, Fallback::PaidOutside);
    let tax = line == "property_tax";
    if tax {
        match scheduled_tax(s, loan, paid_outside, notes) {
            Scheduled::Line(l) => return Some(l),
            Scheduled::Nothing => return None,
            Scheduled::Undecided => {}
        }
    }
    let history = disbursements(loan, line, as_of);
    if let Some(&(latest, _)) = history.last() {
        // One disbursement can post as several rows (a county and a city
        // tax): the rows within a month of the latest are one.
        let amount: Amount = history
            .iter()
            .filter(|(d, _)| latest.days() - d.days() <= 31)
            .map(|(_, a)| *a)
            .sum();
        let next = latest.add_months(12);
        if next > through {
            if next.year == h.year {
                let tail = if tax {
                    "the buyer pays it, and the closing apportionment takes the seller's share \
                     (§ 164(d))"
                } else {
                    "the property is sold by then, so the seller pays no renewal"
                };
                notes.push(format!(
                    "{line} is not projected: its next disbursement (expected {}, a year after \
                     {}) falls after the projection ends {} — {tail}",
                    next.iso(),
                    latest.iso(),
                    through.iso()
                ));
            }
            return None;
        }
        let (date, late) = if next <= as_of {
            (plus_days(as_of, 1), true)
        } else {
            (next, false)
        };
        let mut basis = format!(
            "the {} disbursement expected a year after the {} one of {} in the loan ledger",
            month_name(next.month),
            latest.iso(),
            amount.money()
        );
        if late {
            basis.push_str(&format!(
                " (expected {}; not posted by the {} capture)",
                next.iso(),
                as_of.iso()
            ));
        }
        return Some(ProjectedLine {
            line,
            amount,
            basis,
            items: vec![Item { date, amount }],
            source: Source::LoanLedger,
        });
    }
    if tax && !paid_outside {
        match loan.prior_1098 {
            Some(f) if f.real_estate_taxes.is_positive() => {
                if sale_end {
                    notes.push(format!(
                        "property_tax is not projected: no disbursement in the loan ledgers or \
                         on the escrow schedule dates it, so the {} Form 1098 box 10 {} cannot \
                         be placed before the {} close — the closing apportionment takes the \
                         seller's share of it",
                        f.year,
                        f.real_estate_taxes.money(),
                        through.iso()
                    ));
                    return None;
                }
                return Some(ProjectedLine {
                    line,
                    amount: f.real_estate_taxes,
                    basis: format!(
                        "the {} Form 1098 box 10, real estate taxes paid from escrow, {} ({}) — \
                         no disbursement in the loan ledgers or on the servicer's escrow \
                         schedule dates this year's, so it is assumed paid again by {}",
                        f.year,
                        f.real_estate_taxes.money(),
                        f.path,
                        through.iso()
                    ),
                    items: vec![Item {
                        date: through,
                        amount: f.real_estate_taxes,
                    }],
                    source: Source::Form1098,
                });
            }
            Some(_) => {}
            None => *wants_prior_1098 |= !sale_end,
        }
    }
    let prior = match fallback {
        Fallback::PaidOutside => {
            notes.push(format!(
                "{line} is not projected: no disbursement in the loan ledgers, and the owner \
                 pays it outside them (owner_paid.{line}) — taken as entered"
            ));
            return None;
        }
        Fallback::Prior(prior) => prior,
    };
    let prior_figure = prior.map_or(Amount::ZERO, |p| p.line(line));
    if prior_figure.is_positive() {
        if sale_end {
            let tail = if tax {
                " — the closing apportionment takes the seller's share of it"
            } else {
                ""
            };
            notes.push(format!(
                "{line} is not projected: no disbursement in the loan ledgers dates it, so the \
                 {} worksheet's {} cannot be placed before the {} close{tail}",
                h.year - 1,
                prior_figure.money(),
                through.iso()
            ));
            return None;
        }
        return Some(ProjectedLine {
            line,
            amount: prior_figure,
            basis: format!(
                "the {} worksheet's {line} {} — no disbursement in the loan ledgers dates it, \
                 so it is taken as due by {}",
                h.year - 1,
                prior_figure.money(),
                through.iso()
            ),
            items: vec![Item {
                date: through,
                amount: prior_figure,
            }],
            source: Source::PriorWorksheet,
        });
    }
    let prior_year = h.year - 1;
    if tax {
        let schedule = if loan.schedule.is_some() {
            "none on the servicer's escrow schedule"
        } else {
            "no escrow schedule in the loan capture (`tax pull --provider pmac` captures it)"
        };
        notes.push(format!(
            "{line} is not projected: no prior {line} disbursement in the loan ledgers (this \
             year's or a stored {prior_year} capture), {schedule}, no {prior_year} Form 1098 box \
             10 and no {prior_year} worksheet figure — the line stays at its year-to-date actual"
        ));
    } else {
        notes.push(format!(
            "{line} is not projected: no prior {line} disbursement in the loan ledgers (this \
             year's or a stored {prior_year} capture) and no {prior_year} worksheet figure — the \
             line stays at its year-to-date actual"
        ));
    }
    None
}

// ------------------------------------------------------------- the closing statement

/// At a sale's close (the horizon's, or a `property-sold` fact's): the
/// § 164(d) split of the year's property tax and the closing month's rent
/// ([`super::closing`]), read from the same ledgers and the lines projected
/// to the close.
fn closing_prorations(
    h: &Horizon,
    close: Ymd,
    feed: &PropertyFeed,
    lines: &[ProjectedLine],
    notes: &mut Vec<String>,
    wants_prior_1098: &mut bool,
) -> PropertyClosing {
    let tax = match &feed.loan {
        None => {
            notes.push(
                "no loan ledger feeds this worksheet, so property_tax is a hand line: the \
                 seller's § 164(d) share of the year's tax (January 1 to the day before the \
                 close) is the owner's to enter"
                    .into(),
            );
            None
        }
        Some(loan) => apportion_tax(h, close, loan, feed, lines, notes, wants_prior_1098),
    };
    PropertyClosing {
        property: String::new(),
        tax,
        rent: close_month_rent(close, feed, lines, notes),
        rent_on_worksheet: false,
    }
}

/// This year's property-tax disbursements in the loan ledger on or before
/// the close, as `(date, outflow, description)`.
fn paid_by_close<'a>(loan: &LoanFeed<'a>, year: u16, close: Ymd) -> Vec<(Ymd, Amount, &'a str)> {
    loan.rows
        .iter()
        .filter(|r| r.escrow_disbursement && escrow_line(&r.description) == Some("property_tax"))
        .filter_map(|r| {
            let d = dated(&r.date)?;
            let outflow = -r.escrow;
            (outflow.is_positive() && d.year == year && d <= close).then_some((
                d,
                outflow,
                r.description.as_str(),
            ))
        })
        .collect()
}

/// The year's property-tax bills, each placed at the close: paid by then
/// (the ledger's disbursements, the projected ones), paid after it (the
/// escrow schedule's, or the ledger's a year on), or — with neither — the
/// undated prior-year figure (the Form 1098 box 10, else the worksheet).
/// Split under § 164(d). `None` when the owner pays the tax outside escrow
/// or nothing sizes the bill, each said so.
fn apportion_tax(
    h: &Horizon,
    close: Ymd,
    loan: &LoanFeed,
    feed: &PropertyFeed,
    lines: &[ProjectedLine],
    notes: &mut Vec<String>,
    wants_prior_1098: &mut bool,
) -> Option<TaxApportionment> {
    if feed.owner_paid.is_some_and(|o| !o.property_tax.is_zero()) {
        notes.push(
            "the property tax is not apportioned: the owner pays it outside escrow \
             (owner_paid.property_tax), so no ledger sizes the year's bill — the adder should \
             carry the seller's § 164(d) share (January 1 to the day before the close)"
                .into(),
        );
        return None;
    }
    let paid = paid_by_close(loan, h.year, close);
    let mut bills: Vec<Bill> = paid
        .iter()
        .map(|(d, amount, description)| Bill {
            label: format!("`{description}` disbursed {} (loan ledger)", d.iso()),
            date: Some(*d),
            amount: *amount,
            status: BillStatus::Paid,
            source: Source::LoanLedger.as_str().into(),
        })
        .collect();
    let projected: Vec<&ProjectedLine> = lines
        .iter()
        .filter(|l| l.line == "property_tax" && l.source != Source::Closing)
        .collect();
    for l in &projected {
        bills.extend(l.items.iter().map(|i| Bill {
            label: format!("projected for {} ({})", i.date.iso(), l.source.as_str()),
            date: Some(i.date),
            amount: i.amount,
            status: BillStatus::Paid,
            source: l.source.as_str().into(),
        }));
    }
    bills.extend(due_after_close(
        h,
        close,
        loan,
        &paid,
        !projected.is_empty(),
        notes,
    ));
    if bills.is_empty() {
        match loan.prior_1098 {
            Some(f) if f.real_estate_taxes.is_positive() => bills.push(Bill {
                label: format!("the {} Form 1098 box 10 ({})", f.year, f.path),
                date: None,
                amount: f.real_estate_taxes,
                status: BillStatus::Unknown,
                source: Source::Form1098.as_str().into(),
            }),
            Some(_) => {}
            None => *wants_prior_1098 = true,
        }
    }
    if bills.is_empty() {
        let prior = feed.prior.map_or(Amount::ZERO, |p| p.property_tax);
        if prior.is_positive() {
            bills.push(Bill {
                label: format!("the {} worksheet's property_tax", h.year - 1),
                date: None,
                amount: prior,
                status: BillStatus::Unknown,
                source: Source::PriorWorksheet.as_str().into(),
            });
        }
    }
    if bills.is_empty() {
        notes.push(format!(
            "the {} property tax is not apportioned: no disbursement in the loan ledgers or on \
             the escrow schedule, no {} Form 1098 box 10 and no {} worksheet figure sizes the \
             year's bill — the seller's § 164(d) share (January 1 to the day before the close) \
             is the owner's to enter",
            h.year,
            h.year - 1,
            h.year - 1
        ));
        return None;
    }
    Some(TaxApportionment::new(close, bills))
}

/// The year's property-tax bills disbursed after the close: the buyer's to
/// pay. The servicer's escrow schedule decides when it schedules anything
/// after the capture (each tax dated after the close in the year, not
/// already paid ahead); else the latest disbursement in the ledgers, a year
/// on, when that falls in the year and no disbursement of this year's is
/// paid or projected. One expected by the close that a capture on or after
/// the close does not show was unpaid at the close.
fn due_after_close(
    h: &Horizon,
    close: Ymd,
    loan: &LoanFeed,
    paid: &[(Ymd, Amount, &str)],
    projected: bool,
    notes: &mut Vec<String>,
) -> Vec<Bill> {
    if let Some(schedule) = loan
        .schedule
        .filter(|s| !s.taxes.is_empty() && s.escrowed != Some(false))
    {
        let mut decided = false;
        let mut out = Vec::new();
        for t in &schedule.taxes {
            let (Some(date), Some(amount)) = (t.date, t.amount.filter(|a| a.is_positive())) else {
                continue;
            };
            if loan.as_of.is_some_and(|a| date <= a) {
                continue;
            }
            decided = true;
            let paid_ahead = paid
                .iter()
                .any(|(d, _, _)| *d <= date && date.days() - d.days() <= PAID_AHEAD_DAYS);
            if date <= close || date.year != h.year || paid_ahead {
                continue;
            }
            let who = if t.authority.trim().is_empty() {
                "escrowed"
            } else {
                t.authority.trim()
            };
            out.push(Bill {
                label: format!("{who} tax scheduled for {} (escrow schedule)", date.iso()),
                date: Some(date),
                amount,
                status: BillStatus::Due,
                source: Source::EscrowSchedule.as_str().into(),
            });
        }
        if decided {
            return out;
        }
    }
    if !paid.is_empty() || projected {
        return Vec::new();
    }
    let history = disbursements(loan, "property_tax", loan.as_of.unwrap_or(close));
    let Some(&(latest, _)) = history.last() else {
        return Vec::new();
    };
    if latest.year >= h.year {
        return Vec::new();
    }
    let amount: Amount = history
        .iter()
        .filter(|(d, _)| latest.days() - d.days() <= 31)
        .map(|(_, a)| *a)
        .sum();
    let next = latest.add_months(12);
    if next.year != h.year {
        return Vec::new();
    }
    let (label, status) = if next > close {
        (
            format!(
                "expected {}, a year after the {} disbursement (loan ledger)",
                next.iso(),
                latest.iso()
            ),
            BillStatus::Due,
        )
    } else if loan.as_of.is_some_and(|a| a >= close) {
        notes.push(format!(
            "the property tax expected {} (a year after {}) is not in the loan ledger captured \
             {}, on or after the close — taken as unpaid at the close",
            next.iso(),
            latest.iso(),
            loan.as_of.map(Ymd::iso).unwrap_or_default()
        ));
        (
            format!(
                "expected {}, a year after the {} disbursement, and not paid by the close (loan \
                 ledger)",
                next.iso(),
                latest.iso()
            ),
            BillStatus::Due,
        )
    } else {
        // Expected between the capture and the close, and nothing
        // projected it (the year has ended): who paid it is not known.
        (
            format!(
                "expected {}, a year after the {} disbursement, after the loan capture — not \
                 known whether paid by the close (loan ledger)",
                next.iso(),
                latest.iso()
            ),
            BillStatus::Unknown,
        )
    };
    vec![Bill {
        label,
        date: Some(next),
        amount,
        status,
        source: Source::LoanLedger.as_str().into(),
    }]
}

/// The closing month's rent — received in the owner ledger, or projected —
/// prorated for the buyer's days from the close; the statement's figure
/// wins when given.
fn close_month_rent(
    close: Ymd,
    feed: &PropertyFeed,
    lines: &[ProjectedLine],
    notes: &mut Vec<String>,
) -> Option<RentProration> {
    let in_month = |d: Ymd| d.year == close.year && d.month == close.month;
    let received: Amount = feed
        .owner_rows
        .iter()
        .filter(|r| r.kind == OwnerRowKind::CashIn && is_rent(&r.description))
        .filter(|r| dated(&r.date).is_some_and(in_month))
        .map(|r| r.amount)
        .sum();
    let projected: Amount = lines
        .iter()
        .filter(|l| l.line == "rents")
        .flat_map(|l| &l.items)
        .filter(|i| in_month(i.date))
        .map(|i| i.amount)
        .sum();
    let rent = RentProration::new(close, received + projected, feed.stated_rent_credit);
    if rent.is_none() {
        let stated = feed.stated_rent_credit.map_or(String::new(), |s| {
            format!(
                " (the settlement statement's {} rent credit lowers the cash at close, not this \
                 worksheet)",
                s.money()
            )
        });
        notes.push(format!(
            "no rent is received or projected for {} {}, so none comes off the rents line at \
             the close{stated}",
            month_name(close.month),
            close.year
        ));
    }
    rent
}

/// The closing prorations' worksheet effects, dated the close: the
/// property tax to the seller's share, the rent less the buyer's days.
fn closing_lines(c: &PropertyClosing, close: Ymd) -> Vec<ProjectedLine> {
    let line = |line: &'static str, amount: Amount, basis: String| ProjectedLine {
        line,
        amount,
        basis,
        items: vec![Item {
            date: close,
            amount,
        }],
        source: Source::Closing,
    };
    let mut out = Vec::new();
    if let Some(t) = &c.tax {
        out.push(line("property_tax", t.adjustment(), t.basis()));
    }
    if let Some(r) = &c.rent {
        out.push(line("rents", -r.credit(), r.basis()));
    }
    out
}

// ------------------------------------------------------------- applying it

/// A projected line not added to a stored worksheet, and why.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Held {
    pub line: &'static str,
    pub reason: String,
}

/// What [`apply`] added to one stored worksheet.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Applied {
    /// `(line, the line before, the amount added)`.
    pub added: Vec<(&'static str, Amount, Amount)>,
    pub held: Vec<Held>,
}

impl Applied {
    #[cfg(test)]
    pub fn lines(&self) -> Vec<&'static str> {
        self.added.iter().map(|(l, _, _)| *l).collect()
    }
}

/// Add the projection to a stored worksheet, line by line, where the stored
/// line is exactly what the captured ledgers sum to (`expected`, the
/// assembler's candidate, scaled to a spouse block's part). A line that
/// differs was edited by the owner, or was not refreshed from these
/// captures: its coverage is unknown, so the projection is held. A line
/// projected twice (the projection and a closing proration) is added as one
/// sum. `scale` maps a whole-property amount to this worksheet's part.
pub fn apply(
    p: &PropertyProjection,
    stored: &mut ScheduleEProperty,
    expected: &ScheduleEProperty,
    scale: &dyn Fn(Amount) -> Amount,
) -> Applied {
    let mut out = Applied::default();
    let mut names: Vec<&'static str> = Vec::new();
    for l in &p.lines {
        if !names.contains(&l.line) {
            names.push(l.line);
        }
    }
    for name in names {
        let (have, want) = (stored.line(name), expected.line(name));
        if have != want {
            out.held.push(Held {
                line: name,
                reason: format!(
                    "{name} holds {} but the captured ledgers sum to {} (an owner edit, or a \
                     pull that did not land) — its coverage is unknown, so nothing is added",
                    have.money(),
                    want.money()
                ),
            });
            continue;
        }
        let total: Amount = p
            .lines
            .iter()
            .filter(|l| l.line == name)
            .map(|l| l.amount)
            .sum();
        let add = scale(total);
        if add.is_zero() {
            continue;
        }
        if let Some(slot) = stored.line_mut(name) {
            *slot += add;
            out.added.push((name, have, add));
        }
    }
    out
}

/// The projected net dated inside `[start, end]` (ISO dates): rent in,
/// every other line out — the part of the projection a part-year residency
/// window (the MA layer) receives. It takes every projected line, including
/// one [`apply`] held on a worksheet: the pull derives `ma.schedule_e_net`
/// from the ledger rows themselves, never from the worksheet lines, so an
/// owner's edit to a worksheet line does not change what the ledgers say
/// for the window.
pub fn net_within(p: &PropertyProjection, start: &str, end: &str) -> Amount {
    p.lines
        .iter()
        .map(|l| {
            let inside: Amount = l
                .items
                .iter()
                .filter(|i| {
                    let d = i.date.iso();
                    d.as_str() >= start && d.as_str() <= end
                })
                .map(|i| i.amount)
                .sum();
            if l.line == ScheduleEProperty::INCOME_LINE {
                inside
            } else {
                -inside
            }
        })
        .sum()
}

// ------------------------------------------------------------- landing on the scenario

/// A recorded fact that can end part of a property's projection — a
/// `lease-end` (`kind`) stops its rent, a `property-sold` stops it all —
/// typed by the caller from the facts store.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RecordedStop {
    pub id: String,
    pub kind: &'static str,
    /// The property the fact names (`--subject`).
    pub subject: Option<String>,
    pub date: Ymd,
}

/// The MA layer's residency window, as the caller resolved it for a
/// scenario with an `ma` block.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MaWindow {
    /// `ma.schedule_e_net` was not derived by `tax pull` from the dated
    /// ledger rows (a hand figure): its coverage is unknown.
    NotDerived,
    /// The window could not be resolved; the reason.
    Unresolved(String),
    Resolved(Window),
}

/// Everything [`land`] reads besides the scenario: the year's ledgers as the
/// fill routed them, the capture dates, the loan summary, the prior year's
/// loan ledger and worksheets, the year's stop facts, and the MA window.
#[derive(Debug, Clone)]
pub struct ProjectionInputs<'a> {
    pub ledgers: &'a [PropertyLedger],
    pub owner_as_of: Option<Ymd>,
    pub loan_as_of: Option<Ymd>,
    pub summary: Option<&'a CapturedLoan>,
    /// The servicer's escrow schedule from the loan capture.
    pub schedule: Option<&'a EscrowSchedule>,
    /// The prior year's Form 1098 box 10 from the loan's servicer — read
    /// by the caller only when a first landing asks for it
    /// ([`Landing::wants_prior_1098`]).
    pub prior_1098: Option<&'a PriorForm1098>,
    pub prior_rows: &'a [LoanRow],
    pub prior_worksheets: &'a [ScheduleEProperty],
    pub lease_ends: &'a [RecordedStop],
    pub sales: &'a [RecordedStop],
    /// `None` without an `ma` block.
    pub ma_window: Option<MaWindow>,
}

/// What the projection added, worksheet by worksheet: `(spouse block —
/// `None` for the top level, worksheet index, line, amount)` — so a
/// surface that rebuilds the year's figures from the raw file (the sale
/// comparison's one-off scaler) adds the same projection to them.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Additions(Vec<(Option<Side>, usize, &'static str, Amount)>);

impl Additions {
    /// Add the projection to a scenario read from the same file — one whose
    /// worksheets sit where the projected one's do.
    pub fn apply_to(&self, s: &mut Scenario) {
        for (side, index, line, amount) in &self.0 {
            if let Some(slot) = worksheets_mut(s, *side)
                .and_then(|w| w.get_mut(*index))
                .and_then(|w| w.line_mut(line))
            {
                *slot += *amount;
            }
        }
    }

    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }
}

/// One stored worksheet the projection landed on.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WorksheetLanding {
    /// `None` for the top level.
    pub side: Option<Side>,
    pub index: usize,
    /// Its position in `effective_figures().schedule_e` — the estimate
    /// DTO's `income.rental[]` index — when the effective figures read it.
    pub effective_index: Option<usize>,
    pub before: ScheduleEProperty,
    pub after: ScheduleEProperty,
    pub applied: Applied,
}

impl WorksheetLanding {
    pub fn path(&self) -> String {
        match self.side {
            Some(s) => format!("filing_split.{}.schedule_e[{}]", s.key(), self.index),
            None => format!("schedule_e[{}]", self.index),
        }
    }
}

/// One property's projection and where it landed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PropertyLanding {
    pub key: Option<String>,
    /// The ledger's label for the property.
    pub property: String,
    /// `None` when its ledgers do not assemble (the notes say why).
    pub projection: Option<PropertyProjection>,
    pub worksheets: Vec<WorksheetLanding>,
    pub notes: Vec<String>,
}

/// What the MA layer received.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MaLanding {
    /// `(start, end)` of the residency window, when resolved.
    pub window: Option<(String, String)>,
    pub actual: Amount,
    pub projected: Amount,
    pub note: String,
}

/// The projection landed on a copy of the scenario.
#[derive(Debug, Clone)]
pub struct Landing {
    /// The projected copy. At a sale's close its `rental_sale` carries
    /// what the projection computed for the closing statement
    /// (`computed_closing`), as its worksheets carry the
    /// additions, so every engine run on the copy settles the same sale.
    pub scenario: Scenario,
    pub additions: Additions,
    pub properties: Vec<PropertyLanding>,
    pub ma: Option<MaLanding>,
}

impl Landing {
    /// Did any worksheet take any line?
    pub fn added(&self) -> bool {
        !self.additions.is_empty()
    }

    /// Would a property's `property_tax` read the prior year's Form 1098,
    /// which the inputs did not carry? The caller reads the filed document
    /// and lands again.
    pub fn wants_prior_1098(&self) -> bool {
        self.properties
            .iter()
            .filter_map(|p| p.projection.as_ref())
            .any(|p| p.wants_prior_1098)
    }
}

/// The split-only reading `Scenario::effective_figures` makes: the top-level
/// figures are empty and the spouse blocks are the household.
fn split_only(s: &Scenario) -> bool {
    s.filing_split.is_some() && s.figures.is_empty()
}

fn worksheets_mut(s: &mut Scenario, side: Option<Side>) -> Option<&mut Vec<ScheduleEProperty>> {
    match side {
        None => Some(&mut s.figures.schedule_e),
        Some(side) => s.filing_split.as_mut().map(|f| match side {
            Side::A => &mut f.spouse_a.schedule_e,
            Side::B => &mut f.spouse_b.schedule_e,
        }),
    }
}

fn worksheets(s: &Scenario, side: Option<Side>) -> &[ScheduleEProperty] {
    match side {
        None => &s.figures.schedule_e,
        Some(side) => s.filing_split.as_ref().map_or(&[], |f| match side {
            Side::A => &f.spouse_a.schedule_e,
            Side::B => &f.spouse_b.schedule_e,
        }),
    }
}

/// Where one property's worksheet sits in an array: the one keyed to it,
/// or — for the single-property fill (no key) — the array's only entry.
fn locate(worksheets: &[ScheduleEProperty], key: Option<&str>) -> Option<usize> {
    match key {
        Some(k) => {
            let hits: Vec<usize> = (0..worksheets.len())
                .filter(|i| PropertyKey::same(&worksheets[*i].key, k))
                .collect();
            (hits.len() == 1).then(|| hits[0])
        }
        None => (worksheets.len() == 1).then_some(0),
    }
}

/// The worksheet's position in `effective_figures().schedule_e`: the top
/// level, or on a split-only scenario spouse A's worksheets then spouse B's.
fn effective_index(s: &Scenario, side: Option<Side>, index: usize) -> Option<usize> {
    match (split_only(s), side) {
        (false, None) => Some(index),
        (true, Some(Side::A)) => Some(index),
        (true, Some(Side::B)) => Some(worksheets(s, Some(Side::A)).len() + index),
        _ => None,
    }
}

/// The fact among `facts` naming this property — by a worksheet label,
/// its ledger label or its key. With `fallback` (a household with one
/// rental, and a kind only a rental has — a lease end), the first fact
/// whatever it names, with a note. A `property-sold` fact never falls back:
/// it may be the household's own home.
fn fact_for(
    facts: &[RecordedStop],
    labels: &[&str],
    key: Option<&str>,
    fallback: bool,
    notes: &mut Vec<String>,
) -> Option<Stop> {
    let names = |f: &RecordedStop| {
        let Some(subject) = f.subject.as_deref() else {
            return false;
        };
        labels
            .iter()
            .any(|l| !l.trim().is_empty() && norm(l) == norm(subject))
            || key.is_some_and(|k| PropertyKey::same(k, subject))
    };
    let fact = facts.iter().find(|f| names(f)).or_else(|| {
        let first = fallback.then(|| facts.first()).flatten();
        if let Some(f) = first {
            notes.push(format!(
                "the {} fact `{}` names `{}`, which no worksheet label matches — applied to \
                 the household's one rental",
                f.kind,
                f.id,
                f.subject.as_deref().unwrap_or("")
            ));
        }
        first
    })?;
    Some(Stop {
        date: fact.date,
        fact: fact.id.clone(),
    })
}

/// Project every property of `inputs` over `h` and land each projection on
/// a copy of `scenario`: on the property's top-level worksheet (unless the
/// scenario is split-only) and on each spouse block the fill divided it
/// into, by its taxpayer fraction — a line only where the stored line is
/// what the ledgers sum to ([`apply`]). The MA window, when resolved, takes
/// the projected items dated inside it. Pure.
pub fn land(scenario: &Scenario, inputs: &ProjectionInputs, h: &Horizon) -> Landing {
    let mut out = scenario.clone();
    let mut additions = Additions::default();
    let mut properties: Vec<PropertyLanding> = Vec::new();
    let only_property = inputs.ledgers.len() == 1;
    let sale_close = h.end == End::SaleClose;
    // The settlement statement's rent credit is the sale's: it replaces the
    // computed proration only on the one property closing with it.
    let stated_rent = if sale_close {
        scenario
            .effective_figures()
            .rental_sale
            .as_ref()
            .and_then(|s| s.closing_statement.as_ref())
            .and_then(|c| c.rent_credit_to_buyer)
    } else {
        None
    };
    let mut closings: Vec<PropertyClosing> = Vec::new();
    for ledger in inputs.ledgers {
        let key = ledger.key.as_deref();
        let candidate = match key {
            Some(k) => assemble_property(&PropertyInputs {
                key: k.to_string(),
                inputs: ledger.inputs.clone(),
                loan_fed: ledger.loan_fed,
            }),
            None => assemble(&ledger.inputs),
        };
        let candidate = match candidate {
            Ok(c) => c,
            Err(reasons) => {
                properties.push(PropertyLanding {
                    key: ledger.key.clone(),
                    property: ledger
                        .inputs
                        .owner_rows
                        .first()
                        .map(|r| r.property.clone())
                        .unwrap_or_default(),
                    projection: None,
                    worksheets: Vec::new(),
                    notes: vec![format!(
                        "{}: the ledgers do not assemble ({}) — not projected",
                        key.unwrap_or("the rental"),
                        reasons.join("; ")
                    )],
                });
                continue;
            }
        };
        let whole = &candidate.worksheet;
        let mut notes: Vec<String> = Vec::new();

        // --- the stored worksheets this property's projection lands on.
        let mut targets: Vec<(Option<Side>, usize)> = Vec::new();
        if !split_only(scenario) {
            if let Some(i) = locate(worksheets(scenario, None), key) {
                targets.push((None, i));
            }
        }
        let mut unrouted: Vec<String> = Vec::new();
        for side in Side::BOTH {
            let Some(i) = locate(worksheets(scenario, Some(side)), key) else {
                continue;
            };
            match ledger.fraction {
                Some(f) if holds(f, side) => targets.push((Some(side), i)),
                Some(_) => {}
                None => unrouted.push(format!("filing_split.{}.schedule_e[{i}]", side.key())),
            }
        }

        // --- what it reads besides its rows.
        let labels: Vec<&str> = std::iter::once(whole.property.as_str())
            .chain(
                targets
                    .iter()
                    .map(|(side, i)| worksheets(scenario, *side)[*i].property.as_str()),
            )
            .collect();
        let rent_stop = fact_for(inputs.lease_ends, &labels, key, only_property, &mut notes);
        let sold = fact_for(inputs.sales, &labels, key, false, &mut notes);
        let prior = match key {
            Some(k) => inputs
                .prior_worksheets
                .iter()
                .find(|w| PropertyKey::same(&w.key, k)),
            None if inputs.prior_worksheets.len() == 1 => inputs.prior_worksheets.first(),
            None => None,
        };
        // The out-of-ledger adders of the worksheet the projection lands on
        // first (the top level's, else the first spouse block's).
        let owner_paid = targets
            .first()
            .map(|(side, i)| &worksheets(scenario, *side)[*i].owner_paid);
        let closes_with_sale = sale_close && sold.as_ref().is_none_or(|s| s.date >= h.through);
        let stated_rent_credit = match stated_rent {
            Some(_) if !closes_with_sale => None,
            Some(_) if !only_property => {
                notes.push(
                    "the settlement statement's rent_credit_to_buyer is the sale's, and more \
                     than one property closes with it: it is not placed on one worksheet — \
                     each takes its computed proration, and the cash at close takes the \
                     statement's figure"
                        .into(),
                );
                None
            }
            stated => stated,
        };
        let feed = PropertyFeed {
            owner_rows: &ledger.inputs.owner_rows,
            owner_as_of: inputs.owner_as_of,
            loan: ledger.loan_fed.then(|| LoanFeed {
                rows: &ledger.inputs.loan_rows,
                prior_rows: inputs.prior_rows,
                as_of: inputs.loan_as_of,
                summary: inputs.summary,
                schedule: inputs.schedule,
                prior_1098: inputs.prior_1098,
            }),
            prior,
            owner_paid,
            rent_stop,
            sold,
            stated_rent_credit,
        };
        let p = project(h, &feed);
        notes.extend(p.notes.iter().cloned());
        if !unrouted.is_empty() {
            notes.push(format!(
                "{} is not projected: the fill did not divide this worksheet by ownership (the \
                 rental entities carry no owner), so each spouse's share is unknown — `--split` \
                 compares the projected joint figures with year-to-date spouse blocks",
                unrouted.join(", ")
            ));
        }
        if targets.is_empty() {
            notes.push(format!(
                "no stored worksheet is this property's ({}) — nothing to add the projection to",
                key.map_or_else(
                    || "the one unkeyed worksheet".to_string(),
                    |k| format!("key `{k}`")
                )
            ));
        }

        // --- land it.
        let mut landed: Vec<WorksheetLanding> = Vec::new();
        for (side, index) in targets {
            let share = side.zip(ledger.fraction);
            let expected = match share {
                Some((s, f)) => side_worksheet(whole, f, s),
                None => whole.clone(),
            };
            let scale = |a: Amount| share.map_or(a, |(s, f)| part(a, f, s));
            let Some(stored) = worksheets_mut(&mut out, side).and_then(|w| w.get_mut(index)) else {
                continue;
            };
            let before = stored.clone();
            let applied = apply(&p, stored, &expected, &scale);
            let after = stored.clone();
            additions.0.extend(
                applied
                    .added
                    .iter()
                    .map(|(line, _, amount)| (side, index, *line, *amount)),
            );
            landed.push(WorksheetLanding {
                side,
                index,
                effective_index: effective_index(scenario, side, index),
                before,
                after,
                applied,
            });
        }
        let mut p = p;
        if let Some(c) = p.closing.as_mut() {
            c.property = whole.property.clone();
            // The rent credit is on the worksheet only where every worksheet
            // this property lands on took its rents line.
            c.rent_on_worksheet = c.rent.is_some()
                && !landed.is_empty()
                && landed
                    .iter()
                    .all(|w| !w.applied.held.iter().any(|h| h.line == "rents"));
            if closes_with_sale {
                closings.push(c.clone());
            }
        }
        properties.push(PropertyLanding {
            key: ledger.key.clone(),
            property: whole.property.clone(),
            projection: Some(p),
            worksheets: landed,
            notes,
        });
    }

    let closing = sale_close.then_some(Computed {
        close: h.through,
        properties: closings,
    });
    for sale in sales_mut(&mut out) {
        sale.computed_closing = closing.clone();
    }
    let ma = land_ma(&mut out, scenario, inputs.ma_window.as_ref(), &properties);
    Landing {
        scenario: out,
        additions,
        properties,
        ma,
    }
}

/// Every `rental_sale` block of the scenario: the top level's and a spouse
/// block's (one sale, entered on one side).
fn sales_mut(s: &mut Scenario) -> Vec<&mut RentalSale> {
    let mut out: Vec<&mut RentalSale> = s.figures.rental_sale.iter_mut().collect();
    if let Some(split) = s.filing_split.as_mut() {
        out.extend(split.spouse_a.rental_sale.iter_mut());
        out.extend(split.spouse_b.rental_sale.iter_mut());
    }
    out
}

/// The MA layer's share: the projected items dated inside the residency
/// window join `ma.schedule_e_net` when the pull derived it from the
/// ledgers' dated rows. `None` without an `ma` block.
fn land_ma(
    out: &mut Scenario,
    scenario: &Scenario,
    window: Option<&MaWindow>,
    properties: &[PropertyLanding],
) -> Option<MaLanding> {
    let actual = scenario.ma.as_ref()?.schedule_e_net;
    let unchanged = |note: String| MaLanding {
        window: None,
        actual,
        projected: Amount::ZERO,
        note,
    };
    let w =
        match window? {
            MaWindow::NotDerived => return Some(unchanged(
                "ma.schedule_e_net was not derived by `tax pull` from the dated ledger rows, so \
                 its coverage is unknown and nothing is added"
                    .into(),
            )),
            MaWindow::Unresolved(why) => {
                return Some(unchanged(format!(
                    "the residency window is not resolved ({why}), so nothing is added"
                )))
            }
            MaWindow::Resolved(w) => w,
        };
    let projected: Amount = properties
        .iter()
        .filter_map(|p| p.projection.as_ref())
        .map(|p| net_within(p, &w.start, &w.end))
        .sum();
    if let Some(m) = out.ma.as_mut() {
        m.schedule_e_net += projected;
    }
    Some(MaLanding {
        window: Some((w.start.clone(), w.end.clone())),
        actual,
        projected,
        note: if projected.is_zero() {
            "no projected item falls inside the residency window".into()
        } else {
            "the projected items dated inside the residency window join the ledgers' dated net"
                .into()
        },
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ymd(s: &str) -> Ymd {
        Ymd::parse(s).unwrap()
    }

    fn dollars(d: i64) -> Amount {
        Amount::from_dollars(d)
    }

    fn owner(date: &str, kind: OwnerRowKind, description: &str, d: i64) -> OwnerRow {
        OwnerRow {
            date: date.into(),
            kind,
            description: description.into(),
            property_id: "1".into(),
            property: "Sample St 100".into(),
            amount: dollars(d),
        }
    }

    fn payment(date: &str, interest: i64) -> LoanRow {
        LoanRow {
            date: date.into(),
            escrow_disbursement: false,
            description: "Payment".into(),
            interest: dollars(interest),
            escrow: dollars(300),
        }
    }

    fn disbursed(date: &str, description: &str, d: i64) -> LoanRow {
        LoanRow {
            date: date.into(),
            escrow_disbursement: true,
            description: description.into(),
            interest: Amount::ZERO,
            escrow: dollars(-d),
        }
    }

    /// January through October of a $2,000 rent, a 10% management fee, a
    /// monthly $50 lawn service, and the month's owner draw.
    fn owner_ledger() -> Vec<OwnerRow> {
        let mut rows = Vec::new();
        for m in 1..=10 {
            let day = |d: u8| format!("2026-{m:02}-{d:02}");
            rows.push(owner(&day(1), OwnerRowKind::CashIn, "Rent Income", 2_000));
            rows.push(owner(
                &day(10),
                OwnerRowKind::CashOut,
                &format!("Management Fees for {m:02}/2026"),
                200,
            ));
            rows.push(owner(&day(12), OwnerRowKind::CashOut, "Lawn service", 50));
            rows.push(owner(
                &day(15),
                OwnerRowKind::Disbursement,
                "Owner payment",
                1_750,
            ));
        }
        rows
    }

    /// Ten payments, monthly mortgage insurance, the spring insurance
    /// premium. No property tax this year: it leaves escrow in November.
    fn loan_ledger() -> Vec<LoanRow> {
        let mut rows = Vec::new();
        for m in 1..=10 {
            rows.push(payment(&format!("2026-{m:02}-01"), 900));
            rows.push(disbursed(
                &format!("2026-{m:02}-08"),
                "Mortgage Insurance Disbursement",
                100,
            ));
        }
        rows.push(disbursed(
            "2026-04-20",
            "Homeowners Insurance Premium",
            1_800,
        ));
        rows
    }

    /// Last year's capture: the November county tax.
    fn prior_ledger() -> Vec<LoanRow> {
        vec![
            disbursed("2025-04-21", "Homeowners Insurance Premium", 1_700),
            disbursed("2025-11-20", "County Taxes", 4_100),
        ]
    }

    fn summary() -> CapturedLoan {
        CapturedLoan {
            provider: "pmac".into(),
            as_of: Some(ymd("2026-10-15")),
            principal_balance: Amount::parse("180000.00").ok(),
            rate: Rate::from_percent_str("6.000%").ok(),
            payment: Amount::parse("1200.00").ok(),
            next_due: Some(ymd("2026-11-01")),
            maturity: Some(ymd("2053-06-01")),
            ..CapturedLoan::default()
        }
    }

    fn year_end() -> Horizon {
        horizon(2026, ymd("2026-10-26"), false, None).unwrap()
    }

    struct Fixture {
        owner: Vec<OwnerRow>,
        loan: Vec<LoanRow>,
        prior: Vec<LoanRow>,
        summary: CapturedLoan,
        schedule: Option<EscrowSchedule>,
        prior_1098: Option<PriorForm1098>,
    }

    impl Fixture {
        fn new() -> Self {
            Fixture {
                owner: owner_ledger(),
                loan: loan_ledger(),
                prior: prior_ledger(),
                summary: summary(),
                schedule: None,
                prior_1098: None,
            }
        }

        fn feed(&self) -> PropertyFeed<'_> {
            PropertyFeed {
                owner_rows: &self.owner,
                owner_as_of: Some(ymd("2026-10-15")),
                loan: Some(LoanFeed {
                    rows: &self.loan,
                    prior_rows: &self.prior,
                    as_of: Some(ymd("2026-10-15")),
                    summary: Some(&self.summary),
                    schedule: self.schedule.as_ref(),
                    prior_1098: self.prior_1098.as_ref(),
                }),
                prior: None,
                owner_paid: None,
                rent_stop: None,
                sold: None,
                stated_rent_credit: None,
            }
        }
    }

    fn amount(p: &PropertyProjection, line: &str) -> Amount {
        p.line(line).map_or(Amount::ZERO, |l| l.amount)
    }

    fn dates(p: &PropertyProjection, line: &str) -> Vec<String> {
        p.line(line)
            .map(|l| l.items.iter().map(|i| i.date.iso()).collect())
            .unwrap_or_default()
    }

    #[test]
    fn a_mid_october_capture_projects_november_and_december() {
        let f = Fixture::new();
        let p = project(&year_end(), &f.feed());
        assert_eq!(p.through, ymd("2026-12-31"));

        // Rent: October's posted, so Nov and Dec at the recurring $2,000.
        assert_eq!(amount(&p, "rents"), dollars(4_000));
        assert_eq!(dates(&p, "rents"), ["2026-11-01", "2026-12-01"]);
        assert!(p.line("rents").unwrap().basis.contains("2 × monthly rent"));
        // Management at the ledger's own 10%.
        assert_eq!(amount(&p, "management"), dollars(400));
        assert!(p.line("management").unwrap().basis.starts_with("10%"));
        // The monthly lawn service recurs on the 12th.
        assert_eq!(amount(&p, "repairs"), dollars(100));
        assert_eq!(dates(&p, "repairs"), ["2026-11-12", "2026-12-12"]);

        // Interest: the Nov and Dec installments of the amortization —
        // 180,000 × 6% ÷ 12 = 900.00, then on 180,000 − 300 = 179,700.
        assert_eq!(dates(&p, "mortgage_interest"), ["2026-11-01", "2026-12-01"]);
        assert_eq!(
            amount(&p, "mortgage_interest"),
            Amount::parse("1798.50").unwrap()
        );
        // Mortgage insurance monthly from the latest (Oct 8).
        assert_eq!(
            dates(&p, "mortgage_insurance"),
            ["2026-11-08", "2026-12-08"]
        );
        assert_eq!(amount(&p, "mortgage_insurance"), dollars(200));
        // The November county tax, a year after last year's.
        assert_eq!(amount(&p, "property_tax"), dollars(4_100));
        assert_eq!(dates(&p, "property_tax"), ["2026-11-20"]);
        assert!(p
            .line("property_tax")
            .unwrap()
            .basis
            .contains("Nov disbursement"));
        // Insurance already renewed in April: nothing more this year.
        assert!(p.line("insurance").is_none());
        assert!(p.notes.iter().any(|n| n.contains("hoa, maintenance")));
    }

    #[test]
    fn a_sale_close_stops_the_projection_and_pays_off_the_loan() {
        let f = Fixture::new();
        let h = horizon(2026, ymd("2026-10-26"), true, Some(ymd("2026-11-15"))).unwrap();
        assert_eq!(h.end, End::SaleClose);
        let p = project(&h, &f.feed());
        assert_eq!(p.through, ymd("2026-11-15"));
        // November's rent (due the 1st) is in; December's is not.
        assert_eq!(dates(&p, "rents"), ["2026-11-01"]);
        assert_eq!(amount(&p, "management"), dollars(200));
        assert_eq!(dates(&p, "repairs"), ["2026-11-12"]);
        // The November installment, then 14 days of per-diem interest on
        // the 179,700 balance at the close: 29.54 × 14.
        assert_eq!(dates(&p, "mortgage_interest"), ["2026-11-01", "2026-11-15"]);
        assert_eq!(
            amount(&p, "mortgage_interest"),
            Amount::parse("900.00").unwrap() + Amount::parse("413.56").unwrap()
        );
        assert!(p
            .line("mortgage_interest")
            .unwrap()
            .basis
            .contains("payoff interest"));
        assert_eq!(dates(&p, "mortgage_insurance"), ["2026-11-08"]);
        // The county tax would leave escrow after the close.
        assert!(p.line("property_tax").is_none());
        assert!(p
            .notes
            .iter()
            .any(|n| n.contains("property_tax is not projected") && n.contains("2026-11-20")));
    }

    #[test]
    fn a_close_before_the_next_installment_pays_the_accrued_interest() {
        let f = Fixture::new();
        let h = horizon(2026, ymd("2026-10-20"), true, Some(ymd("2026-10-28"))).unwrap();
        let p = project(&h, &f.feed());
        // October's interest since the Oct 1 installment, 27 days at the
        // 180,000 × 6% ÷ 365 = 29.59 per diem.
        assert_eq!(dates(&p, "mortgage_interest"), ["2026-10-28"]);
        assert_eq!(
            amount(&p, "mortgage_interest"),
            Amount::parse("798.93").unwrap()
        );
        assert!(p
            .line("mortgage_interest")
            .unwrap()
            .basis
            .contains("27 days per diem"));
        // No rent falls between the capture and the close.
        assert!(p.line("rents").is_none());
    }

    #[test]
    fn a_past_year_never_projects() {
        assert_eq!(
            horizon(2026, ymd("2027-02-01"), false, None),
            Err(Skip::PastYear)
        );
        // A sale that closed in the year keeps its closing statement's
        // prorations, and nothing else.
        let h = horizon(2026, ymd("2027-02-01"), true, Some(ymd("2026-11-15"))).unwrap();
        assert_eq!(
            (h.through, h.end, h.closing_only),
            (ymd("2026-11-15"), End::SaleClose, true)
        );
        // One closing next year is not this year's.
        assert_eq!(
            horizon(2026, ymd("2027-02-01"), true, Some(ymd("2027-03-01"))),
            Err(Skip::PastYear)
        );
        // Disposed with no date: no end to project to.
        assert_eq!(
            horizon(2026, ymd("2026-10-26"), true, None),
            Err(Skip::NoCloseDate)
        );
        assert!(Skip::PastYear.note(2026).contains("2026 has ended"));
    }

    #[test]
    fn a_missing_prior_escrow_disbursement_leaves_the_line_and_says_so() {
        let mut f = Fixture::new();
        f.prior.clear();
        let p = project(&year_end(), &f.feed());
        assert!(p.line("property_tax").is_none());
        assert!(p.notes.iter().any(|n| n.contains(
            "property_tax is not projected: no prior property_tax disbursement in the loan \
             ledgers"
        ) && n.contains("no escrow schedule in the loan capture")
            && n.contains("no 2025 Form 1098 box 10")
            && n.contains("stays at its year-to-date actual")));
        // Nothing dated it, so the caller may read the prior 1098.
        assert!(p.wants_prior_1098);
        // The other lines still project.
        assert_eq!(amount(&p, "rents"), dollars(4_000));
    }

    fn schedule(rows: &[(&str, &str, i64)]) -> EscrowSchedule {
        EscrowSchedule {
            taxes: rows
                .iter()
                .map(|(who, date, d)| ScheduledTax {
                    authority: (*who).into(),
                    date: Some(ymd(date)),
                    amount: Some(dollars(*d)),
                })
                .collect(),
            escrowed: Some(true),
        }
    }

    fn form_1098(d: i64) -> PriorForm1098 {
        PriorForm1098 {
            year: 2025,
            path: "2025/Mortgages/2025_1098_example-servicer_statement.pdf".into(),
            real_estate_taxes: dollars(d),
        }
    }

    #[test]
    fn the_escrow_schedule_dates_and_sizes_the_property_tax() {
        // The servicer's schedule wins over last year's ledger row: each
        // escrowed tax on its own date, at its projected amount.
        let mut f = Fixture::new();
        f.schedule = Some(schedule(&[
            ("County", "2026-11-02", 4_250),
            ("City", "2026-11-16", 300),
        ]));
        let p = project(&year_end(), &f.feed());
        assert_eq!(amount(&p, "property_tax"), dollars(4_550));
        assert_eq!(dates(&p, "property_tax"), ["2026-11-02", "2026-11-16"]);
        let l = p.line("property_tax").unwrap();
        assert_eq!(l.source, Source::EscrowSchedule);
        assert!(
            l.basis.contains("escrow schedule")
                && l.basis.contains("County $4250.00 on 2026-11-02"),
            "{}",
            l.basis
        );
        assert!(!p.wants_prior_1098);
        // The schedule dates no insurance: April's renewal still decides.
        assert!(p.line("insurance").is_none());

        // The next one in the next year: this year's has gone, so nothing —
        // last year's ledger row does not stand in.
        f.schedule = Some(schedule(&[("County", "2027-11-02", 4_250)]));
        let p = project(&year_end(), &f.feed());
        assert!(p.line("property_tax").is_none());
        assert!(p
            .notes
            .iter()
            .any(|n| n.contains("next disburses the County tax on 2027-11-02")));

        // Dated on or before the capture: past or late — the ledger
        // decides (last year's November 20, a year on).
        f.schedule = Some(schedule(&[("County", "2026-10-01", 4_250)]));
        let p = project(&year_end(), &f.feed());
        assert_eq!(amount(&p, "property_tax"), dollars(4_100));
        assert_eq!(p.line("property_tax").unwrap().source, Source::LoanLedger);
        assert!(p
            .notes
            .iter()
            .any(|n| n.contains("the loan ledger decides")));

        // Paid ahead of its due date while the schedule still shows it:
        // not projected again.
        f.loan.push(disbursed("2026-10-05", "County Taxes", 4_200));
        f.schedule = Some(schedule(&[("County", "2026-11-30", 4_250)]));
        let p = project(&year_end(), &f.feed());
        assert!(p.line("property_tax").is_none());
        assert!(p.notes.iter().any(|n| n.contains("already left escrow")));
    }

    #[test]
    fn a_sale_close_before_the_scheduled_disbursement_projects_no_tax() {
        let mut f = Fixture::new();
        f.schedule = Some(schedule(&[("County", "2026-11-20", 4_250)]));
        let h = horizon(2026, ymd("2026-10-26"), true, Some(ymd("2026-11-15"))).unwrap();
        let p = project(&h, &f.feed());
        assert!(p.line("property_tax").is_none());
        assert!(p
            .notes
            .iter()
            .any(|n| n.contains("after the projection ends 2026-11-15") && n.contains("§ 164(d)")));
        // A close after it: the escrow pays it first.
        let h = horizon(2026, ymd("2026-10-26"), true, Some(ymd("2026-12-10"))).unwrap();
        let p = project(&h, &f.feed());
        assert_eq!(dates(&p, "property_tax"), ["2026-11-20"]);
    }

    #[test]
    fn the_prior_1098_stands_in_when_nothing_dates_the_tax() {
        let mut f = Fixture::new();
        f.prior.clear();
        f.prior_1098 = Some(form_1098(4_300));
        let p = project(&year_end(), &f.feed());
        let l = p.line("property_tax").unwrap();
        assert_eq!((l.amount, l.source), (dollars(4_300), Source::Form1098));
        assert_eq!(dates(&p, "property_tax"), ["2026-12-31"]);
        assert!(
            l.basis.contains("2025 Form 1098 box 10")
                && l.basis.contains("2025/Mortgages/")
                && l.basis.contains("assumed paid again by 2026-12-31"),
            "{}",
            l.basis
        );
        assert!(!p.wants_prior_1098);

        // It comes before the prior year's worksheet.
        let prior = ScheduleEProperty {
            property_tax: dollars(3_900),
            ..ScheduleEProperty::default()
        };
        let mut feed = f.feed();
        feed.prior = Some(&prior);
        let p = project(&year_end(), &feed);
        assert_eq!(amount(&p, "property_tax"), dollars(4_300));

        // Undated, it is never placed against a sale's close as a
        // disbursement; the closing apportionment takes the seller's share
        // of it (348 of 365 days: 4,300 × 348 / 365 = 4,099.73) — so with
        // none read, one is asked for.
        let h = horizon(2026, ymd("2026-10-26"), true, Some(ymd("2026-12-15"))).unwrap();
        let p = project(&h, &f.feed());
        assert!(p.line("property_tax").is_none());
        assert!(p.notes.iter().any(
            |n| n.contains("1098 box 10 $4300.00 cannot be placed before the 2026-12-15 close")
        ));
        let closing = p.closing_line("property_tax").unwrap();
        assert_eq!(closing.amount, Amount::parse("4099.73").unwrap());
        assert!(closing.basis.contains("2025 Form 1098 box 10"));
        assert_eq!(
            p.closing.as_ref().unwrap().tax.as_ref().unwrap().bills[0]
                .bill
                .status,
            BillStatus::Unknown
        );
        f.prior_1098 = None;
        assert!(project(&h, &f.feed()).wants_prior_1098);

        // A dated ledger disbursement comes before the 1098.
        f.prior = prior_ledger();
        f.prior_1098 = Some(form_1098(4_300));
        let p = project(&year_end(), &f.feed());
        assert_eq!(p.line("property_tax").unwrap().source, Source::LoanLedger);
    }

    #[test]
    fn a_tax_paid_outside_escrow_takes_nothing_from_the_schedule_or_the_1098() {
        let mut f = Fixture::new();
        f.prior.clear();
        f.schedule = Some(schedule(&[("County", "2026-11-02", 4_250)]));
        f.prior_1098 = Some(form_1098(4_300));
        let paid = OwnerPaid {
            property_tax: dollars(4_000),
            ..OwnerPaid::default()
        };
        let mut feed = f.feed();
        feed.owner_paid = Some(&paid);
        let p = project(&year_end(), &feed);
        assert!(p.line("property_tax").is_none());
        assert!(!p.wants_prior_1098);
        assert!(p.notes.iter().any(|n| n.contains(
            "escrow schedule is not read for property_tax: the owner pays it outside escrow"
        )));

        // A loan the summary says is not escrowed: its schedule is not read.
        let mut s = schedule(&[("County", "2026-11-02", 4_250)]);
        s.escrowed = Some(false);
        f.schedule = Some(s);
        f.prior_1098 = None;
        let p = project(&year_end(), &f.feed());
        assert!(p.line("property_tax").is_none());
        assert!(p
            .notes
            .iter()
            .any(|n| n.contains("says the loan is not escrowed")));
    }

    #[test]
    fn the_prior_years_worksheet_stands_in_for_an_undated_escrow_line() {
        let mut f = Fixture::new();
        f.prior.clear();
        let prior = ScheduleEProperty {
            property_tax: dollars(3_900),
            ..ScheduleEProperty::default()
        };
        let mut feed = f.feed();
        feed.prior = Some(&prior);
        let p = project(&year_end(), &feed);
        assert_eq!(amount(&p, "property_tax"), dollars(3_900));
        assert_eq!(dates(&p, "property_tax"), ["2026-12-31"]);
        assert!(p
            .line("property_tax")
            .unwrap()
            .basis
            .contains("2025 worksheet"));

        // Against a sale's close it cannot be dated: held, said so.
        let h = horizon(2026, ymd("2026-10-26"), true, Some(ymd("2026-12-15"))).unwrap();
        let p = project(&h, &feed);
        assert!(p.line("property_tax").is_none());
        assert!(p
            .notes
            .iter()
            .any(|n| n.contains("cannot be placed before")));

        // Paid outside escrow: the owner_paid adder carries it, so last
        // year's figure would count the bill twice.
        let paid = OwnerPaid {
            property_tax: dollars(3_000),
            ..OwnerPaid::default()
        };
        feed.owner_paid = Some(&paid);
        let p = project(&year_end(), &feed);
        assert!(p.line("property_tax").is_none());
        assert!(p
            .notes
            .iter()
            .any(|n| n.contains("pays it outside them (owner_paid.property_tax)")));
    }

    #[test]
    fn a_late_or_partial_month_projects_what_is_still_due() {
        let mut f = Fixture::new();
        // October's rent came in half.
        let oct = f
            .owner
            .iter_mut()
            .find(|r| r.date == "2026-10-01" && r.kind == OwnerRowKind::CashIn)
            .unwrap();
        oct.amount = dollars(1_000);
        let p = project(&year_end(), &f.feed());
        // The two-of-three rule keeps $2,000; October still owes $1,000.
        assert_eq!(
            dates(&p, "rents"),
            ["2026-10-16", "2026-11-01", "2026-12-01"]
        );
        assert_eq!(amount(&p, "rents"), dollars(5_000));
        assert!(p.line("rents").unwrap().basis.contains("still due for Oct"));
    }

    #[test]
    fn a_lease_end_fact_stops_the_rent_but_not_the_loan() {
        let f = Fixture::new();
        let mut feed = f.feed();
        feed.rent_stop = Some(Stop {
            date: ymd("2026-11-30"),
            fact: "lease-end-unit-2026-11-30".into(),
        });
        let p = project(&year_end(), &feed);
        assert_eq!(dates(&p, "rents"), ["2026-11-01"]);
        assert_eq!(amount(&p, "management"), dollars(200));
        assert_eq!(dates(&p, "mortgage_interest"), ["2026-11-01", "2026-12-01"]);
        assert!(p
            .notes
            .iter()
            .any(|n| n.contains("lease-end-unit-2026-11-30")));
    }

    #[test]
    fn too_little_history_projects_nothing_and_names_why() {
        let f = Fixture::new();
        // One month of ledger: October's rent, fee, lawn service and draw.
        let owner: Vec<OwnerRow> = f
            .owner
            .iter()
            .filter(|r| r.date.starts_with("2026-10"))
            .cloned()
            .collect();
        let loan = vec![payment("2026-01-01", 900)];
        let mut summary = summary();
        summary.payment = None;
        let feed = PropertyFeed {
            owner_rows: &owner,
            owner_as_of: Some(ymd("2026-10-15")),
            loan: Some(LoanFeed {
                rows: &loan,
                prior_rows: &[],
                as_of: Some(ymd("2026-10-15")),
                summary: Some(&summary),
                schedule: None,
                prior_1098: None,
            }),
            prior: None,
            owner_paid: None,
            rent_stop: None,
            sold: None,
            stated_rent_credit: None,
        };
        let p = project(&year_end(), &feed);
        assert!(p.lines.is_empty(), "{:?}", p.lines);
        assert!(p
            .notes
            .iter()
            .any(|n| n.contains("rent has posted in 1 month")));
        assert!(p
            .notes
            .iter()
            .any(|n| n.contains("lacks monthly_principal_interest")));
    }

    #[test]
    fn rent_that_stopped_posting_is_not_projected() {
        let mut f = Fixture::new();
        // No rent since July: a vacancy, not a recurring receipt.
        f.owner
            .retain(|r| !(r.kind == OwnerRowKind::CashIn && r.date.as_str() > "2026-07-31"));
        let p = project(&year_end(), &f.feed());
        assert!(p.line("rents").is_none());
        assert!(p.line("management").is_none());
        assert!(p
            .notes
            .iter()
            .any(|n| n.contains("rent last posted in Jul 2026 and not since")));
        // The loan side does not depend on the tenant.
        assert_eq!(amount(&p, "property_tax"), dollars(4_100));
    }

    #[test]
    fn apply_adds_only_to_lines_the_ledgers_sum_to() {
        let f = Fixture::new();
        let p = project(&year_end(), &f.feed());
        let expected = ScheduleEProperty {
            rents: dollars(20_000),
            management: dollars(2_000),
            repairs: dollars(500),
            ..ScheduleEProperty::default()
        };
        let mut stored = ScheduleEProperty {
            // The owner raised repairs by hand.
            repairs: dollars(800),
            ..expected.clone()
        };
        let applied = apply(&p, &mut stored, &expected, &|a| a);
        assert_eq!(stored.rents, dollars(24_000));
        assert_eq!(stored.management, dollars(2_400));
        assert_eq!(stored.repairs, dollars(800));
        assert!(applied.lines().contains(&"rents"));
        assert_eq!(applied.held.len(), 1);
        assert_eq!(applied.held[0].line, "repairs");
        assert!(applied.held[0].reason.contains("owner edit"));

        // A spouse block's part scales every addition.
        let mut half = ScheduleEProperty {
            rents: dollars(10_000),
            ..ScheduleEProperty::default()
        };
        let expected_half = half.clone();
        apply(&p, &mut half, &expected_half, &|a| {
            Rate::from_millionths(500_000).apply(a)
        });
        assert_eq!(half.rents, dollars(12_000));
    }

    #[test]
    fn net_within_takes_the_items_inside_the_window() {
        let f = Fixture::new();
        let p = project(&year_end(), &f.feed());
        // November: 2,000 rent − 200 management − 900 interest − 100
        // mortgage insurance − 50 lawn service − 4,100 tax.
        assert_eq!(
            net_within(&p, "2026-11-01", "2026-11-30"),
            dollars(2_000 - 200 - 900 - 100 - 50 - 4_100)
        );
        // A window that closed before the capture takes nothing.
        assert_eq!(net_within(&p, "2026-01-01", "2026-03-23"), Amount::ZERO);
    }

    #[test]
    fn every_worksheet_line_name_is_addressable() {
        let mut w = ScheduleEProperty::default();
        for (line, _) in ScheduleEProperty::default().lines() {
            *w.line_mut(line).unwrap() += dollars(1);
            assert_eq!(w.line(line), dollars(1), "{line}");
        }
        assert!(w.line_mut("nope").is_none());
    }

    // ------------------------------------------------------------- landing

    use crate::estimate::scenario::{FilingSplit, HouseholdFigures};
    use crate::estimate::schedule_e::{OwnerTotals, RentalInputs};
    use crate::estimate::state_ma::WindowSource;

    /// The fixture's ledgers as the fill hands them over: one unkeyed
    /// property, loan-fed, routed by `fraction`.
    fn ledger(fraction: Option<Rate>) -> PropertyLedger {
        let owner = owner_ledger();
        let sum = |kind: OwnerRowKind| -> Amount {
            owner
                .iter()
                .filter(|r| r.kind == kind)
                .map(|r| r.amount)
                .sum()
        };
        let loan = loan_ledger();
        PropertyLedger {
            key: None,
            inputs: RentalInputs {
                owner_totals: OwnerTotals {
                    cash_in: sum(OwnerRowKind::CashIn),
                    cash_out: sum(OwnerRowKind::CashOut),
                },
                ytd_interest_paid: loan.iter().map(|r| r.interest).sum(),
                owner_rows: owner,
                loan_rows: loan,
            },
            loan_fed: true,
            fraction,
        }
    }

    /// What the fixture's ledgers assemble to — the stored worksheet a pull
    /// leaves behind.
    fn stored_worksheet() -> ScheduleEProperty {
        assemble(&ledger(None).inputs).unwrap().worksheet
    }

    fn scenario_with(worksheets: Vec<ScheduleEProperty>) -> Scenario {
        let mut s: Scenario = serde_json::from_value(serde_json::json!({
            "schema": "estimate-scenario/v1", "filing_status": "mfj", "wages": "100000",
            "ma": { "resident_days": 61, "schedule_e_net": "0" }
        }))
        .unwrap();
        s.figures.schedule_e = worksheets;
        s
    }

    fn split_only(a: Vec<ScheduleEProperty>, b: Vec<ScheduleEProperty>) -> Scenario {
        let mut s = scenario_with(Vec::new());
        s.figures = HouseholdFigures::default();
        s.filing_split = Some(FilingSplit {
            spouse_a: HouseholdFigures {
                schedule_e: a,
                ..HouseholdFigures::default()
            },
            spouse_b: HouseholdFigures {
                schedule_e: b,
                ..HouseholdFigures::default()
            },
        });
        s
    }

    struct Read {
        ledgers: Vec<PropertyLedger>,
        summary: CapturedLoan,
        schedule: Option<EscrowSchedule>,
        prior_1098: Option<PriorForm1098>,
        prior_rows: Vec<LoanRow>,
        prior_worksheets: Vec<ScheduleEProperty>,
        lease_ends: Vec<RecordedStop>,
        sales: Vec<RecordedStop>,
        ma_window: Option<MaWindow>,
    }

    impl Read {
        fn new(fraction: Option<Rate>) -> Self {
            Read {
                ledgers: vec![ledger(fraction)],
                summary: summary(),
                schedule: None,
                prior_1098: None,
                prior_rows: prior_ledger(),
                prior_worksheets: Vec::new(),
                lease_ends: Vec::new(),
                sales: Vec::new(),
                ma_window: None,
            }
        }

        fn inputs(&self) -> ProjectionInputs<'_> {
            ProjectionInputs {
                ledgers: &self.ledgers,
                owner_as_of: Some(ymd("2026-10-15")),
                loan_as_of: Some(ymd("2026-10-15")),
                summary: Some(&self.summary),
                schedule: self.schedule.as_ref(),
                prior_1098: self.prior_1098.as_ref(),
                prior_rows: &self.prior_rows,
                prior_worksheets: &self.prior_worksheets,
                lease_ends: &self.lease_ends,
                sales: &self.sales,
                ma_window: self.ma_window.clone(),
            }
        }
    }

    fn stop(id: &str, kind: &'static str, subject: &str) -> RecordedStop {
        RecordedStop {
            id: id.into(),
            kind,
            subject: Some(subject.into()),
            date: ymd("2026-11-30"),
        }
    }

    #[test]
    fn land_adds_to_the_top_level_worksheet_and_the_additions_replay_it() {
        let stored = scenario_with(vec![stored_worksheet()]);
        let read = Read::new(None);
        let l = land(&stored, &read.inputs(), &year_end());
        assert!(l.added());
        let p = &l.properties[0];
        assert_eq!(p.property, "Sample St 100");
        let w = &p.worksheets[0];
        assert_eq!((w.side, w.index, w.effective_index), (None, 0, Some(0)));
        assert_eq!(w.before.rents, dollars(20_000));
        assert_eq!(l.scenario.figures.schedule_e[0].rents, dollars(24_000));
        assert_eq!(
            l.scenario.figures.schedule_e[0].property_tax,
            dollars(4_100)
        );
        // The stored scenario is untouched; the additions rebuild the copy.
        assert_eq!(stored.figures.schedule_e[0].rents, dollars(20_000));
        let mut replayed = stored.clone();
        l.additions.apply_to(&mut replayed);
        assert_eq!(replayed.figures.schedule_e, l.scenario.figures.schedule_e);
        // Last year's ledger dated the tax: no 1098 is asked for.
        assert!(!l.wants_prior_1098());
        // No MA window was resolved: the block reports and adds nothing.
        assert_eq!(l.ma, None);
    }

    /// The caller's two passes: a landing with nothing to date the tax asks
    /// for the prior 1098; the second, with it read, lands it. A captured
    /// escrow schedule comes first.
    #[test]
    fn a_landing_asks_for_the_prior_1098_and_the_next_one_lands_it() {
        let stored = scenario_with(vec![stored_worksheet()]);
        let mut read = Read::new(None);
        read.prior_rows.clear();
        let l = land(&stored, &read.inputs(), &year_end());
        assert!(l.wants_prior_1098());
        assert_eq!(l.scenario.figures.schedule_e[0].property_tax, Amount::ZERO);
        read.prior_1098 = Some(form_1098(4_300));
        let l = land(&stored, &read.inputs(), &year_end());
        assert!(!l.wants_prior_1098());
        assert_eq!(
            l.scenario.figures.schedule_e[0].property_tax,
            dollars(4_300)
        );
        read.schedule = Some(schedule(&[("County", "2026-11-02", 4_250)]));
        let l = land(&stored, &read.inputs(), &year_end());
        assert_eq!(
            l.scenario.figures.schedule_e[0].property_tax,
            dollars(4_250)
        );
    }

    #[test]
    fn a_split_household_takes_each_spouses_part() {
        let sixty = Rate::from_millionths(600_000);
        let whole = stored_worksheet();
        let stored = split_only(
            vec![side_worksheet(&whole, sixty, Side::A)],
            vec![side_worksheet(&whole, sixty, Side::B)],
        );
        let read = Read::new(Some(sixty));
        let l = land(&stored, &read.inputs(), &year_end());
        let ws = &l.properties[0].worksheets;
        assert_eq!(ws.len(), 2, "both spouse blocks, no top level");
        assert_eq!(
            (ws[0].side, ws[0].effective_index),
            (Some(Side::A), Some(0))
        );
        assert_eq!(
            (ws[1].side, ws[1].effective_index),
            (Some(Side::B), Some(1))
        );
        let split = l.scenario.filing_split.as_ref().unwrap();
        // 4,000 of projected rent: 2,400 to the taxpayer, 1,600 to the spouse.
        assert_eq!(split.spouse_a.schedule_e[0].rents, dollars(12_000 + 2_400));
        assert_eq!(split.spouse_b.schedule_e[0].rents, dollars(8_000 + 1_600));
        // A wholly-owned property lands in its owner's block only.
        let all = Rate::from_millionths(1_000_000);
        let stored = split_only(vec![whole.clone()], vec![]);
        let read = Read::new(Some(all));
        let l = land(&stored, &read.inputs(), &year_end());
        assert_eq!(l.properties[0].worksheets.len(), 1);
        assert_eq!(l.properties[0].worksheets[0].side, Some(Side::A));
    }

    #[test]
    fn an_undivided_spouse_block_is_named_not_projected() {
        let whole = stored_worksheet();
        let mut stored = scenario_with(vec![whole.clone()]);
        stored.filing_split = Some(FilingSplit {
            spouse_a: HouseholdFigures {
                schedule_e: vec![whole],
                ..HouseholdFigures::default()
            },
            spouse_b: HouseholdFigures::default(),
        });
        let read = Read::new(None);
        let l = land(&stored, &read.inputs(), &year_end());
        let p = &l.properties[0];
        assert_eq!(p.worksheets.len(), 1);
        assert_eq!(p.worksheets[0].side, None);
        assert!(p.notes.iter().any(|n| n.contains(
            "filing_split.spouse_a.schedule_e[0] is not projected: the fill did not divide"
        )));
        let split = l.scenario.filing_split.as_ref().unwrap();
        assert_eq!(split.spouse_a.schedule_e[0].rents, dollars(20_000));
    }

    #[test]
    fn a_ledger_that_does_not_assemble_is_named_not_dropped() {
        let stored = scenario_with(vec![stored_worksheet()]);
        let mut read = Read::new(None);
        read.ledgers[0].inputs.owner_rows.push(owner(
            "2026-10-02",
            OwnerRowKind::CashIn,
            "Mystery receipt",
            10,
        ));
        let l = land(&stored, &read.inputs(), &year_end());
        assert!(!l.added());
        let p = &l.properties[0];
        assert_eq!(p.projection, None);
        assert!(p.worksheets.is_empty());
        assert!(
            p.notes[0].starts_with("the rental: the ledgers do not assemble (")
                && p.notes[0].contains("Mystery receipt")
                && p.notes[0].ends_with("— not projected"),
            "{:?}",
            p.notes
        );
    }

    #[test]
    fn a_fact_stops_the_property_it_names_and_only_a_lease_end_falls_back() {
        let lease = stop("lease-unit", "lease-end", "the rental");
        let home = stop("sold-home", "property-sold", "our house");
        let named = stop("sold-unit", "property-sold", "12 Example St");
        let labels = ["12 Example St"];
        let mut notes = Vec::new();
        // Named by its worksheet label.
        let found = fact_for(&[home.clone(), named], &labels, None, false, &mut notes).unwrap();
        assert_eq!(found.fact, "sold-unit");
        // Named by its property key.
        let keyed = stop("sold-keyed", "property-sold", "Example St");
        assert!(fact_for(&[keyed], &[], Some("example st"), false, &mut notes).is_some());
        // A sale naming another property (the household's home) is not the rental's.
        assert!(fact_for(&[home], &labels, None, false, &mut notes).is_none());
        assert!(notes.is_empty());
        // The household's one rental takes its lease end whatever it is called.
        let found = fact_for(&[lease], &labels, None, true, &mut notes).unwrap();
        assert_eq!(found.date, ymd("2026-11-30"));
        assert!(notes[0].contains("lease-end fact `lease-unit` names `the rental`"));

        // Through `land`: the one rental's lease end stops its rent; a sale
        // of the household's home does not stop anything.
        let stored = scenario_with(vec![stored_worksheet()]);
        let mut read = Read::new(None);
        read.lease_ends = vec![stop("lease-unit", "lease-end", "the rental")];
        read.sales = vec![stop("sold-home", "property-sold", "our house")];
        let l = land(&stored, &read.inputs(), &year_end());
        let p = l.properties[0].projection.as_ref().unwrap();
        assert_eq!(p.through, ymd("2026-12-31"));
        assert_eq!(dates(p, "rents"), ["2026-11-01"]);
        // A sale naming the worksheet ends it.
        read.sales = vec![stop("sold-unit", "property-sold", "Sample St 100")];
        let l = land(&stored, &read.inputs(), &year_end());
        assert_eq!(
            l.properties[0].projection.as_ref().unwrap().through,
            ymd("2026-11-30")
        );
    }

    #[test]
    fn the_first_targets_owner_paid_guards_the_prior_years_figure() {
        let prior = ScheduleEProperty {
            property_tax: dollars(3_900),
            ..ScheduleEProperty::default()
        };
        let mut read = Read::new(None);
        read.prior_rows.clear();
        read.prior_worksheets = vec![prior];
        let tax = |l: &Landing| l.scenario.figures.schedule_e[0].property_tax;

        let stored = scenario_with(vec![stored_worksheet()]);
        let l = land(&stored, &read.inputs(), &year_end());
        assert_eq!(tax(&l), dollars(3_900));

        let mut paid = stored_worksheet();
        paid.owner_paid.property_tax = dollars(3_000);
        let l = land(&scenario_with(vec![paid]), &read.inputs(), &year_end());
        assert_eq!(tax(&l), Amount::ZERO);
        assert!(l.properties[0]
            .notes
            .iter()
            .any(|n| n.contains("owner_paid.property_tax")));
    }

    #[test]
    fn the_ma_window_takes_the_items_inside_it_when_the_pull_derived_the_figure() {
        let stored = scenario_with(vec![stored_worksheet()]);
        let mut read = Read::new(None);
        read.ma_window = Some(MaWindow::Resolved(Window {
            start: "2026-11-01".into(),
            end: "2026-12-31".into(),
            days: 61,
            source: WindowSource::ResidentDays,
        }));
        let l = land(&stored, &read.inputs(), &year_end());
        let ma = l.ma.as_ref().unwrap();
        let net = l.properties[0]
            .projection
            .as_ref()
            .map(|p| net_within(p, "2026-11-01", "2026-12-31"))
            .unwrap();
        assert!(net.is_negative(), "Nov–Dec carries the county tax");
        assert_eq!(ma.projected, net);
        assert_eq!(ma.window, Some(("2026-11-01".into(), "2026-12-31".into())));
        assert_eq!(l.scenario.ma.as_ref().unwrap().schedule_e_net, net);

        // A hand figure's coverage is unknown: nothing is added.
        read.ma_window = Some(MaWindow::NotDerived);
        let l = land(&stored, &read.inputs(), &year_end());
        assert_eq!(l.ma.as_ref().unwrap().projected, Amount::ZERO);
        assert_eq!(l.scenario.ma.as_ref().unwrap().schedule_e_net, Amount::ZERO);
        assert!(l.ma.unwrap().note.contains("not derived"));
    }

    #[test]
    fn a_worksheet_is_located_by_key_or_as_the_only_entry() {
        let w = |key: &str| ScheduleEProperty {
            key: key.into(),
            ..ScheduleEProperty::default()
        };
        assert_eq!(locate(&[w("")], None), Some(0));
        assert_eq!(locate(&[w(""), w("")], None), None);
        assert_eq!(locate(&[w("a 1"), w("b 2")], Some("B 2")), Some(1));
        assert_eq!(locate(&[w("a"), w("a")], Some("a")), None);
        assert_eq!(locate(&[w("a")], Some("z")), None);
    }

    // ------------------------------------------------------------- the closing statement

    fn sale_horizon(close: &str) -> Horizon {
        horizon(2026, ymd("2026-10-26"), true, Some(ymd(close))).unwrap()
    }

    fn tax_of(p: &PropertyProjection) -> &TaxApportionment {
        p.closing.as_ref().unwrap().tax.as_ref().unwrap()
    }

    /// A mid-December close after the November disbursement: the escrow
    /// paid the year's tax, so the buyer's December 15–31 comes off the
    /// seller's deduction (the buyer reimburses it), and December's rent is
    /// the seller's through the 14th.
    #[test]
    fn a_december_close_after_the_disbursement_deducts_only_the_sellers_share() {
        let f = Fixture::new();
        let p = project(&sale_horizon("2026-12-15"), &f.feed());
        // The November bill projects in full...
        assert_eq!(amount(&p, "property_tax"), dollars(4_100));
        assert_eq!(dates(&p, "property_tax"), ["2026-11-20"]);
        // ...and the buyer's 17 of 365 days come off: 4,100 × 17 / 365.
        let tax = p.closing_line("property_tax").unwrap();
        assert_eq!(tax.amount, Amount::parse("-190.96").unwrap());
        assert_eq!(
            tax.items,
            vec![Item {
                date: ymd("2026-12-15"),
                amount: tax.amount
            }]
        );
        assert!(
            tax.basis
                .contains("348 of 365 days (January 1 to 2026-12-14)")
                && tax.basis.contains("the buyer reimburses it"),
            "{}",
            tax.basis
        );
        let t = tax_of(&p);
        assert_eq!(t.seller_share(), Amount::parse("3909.04").unwrap());
        assert_eq!(t.bills[0].bill.status, BillStatus::Paid);
        assert_eq!(t.bills[0].bill.source, "loan_ledger");
        // December's rent: 17 of 31 days are the buyer's, 2,000 × 17 / 31.
        let rent = p.closing_line("rents").unwrap();
        assert_eq!(rent.amount, Amount::parse("-1096.77").unwrap());
        assert!(rent.basis.contains("17 of 31 days"), "{}", rent.basis);
    }

    /// A mid-October close before the November disbursement: the buyer pays
    /// the bill, and the seller still deducts January 1–October 14 of it.
    #[test]
    fn an_october_close_before_the_disbursement_deducts_the_sellers_share_of_the_bill_to_come() {
        let mut f = Fixture::new();
        // Closed the capture day: nothing is left to project...
        let p = project(&sale_horizon("2026-10-15"), &f.feed());
        assert!(p.line("property_tax").is_none());
        // ...but the bill a year after last year's November 20 is the
        // buyer's, and the seller's 287 of 365 days are deducted.
        let tax = p.closing_line("property_tax").unwrap();
        assert_eq!(tax.amount, Amount::parse("3223.84").unwrap());
        assert!(tax.basis.contains("§ 164(d)(2)(A)"), "{}", tax.basis);
        let t = tax_of(&p);
        assert_eq!(
            (t.bills[0].bill.status, t.bills[0].bill.date),
            (BillStatus::Due, Some(ymd("2026-11-20")))
        );
        assert_eq!(t.on_worksheet(), Amount::ZERO);
        // October's rent came in on the 1st: 17 of 31 days are the buyer's.
        assert_eq!(
            p.closing_line("rents").unwrap().amount,
            Amount::parse("-1096.77").unwrap()
        );

        // The servicer's schedule sizes the bill when it has one: the
        // County's 4,250 on November 2, the close October 20 — 292 of 365.
        f.schedule = Some(schedule(&[("County", "2026-11-02", 4_250)]));
        let p = project(&sale_horizon("2026-10-20"), &f.feed());
        assert!(p.line("property_tax").is_none());
        assert_eq!(
            p.closing_line("property_tax").unwrap().amount,
            dollars(3_400)
        );
        assert_eq!(tax_of(&p).bills[0].bill.source, "escrow_schedule");
        // 12 of October's 31 days: 2,000 × 12 / 31.
        assert_eq!(
            p.closing_line("rents").unwrap().amount,
            Amount::parse("-774.19").unwrap()
        );
    }

    /// At filing time nothing is projected, but a sale that closed in the
    /// year keeps its prorations: on the year's actuals when the captures
    /// run past the close, and as far as a stale capture can place them.
    #[test]
    fn filing_time_applies_the_closing_prorations_to_the_actuals() {
        let mut f = Fixture::new();
        f.loan.push(disbursed("2026-11-20", "County Taxes", 4_100));
        for m in [11, 12] {
            f.owner.push(owner(
                &format!("2026-{m:02}-01"),
                OwnerRowKind::CashIn,
                "Rent Income",
                2_000,
            ));
        }
        let h = horizon(2026, ymd("2027-02-01"), true, Some(ymd("2026-12-15"))).unwrap();
        let mut feed = f.feed();
        feed.owner_as_of = Some(ymd("2026-12-20"));
        if let Some(loan) = feed.loan.as_mut() {
            loan.as_of = Some(ymd("2026-12-20"));
        }
        let p = project(&h, &feed);
        assert!(
            p.lines.iter().all(|l| l.source == Source::Closing),
            "{:?}",
            p.lines
        );
        assert!(p
            .notes
            .iter()
            .any(|n| n.contains("2026 has ended: nothing is projected")));
        // The November bill in the ledger: the buyer's 17 days come off.
        assert_eq!(
            p.closing_line("property_tax").unwrap().amount,
            Amount::parse("-190.96").unwrap()
        );
        assert_eq!(tax_of(&p).bills[0].bill.status, BillStatus::Paid);
        // December's rent in the ledger: 17 of 31 days to the buyer.
        assert_eq!(
            p.closing_line("rents").unwrap().amount,
            Amount::parse("-1096.77").unwrap()
        );

        // The last capture is from before the close: the November bill a
        // year after last year's is not placed either side of the close,
        // so the seller's share is deducted and the credit left open.
        let f = Fixture::new();
        let p = project(&h, &f.feed());
        assert_eq!(
            p.closing_line("property_tax").unwrap().amount,
            Amount::parse("3909.04").unwrap()
        );
        assert_eq!(tax_of(&p).bills[0].bill.status, BillStatus::Unknown);
        assert!(p.closing_line("rents").is_none());
    }

    /// A bill expected by the close but missing from the ledger: a capture
    /// dated on or after the close shows it unpaid there (`due`, said in a
    /// note); one from before the close cannot place it (`unknown`).
    #[test]
    fn a_bill_missing_from_the_ledger_is_due_after_the_close_or_unplaced_before_it() {
        // Last year's November 20 county tax of 4,100; no 2026 tax row.
        let f = Fixture::new();
        let h = sale_horizon("2026-12-15");
        let close = h.through;
        let mut loan = f.feed().loan.unwrap();
        for captured in ["2026-12-20", "2026-12-15"] {
            loan.as_of = Some(ymd(captured));
            let mut notes = Vec::new();
            let bills = due_after_close(&h, close, &loan, &[], false, &mut notes);
            assert_eq!(bills.len(), 1, "{bills:?}");
            assert_eq!(
                (bills[0].status, bills[0].date, bills[0].amount),
                (BillStatus::Due, Some(ymd("2026-11-20")), dollars(4_100))
            );
            assert!(
                notes.iter().any(|n| n.contains(&format!(
                    "is not in the loan ledger captured {captured}, on or after the close — \
                     taken as unpaid at the close"
                ))),
                "{notes:?}"
            );
        }

        // Captured before the close, with nothing projecting it (the year
        // has ended): whether it was paid by the close is not known.
        loan.as_of = Some(ymd("2026-10-15"));
        let mut notes = Vec::new();
        let bills = due_after_close(&h, close, &loan, &[], false, &mut notes);
        assert_eq!(bills[0].status, BillStatus::Unknown);
        assert!(bills[0]
            .label
            .contains("not known whether paid by the close"));
        assert!(notes.is_empty(), "{notes:?}");

        // Through `project`: a December 20 capture of a December 15 close
        // that shows no November bill deducts the seller's share of it.
        let mut feed = f.feed();
        feed.owner_as_of = Some(ymd("2026-12-20"));
        if let Some(l) = feed.loan.as_mut() {
            l.as_of = Some(ymd("2026-12-20"));
        }
        let p = project(&h, &feed);
        assert_eq!(tax_of(&p).bills[0].bill.status, BillStatus::Due);
        assert_eq!(
            p.closing_line("property_tax").unwrap().amount,
            Amount::parse("3909.04").unwrap()
        );
        assert!(p
            .notes
            .iter()
            .any(|n| n.contains("taken as unpaid at the close")));
    }

    /// No rent for the closing month (the lease ended before it), no loan
    /// ledger: nothing is prorated, and the notes say what is the owner's.
    #[test]
    fn a_close_with_no_rent_and_no_loan_prorates_nothing_and_says_so() {
        let f = Fixture::new();
        let mut feed = f.feed();
        feed.loan = None;
        feed.rent_stop = Some(Stop {
            date: ymd("2026-10-31"),
            fact: "lease-end-unit".into(),
        });
        let p = project(&sale_horizon("2026-11-15"), &feed);
        assert!(p.closing_line("rents").is_none());
        assert!(p.closing_line("property_tax").is_none());
        assert!(p
            .notes
            .iter()
            .any(|n| n.contains("no rent is received or projected for Nov 2026")));
        assert!(p
            .notes
            .iter()
            .any(|n| n.contains("property_tax is a hand line: the seller's § 164(d) share")));
    }

    fn sale_scenario(statement: Option<crate::estimate::scenario::ClosingStatement>) -> Scenario {
        let mut s = scenario_with(vec![stored_worksheet()]);
        s.figures.rental_disposed = true;
        s.figures.rental_sale = Some(RentalSale {
            sale_price: dollars(300_000),
            cost_basis: Some(dollars(250_000)),
            close_date: Some("2026-12-15".into()),
            closing_statement: statement,
            ..RentalSale::default()
        });
        s
    }

    /// Landed: the worksheet carries the seller's property tax and rent, and
    /// the projected sale carries what was computed for the engine.
    #[test]
    fn land_puts_the_prorations_on_the_worksheet_and_the_computation_on_the_sale() {
        let stored = sale_scenario(None);
        let read = Read::new(None);
        let l = land(&stored, &read.inputs(), &sale_horizon("2026-12-15"));
        let w = &l.scenario.figures.schedule_e[0];
        // 20,000 to date + November and December − the buyer's 1,096.77.
        assert_eq!(w.rents, Amount::parse("22903.23").unwrap());
        // The seller's share of the year's 4,100, and no more.
        assert_eq!(w.property_tax, Amount::parse("3909.04").unwrap());
        let added = &l.properties[0].worksheets[0].applied.added;
        assert!(added.contains(&(
            "property_tax",
            Amount::ZERO,
            Amount::parse("3909.04").unwrap()
        )));
        let computed = l
            .scenario
            .figures
            .rental_sale
            .as_ref()
            .unwrap()
            .computed_closing
            .as_ref();
        let computed = computed.unwrap();
        assert_eq!(computed.close, ymd("2026-12-15"));
        assert_eq!(computed.properties[0].property, "Sample St 100");
        // The stored scenario never carries it, and the additions replay
        // the worksheet the same way.
        assert!(stored
            .figures
            .rental_sale
            .as_ref()
            .unwrap()
            .computed_closing
            .is_none());
        let mut replayed = stored.clone();
        l.additions.apply_to(&mut replayed);
        assert_eq!(replayed.figures.schedule_e, l.scenario.figures.schedule_e);

        // An owner-edited rents line holds the closing proration with the
        // projection: its coverage is unknown.
        let mut edited = sale_scenario(None);
        edited.figures.schedule_e[0].rents = dollars(19_000);
        let l = land(&edited, &read.inputs(), &sale_horizon("2026-12-15"));
        assert_eq!(l.scenario.figures.schedule_e[0].rents, dollars(19_000));
        assert!(l.properties[0].worksheets[0]
            .applied
            .held
            .iter()
            .any(|h| h.line == "rents"));
        // ...and the computation says so, for the settlement.
        let closing = l
            .scenario
            .figures
            .rental_sale
            .as_ref()
            .unwrap()
            .computed_closing
            .as_ref()
            .unwrap();
        // The property's own projection carries the same flag for the report.
        assert!(
            !l.properties[0]
                .projection
                .as_ref()
                .unwrap()
                .closing
                .as_ref()
                .unwrap()
                .rent_on_worksheet
        );
        assert!(closing.properties[0].rent.is_some());
        assert!(!closing.properties[0].rent_on_worksheet);
    }

    /// The settlement statement's figures win: its rent credit is the one
    /// the worksheet takes, while the property tax stays the § 164(d)
    /// share — the statement's credit settles the cash and the price.
    #[test]
    fn the_settlement_statements_figures_win() {
        let statement = crate::estimate::scenario::ClosingStatement {
            rent_credit_to_buyer: Some(dollars(1_000)),
            property_tax_credit_to_seller: Some(dollars(200)),
            ..Default::default()
        };
        let stored = sale_scenario(Some(statement));
        let read = Read::new(None);
        let l = land(&stored, &read.inputs(), &sale_horizon("2026-12-15"));
        let w = &l.scenario.figures.schedule_e[0];
        assert_eq!(w.rents, dollars(23_000));
        assert_eq!(w.property_tax, Amount::parse("3909.04").unwrap());
        let sale = l.scenario.figures.rental_sale.as_ref().unwrap();
        let rent = sale.computed_closing.as_ref().unwrap().properties[0]
            .rent
            .clone()
            .unwrap();
        assert_eq!(
            (rent.stated, rent.computed),
            (Some(dollars(1_000)), Amount::parse("1096.77").unwrap())
        );
        let computed = sale.computed_closing.as_ref();
        assert!(computed.unwrap().properties[0].rent_on_worksheet);
        let s = crate::estimate::closing::settle(sale, computed).unwrap();
        // The buyer reimbursed 200 for a 190.96 share: the 9.04 is price.
        assert_eq!(s.amount_realized_adjustment, Amount::parse("9.04").unwrap());
        assert_eq!(s.cash_adjustment, dollars(200 - 1_000));
        assert!(!s
            .notes
            .iter()
            .any(|n| n.contains("not taken off a worksheet")));

        // Two properties close with the sale: the statement's rent credit
        // is not divided between their worksheets — each keeps its own.
        let mut read = Read::new(None);
        let mut second = ledger(None);
        second.key = Some("example ave".into());
        read.ledgers[0].key = Some("sample st".into());
        read.ledgers.push(second);
        let l = land(&stored, &read.inputs(), &sale_horizon("2026-12-15"));
        assert!(l.properties.iter().all(|p| p
            .notes
            .iter()
            .any(|n| n.contains("not placed on one worksheet"))));
    }
}
