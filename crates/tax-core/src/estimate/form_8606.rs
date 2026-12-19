//! **Form 8606** Parts I and II, per person: the basis in a person's
//! traditional IRAs, and how much of the year's Roth conversions and other
//! distributions is taxable under the pro-rata rule. Pure functions (the
//! engine house rule). Line numbers follow the 2025 form, the TY2026 proxy.
//!
//! ## The rule
//!
//! § 408(d)(2): all of a person's traditional, SEP and SIMPLE IRAs are one
//! contract, the year's distributions are one distribution, and the
//! contract's value is taken at the close of the calendar year. A
//! conversion is a distribution (§ 408A(d)(3)(A)(i) includes what would be
//! includible were it not rolled into the Roth). So the nontaxable share of
//! every dollar out is basis ÷ (December 31 value + the year's distributions
//! and conversions) — Form 8606 lines 5 ÷ 9, rounded to at least three
//! decimal places (the form's line 10 instruction). The engine keeps six:
//! `Rate`'s millionths.
//!
//! ## The circularity, and Pub 590-B Worksheet 1-1
//!
//! The IRA deduction keys on a MAGI that includes the taxable conversion
//! (§ 219(g)(3)(A) does not leave it out), while the taxable conversion
//! keys on the nondeductible contribution (line 1), which the deduction
//! decides. The IRS breaks the loop with Worksheet 1-1 (Pub 590-B, "Figuring
//! the Taxable Part of Your IRA Distribution"), used when the year's
//! contribution "may not be fully deductible": every contribution for the
//! year counts as basis, deductible or not, and the taxable part that
//! produces is what the MAGI counts. The engine runs in two passes:
//!
//! 1. [`prepare`], before the deduction. For an IRA whose contribution a
//!    § 219(g) band can cut at this MAGI, Worksheet 1-1 gives the MAGI's
//!    taxable amount. Where the deduction is settled without the IRA
//!    income — no band applies (line 1 is zero), or the MAGI is at or past
//!    the band's end before any IRA income is counted (line 1 is the whole
//!    contribution) — Form 8606 itself gives it, lines 6–12 filled in.
//! 2. [`complete`], after the deduction: line 1 is the deduction's
//!    nondeductible amount. Where the worksheet ran and line 5 is at least
//!    worksheet line 8, lines 6–12 stay blank, line 13 is worksheet line 8,
//!    line 18 worksheet line 10 and line 15a worksheet line 11 (Pub 590-B,
//!    "Reporting your nontaxable distribution on Form 8606", steps 5–8).
//!    Otherwise Form 8606 runs in full, and its taxable amount — not the
//!    worksheet's — is the return's: the deduction stays as the worksheet's
//!    MAGI set it, and the engine runs the § 469(i) allowance again on the
//!    return's amount (its MAGI leaves out only the § 219 deduction).
//!
//! Line 17 is the conversion's share of the nontaxable amount, so line 16 −
//! line 17 always equals line 18. Where the worksheet supplied line 13 and
//! every distribution was a conversion, that is worksheet line 8, as Pub
//! 590-B says; with a distribution beside the conversion, the conversion's
//! share of it.
//!
//! ## Assumptions, named when they bite
//!
//! - **The December 31 value** (line 6) is the holder's `year_end_value`.
//!   Without it, the engine assumes the IRA holds the money known to have
//!   gone in, at cost — the carried-in basis, the year's contributions made
//!   by December 31 and the broker match — less what came out, with no
//!   growth and no pre-tax balance from earlier years
//!   (`ira_year_end_value_assumed`). It matters only when there is basis to
//!   share out. A value `tax pull` read from the position captures carries
//!   its capture date ([`YearEndSource`]): one taken from December 31
//!   through [`YEAR_END_WINDOW_DAYS`] after it is the year-end reading and
//!   carries the moves since (`ira_year_end_value_captured`); one taken on
//!   any other date is a balance standing in for the year-end one
//!   (`ira_year_end_value_provisional`).
//! - **Line 4.** A contribution for the year made after December 31 is
//!   basis but not in the December 31 value. The form lets the filer treat
//!   the in-year contributions as the nondeductible ones first, or the
//!   other way round (line 4 instructions); the engine takes them first,
//!   which keeps line 4 smallest and this year's nontaxable share largest.
//! - **Rounding.** Line 10 rounds half away from zero to the millionth, and
//!   lines 11 and 12 to the cent. A ratio rounded up can carry lines 11 and
//!   12 a few cents past line 5; the engine trims the excess, line 12
//!   first, so line 14 never falls below line 4.
//! - **A broker match** credited inside a traditional IRA is earnings with
//!   no basis — not a contribution, outside the § 219 limits (one broker's
//!   terms: "Robinhood treats the Match as interest earned by the IRA for
//!   tax reporting purposes. The Match does not count toward annual
//!   contribution limits", Robinhood IRA Deposit Match Terms & Conditions,
//!   "Taxes"). It is already in the December 31 value or the conversion,
//!   so it is added to neither; it feeds the assumed value and the notes.
//!
//! Not modeled: Part III (Roth IRA distributions), inherited IRAs (a
//! separate Form 8606 per decedent), qualified disaster distributions and
//! repayments (line 15b is zero), recharacterized contributions, and the
//! § 72(t) additional tax on an early distribution (named when a
//! distribution is recorded).

use serde_json::{json, Value};

use super::amount::{Amount, Rate};
use super::engine::Warnings;
use super::params::IraParams;
use super::retirement::{iras_on_return, IraDeduction, IraOwner};
use super::scenario::{HouseholdFigures, IraDistribution, YearEndReading, YEAR_END_WINDOW_DAYS};
use super::FilingStatus;

const ONE: Rate = Rate::from_millionths(1_000_000);

/// Pub 590-B Worksheet 1-1, "Figuring the Taxable Part of Your IRA
/// Distribution": the taxable part of the year's distributions with every
/// contribution for the year counted as basis, for the MAGI the IRA
/// deduction keys on.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Worksheet {
    /// Basis at the end of the prior year.
    pub line1: Amount,
    /// Every contribution for the year (within the contribution limit),
    /// deductible or not.
    pub line2: Amount,
    pub line3: Amount,
    /// The December 31 value.
    pub line4: Amount,
    /// Distributions, conversions included.
    pub line5: Amount,
    pub line6: Amount,
    /// Line 3 ÷ line 6, at most 1.
    pub line7: Rate,
    /// The nontaxable part.
    pub line8: Amount,
    /// The taxable part, before the conversion split.
    pub line9: Amount,
    /// The part of line 9 allocable to conversions (line 9 × converted ÷
    /// line 5).
    pub line10: Amount,
    /// Line 9 less line 10: the taxable part of the other distributions.
    pub line11: Amount,
}

/// Form 8606 lines 6–12 — the pro-rata ratio and the nontaxable parts.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProRata {
    /// The December 31 value of all traditional, SEP and SIMPLE IRAs.
    pub line6: Amount,
    /// Distributions other than conversions.
    pub line7: Amount,
    /// The net amount converted.
    pub line8: Amount,
    pub line9: Amount,
    /// Line 5 ÷ line 9, at most 1.000.
    pub line10: Rate,
    /// The nontaxable part of the conversions.
    pub line11: Amount,
    /// The nontaxable part of the other distributions.
    pub line12: Amount,
}

/// Form 8606 lines 4–13 and 15 — present when the year has a distribution
/// or a conversion.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Distributed {
    /// Contributions on line 1 made after December 31.
    pub line4: Amount,
    pub line5: Amount,
    /// Lines 6–12; `None` when Worksheet 1-1 supplied line 13 directly.
    pub pro_rata: Option<ProRata>,
    /// The nontaxable part of every distribution and conversion.
    pub line13: Amount,
    /// Line 7 less line 12: the taxable distributions.
    pub line15a: Amount,
    /// Line 15a less disaster distributions (none modeled).
    pub line15c: Amount,
}

/// Form 8606 Part I — nondeductible contributions and the basis.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PartI {
    /// Nondeductible contributions for the year.
    pub line1: Amount,
    /// Basis carried in (the prior year's line 14).
    pub line2: Amount,
    pub line3: Amount,
    /// Lines 4–13 and 15; `None` without a distribution or conversion
    /// (line 3 goes straight to line 14).
    pub distributed: Option<Distributed>,
    /// The basis carried to the next year.
    pub line14: Amount,
}

/// Form 8606 Part II — conversions to a Roth IRA.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PartII {
    pub line16: Amount,
    /// The nontaxable part (basis) of the conversions.
    pub line17: Amount,
    /// The taxable conversion (1040 line 4b).
    pub line18: Amount,
}

/// One person's traditional IRAs for the year: the Form 8606 they file (or
/// none) and their share of Form 1040 lines 4a and 4b.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Form8606 {
    pub owner: IraOwner,
    /// Line 8: the year's conversions, totaled once
    /// ([`IraHolder::converted`](super::scenario::IraHolder::converted)).
    pub converted: Amount,
    /// Line 7: the year's other distributions, totaled once
    /// ([`IraHolder::distributed`](super::scenario::IraHolder::distributed)).
    pub distributed: Amount,
    /// The dated rows behind `converted` and `distributed`, for the DTO and
    /// the MA window ([`Self::outflows`]).
    pub conversions: Vec<IraDistribution>,
    pub distributions: Vec<IraDistribution>,
    pub broker_match: Amount,
    /// Line 6 as used: the stated December 31 value or the assumed one.
    pub year_end_value: Amount,
    /// Where `year_end_value` came from.
    pub year_end_source: YearEndSource,
    /// No `year_end_value` was recorded and the pro-rata needed one.
    pub year_end_assumed: bool,
    /// The year's conversions or distributions meet basis, so line 6 — the
    /// December 31 value — decides how much of them is taxable. Without
    /// basis every dollar out is taxable whatever line 6 holds.
    pub shares_basis: bool,
    /// Pub 590-B Worksheet 1-1, when the contribution may not be fully
    /// deductible and the year has a distribution or conversion.
    pub worksheet: Option<Worksheet>,
    /// `None` when neither a nondeductible contribution nor any basis
    /// exists: a distribution is then fully taxable.
    pub part_i: Option<PartI>,
    /// `None` without a conversion.
    pub part_ii: Option<PartII>,
    /// The taxable part: line 15c + line 18, or the whole of a distribution
    /// with no basis behind it.
    pub taxable: Amount,
    /// The part of `taxable` the December 31 value causes: `taxable` less
    /// what it would be were line 6 zero.
    pub pro_rata_taxable: Amount,
}

/// Where line 6, the December 31 value, came from.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum YearEndSource {
    /// Recorded by hand (`tax note figure`, each account's Form 5498 box 5
    /// or December statement).
    Stated,
    /// Read by `tax pull` from positions captured from December 31 through
    /// [`YEAR_END_WINDOW_DAYS`] after it: the year-end reading.
    Captured(YearEndReading),
    /// Read by `tax pull` from positions captured on any other date, before
    /// or after December 31: that day's balance standing in for the
    /// year-end one.
    Provisional(YearEndReading),
    /// Not recorded: the engine's assumed value (see the module doc).
    Assumed,
}

impl YearEndSource {
    /// The stable machine tag (`stated`, `captured`, `provisional`,
    /// `assumed`).
    pub fn as_str(&self) -> &'static str {
        match self {
            YearEndSource::Stated => "stated",
            YearEndSource::Captured(_) => "captured",
            YearEndSource::Provisional(_) => "provisional",
            YearEndSource::Assumed => "assumed",
        }
    }

    /// The capture the value was read from, when `tax pull` read it.
    pub fn reading(&self) -> Option<&YearEndReading> {
        match self {
            YearEndSource::Captured(r) | YearEndSource::Provisional(r) => Some(r),
            YearEndSource::Stated | YearEndSource::Assumed => None,
        }
    }

    /// The source of a holder's `year_end_value` for `tax_year`: the
    /// positions fill's reading dated against December 31, else a hand
    /// figure, else the assumption.
    fn of(value: Option<Amount>, reading: Option<&YearEndReading>, tax_year: u16) -> Self {
        match (value, reading) {
            (None, _) => YearEndSource::Assumed,
            (Some(_), None) => YearEndSource::Stated,
            (Some(_), Some(r)) if r.at_year_end(tax_year) => YearEndSource::Captured(r.clone()),
            (Some(_), Some(r)) => YearEndSource::Provisional(r.clone()),
        }
    }

    /// The clause that follows the value in a sentence (` (provisional — the
    /// captured balance as of <provider> <date>)`); empty for a hand figure.
    pub fn clause(&self) -> String {
        match self {
            YearEndSource::Stated => String::new(),
            YearEndSource::Captured(r) => format!(" (captured positions: {})", r.describe()),
            YearEndSource::Provisional(r) => format!(
                " (provisional — the captured balance as of {})",
                r.describe()
            ),
            YearEndSource::Assumed => " (assumed)".into(),
        }
    }
}

/// What left a traditional IRA.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OutflowKind {
    /// Into a Roth IRA (Form 8606 line 8).
    Conversion,
    /// Out of the IRAs, neither converted nor rolled over (line 7).
    Distribution,
}

impl OutflowKind {
    pub fn as_str(self) -> &'static str {
        match self {
            OutflowKind::Conversion => "conversion",
            OutflowKind::Distribution => "distribution",
        }
    }
}

/// One dated amount out of a person's traditional IRAs.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Outflow<'a> {
    pub owner: IraOwner,
    pub kind: OutflowKind,
    pub row: &'a IraDistribution,
}

impl Form8606 {
    /// Everything out of the traditional IRAs this year (1040 line 4a's
    /// share).
    pub fn gross(&self) -> Amount {
        self.converted + self.distributed
    }

    /// Each conversion, then each distribution, with whose it was and what
    /// kind — the rows a dated check (the MA residency window) reads.
    pub fn outflows(&self) -> impl Iterator<Item = Outflow<'_>> {
        let tag = move |kind| {
            move |row| Outflow {
                owner: self.owner,
                kind,
                row,
            }
        };
        self.conversions
            .iter()
            .map(tag(OutflowKind::Conversion))
            .chain(
                self.distributions
                    .iter()
                    .map(tag(OutflowKind::Distribution)),
            )
    }

    /// The person files Form 8606 this year.
    pub fn files(&self) -> bool {
        self.part_i.is_some() || self.part_ii.is_some()
    }

    /// Line 14, the basis the next year opens with (zero without Part I).
    pub fn basis_to_next_year(&self) -> Amount {
        self.part_i.as_ref().map_or(Amount::ZERO, |p| p.line14)
    }

    /// Line 18, the taxable conversion.
    pub fn taxable_conversion(&self) -> Amount {
        self.part_ii.as_ref().map_or(Amount::ZERO, |p| p.line18)
    }

    /// The wire shape of the `ira_8606` entry — the one serializer, owned
    /// beside the fields. A blank line is `null`; line 10 and worksheet
    /// line 7 are decimals.
    pub fn json(&self) -> Value {
        let rows = |r: &[IraDistribution]| {
            r.iter()
                .map(|d| json!({ "date": d.date, "amount": d.amount.money() }))
                .collect::<Vec<_>>()
        };
        let m = |a: Amount| json!(a.money());
        let part_i = self.part_i.as_ref().map(|p| {
            let d = p.distributed.as_ref();
            let pr = d.and_then(|d| d.pro_rata.as_ref());
            json!({
                "line_1": m(p.line1),
                "line_2": m(p.line2),
                "line_3": m(p.line3),
                "line_4": d.map(|d| m(d.line4)),
                "line_5": d.map(|d| m(d.line5)),
                "line_6": pr.map(|r| m(r.line6)),
                "line_7": pr.map(|r| m(r.line7)),
                "line_8": pr.map(|r| m(r.line8)),
                "line_9": pr.map(|r| m(r.line9)),
                "line_10": pr.map(|r| decimal(r.line10)),
                "line_11": pr.map(|r| m(r.line11)),
                "line_12": pr.map(|r| m(r.line12)),
                "line_13": d.map(|d| m(d.line13)),
                "line_14": m(p.line14),
                "line_15a": d.map(|d| m(d.line15a)),
                "line_15b": d.map(|_| m(Amount::ZERO)),
                "line_15c": d.map(|d| m(d.line15c)),
            })
        });
        let part_ii = self.part_ii.as_ref().map(|p| {
            json!({
                "line_16": m(p.line16),
                "line_17": m(p.line17),
                "line_18": m(p.line18),
            })
        });
        let worksheet = self.worksheet.as_ref().map(|w| {
            json!({
                "line_1": m(w.line1),
                "line_2": m(w.line2),
                "line_3": m(w.line3),
                "line_4": m(w.line4),
                "line_5": m(w.line5),
                "line_6": m(w.line6),
                "line_7": decimal(w.line7),
                "line_8": m(w.line8),
                "line_9": m(w.line9),
                "line_10": m(w.line10),
                "line_11": m(w.line11),
            })
        });
        json!({
            "owner": self.owner.as_str(),
            "files_form_8606": self.files(),
            "conversions": rows(&self.conversions),
            "distributions": rows(&self.distributions),
            "converted": m(self.converted),
            "distributed": m(self.distributed),
            "broker_match": m(self.broker_match),
            "year_end_value": m(self.year_end_value),
            "year_end_value_assumed": self.year_end_assumed,
            "shares_basis": self.shares_basis,
            "year_end_value_source": self.year_end_source.as_str(),
            "year_end_value_as_of": self.year_end_source.reading().map(|r| r.as_of.as_str()),
            "year_end_value_captures": self.year_end_source.reading().map(|r| &r.captures),
            "worksheet_1_1": worksheet,
            "part_i": part_i,
            "part_ii": part_ii,
            "gross": m(self.gross()),
            "taxable": m(self.taxable),
            "nontaxable": m(self.gross() - self.taxable),
            "pro_rata_taxable": m(self.pro_rata_taxable),
            "basis_to_next_year": m(self.basis_to_next_year()),
        })
    }
}

/// A December 31 traditional balance taxing a year's conversion pro rata,
/// and what each way out of it would change — each figure a whole engine
/// run (`estimate::analyses`), not a rate times an amount.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProRataOptions {
    /// The IRAs with a conversion that the December 31 balance makes partly
    /// taxable.
    pub holders: Vec<Form8606>,
    /// Their `pro_rata_taxable`, summed: the conversion and distribution
    /// income the balances cause.
    pub taxable_caused: Amount,
    /// The federal tax the balances add: the year as estimated less the
    /// same year with each of those December 31 values at zero — what
    /// moving the pre-tax balance into an employer plan by December 31
    /// would leave.
    pub tax_caused: Amount,
    /// The federal tax converting each balance too, by December 31, would
    /// add to the year as estimated.
    pub convert_rest_tax: Amount,
}

/// A line-10 style decimal: the ratio to six places (`0.130435`, `1.000000`).
pub fn decimal(r: Rate) -> String {
    let m = r.millionths();
    format!("{}.{:06}", m / 1_000_000, m % 1_000_000)
}

/// `amount × numer ÷ denom`, rounded half away from zero to the cent — one
/// rounding, not two. `denom` must be positive.
fn share(amount: Amount, numer: Amount, denom: Amount) -> Amount {
    let product = amount.cents() as i128 * numer.cents() as i128;
    let d = denom.cents() as i128;
    let q = product / d;
    let r = (product % d).abs();
    let q = if r * 2 >= d { q + product.signum() } else { q };
    Amount::from_cents(q as i64)
}

/// `numer ÷ denom` capped at 1 — lines 10 and worksheet line 7.
fn capped_ratio(numer: Amount, denom: Amount) -> Rate {
    Rate::ratio(numer, denom).map_or(ONE, |r| r.min(ONE))
}

/// One IRA's figures, as the computation reads them.
#[derive(Debug, Clone)]
struct Inputs {
    owner: IraOwner,
    basis: Amount,
    /// The year's contributions within the contribution limit.
    contributions: Amount,
    /// The part of `contributions` made by December 31.
    in_year: Amount,
    converted: Amount,
    distributed: Amount,
    /// The contribution may not be fully deductible: Worksheet 1-1 runs.
    worksheet: bool,
}

impl Inputs {
    fn out(&self) -> Amount {
        self.converted + self.distributed
    }
}

/// What one IRA's year computes to for a given line 1 and line 6.
#[derive(Debug, Clone)]
struct Computed {
    worksheet: Option<Worksheet>,
    part_i: Option<PartI>,
    part_ii: Option<PartII>,
    taxable: Amount,
}

fn worksheet(i: &Inputs, year_end: Amount) -> Worksheet {
    let line1 = i.basis;
    let line2 = i.contributions;
    let line3 = line1 + line2;
    let line4 = year_end;
    let line5 = i.out();
    let line6 = line4 + line5;
    let line7 = capped_ratio(line3, line6);
    let line8 = line7.apply(line5).min(line3);
    let line9 = line5 - line8;
    let line10 = if i.converted.is_positive() {
        share(line9, i.converted, line5)
    } else {
        Amount::ZERO
    };
    Worksheet {
        line1,
        line2,
        line3,
        line4,
        line5,
        line6,
        line7,
        line8,
        line9,
        line10,
        line11: line9 - line10,
    }
}

/// Form 8606 for one IRA, given line 1 and the December 31 value.
fn compute(i: &Inputs, line1: Amount, year_end: Amount) -> Computed {
    let line2 = i.basis;
    let line3 = line1 + line2;
    let out = i.out();
    if out.is_zero() {
        return Computed {
            worksheet: None,
            part_i: line3.is_positive().then_some(PartI {
                line1,
                line2,
                line3,
                distributed: None,
                line14: line3,
            }),
            part_ii: None,
            taxable: Amount::ZERO,
        };
    }
    let ws = i.worksheet.then(|| worksheet(i, year_end));
    let conversion_part = |line17: Amount| {
        i.converted.is_positive().then_some(PartII {
            line16: i.converted,
            line17,
            line18: i.converted - line17,
        })
    };
    if line3.is_zero() {
        // No basis anywhere: Part I is not required, the conversion is
        // taxable whole (line 17 is zero) and so is a distribution.
        return Computed {
            worksheet: ws,
            part_i: None,
            part_ii: conversion_part(Amount::ZERO),
            taxable: out,
        };
    }
    // Line 4: the in-year contributions are taken as the nondeductible ones
    // first (the form's line 4 instructions allow either order).
    let line4 = (line1 - i.in_year).clamp_low();
    let line5 = line3 - line4;
    let (pro_rata, line13, line15a, line17) = match &ws {
        Some(w) if line5 >= w.line8 => (None, w.line8, w.line11, i.converted - w.line10),
        _ => {
            let line6 = year_end;
            let line7 = i.distributed;
            let line8 = i.converted;
            let line9 = line6 + line7 + line8;
            let line10 = capped_ratio(line5, line9);
            let mut line11 = line10.apply(line8);
            let mut line12 = line10.apply(line7);
            let over = (line11 + line12 - line5).clamp_low();
            let off_12 = over.min(line12);
            line12 = line12 - off_12;
            line11 = line11 - (over - off_12);
            (
                Some(ProRata {
                    line6,
                    line7,
                    line8,
                    line9,
                    line10,
                    line11,
                    line12,
                }),
                line11 + line12,
                line7 - line12,
                line11,
            )
        }
    };
    let part_ii = conversion_part(line17);
    let taxable = line15a + part_ii.as_ref().map_or(Amount::ZERO, |p| p.line18);
    Computed {
        worksheet: ws,
        part_i: Some(PartI {
            line1,
            line2,
            line3,
            distributed: Some(Distributed {
                line4,
                line5,
                pro_rata,
                line13,
                line15a,
                line15c: line15a,
            }),
            line14: line3 - line13,
        }),
        part_ii,
        taxable,
    }
}

/// One IRA between the passes.
#[derive(Debug, Clone)]
pub(super) struct Pending {
    inputs: Inputs,
    conversions: Vec<IraDistribution>,
    distributions: Vec<IraDistribution>,
    broker_match: Amount,
    year_end: Amount,
    year_end_source: YearEndSource,
    tax_year: u16,
    /// The taxable amount every MAGI before the IRA deduction counts:
    /// Worksheet 1-1 line 9, or Form 8606's own when line 1 is zero.
    magi_taxable: Amount,
    /// The conversion's part of `magi_taxable`.
    magi_conversion: Amount,
}

/// The first pass's result: every IRA on the return, and what the MAGIs
/// before the IRA deduction count.
#[derive(Debug, Clone, Default)]
pub(super) struct Prepared {
    holders: Vec<Pending>,
}

impl Prepared {
    /// The taxable IRA income in every MAGI figured before the deduction.
    pub(super) fn magi_income(&self) -> Amount {
        self.holders.iter().map(|h| h.magi_taxable).sum()
    }

    /// The Roth conversion income inside [`Self::magi_income`]
    /// (§ 408A(d)(3)) — what § 408A(c)(3)(B)(i) takes back out.
    pub(super) fn conversion_income(&self) -> Amount {
        self.holders.iter().map(|h| h.magi_conversion).sum()
    }
}

/// The first pass: the IRAs on the return and, for each, the taxable amount
/// the MAGIs before the IRA deduction count (see the module doc).
/// `compensation` is the return's wages (§ 219(f)(1)); `magi_floor` is the
/// § 219(g)(3)(A) MAGI without any IRA income, which the IRA income can
/// only raise: at or past a band's end the contribution is certainly
/// nondeductible, so line 1 is known and Worksheet 1-1 is not needed.
pub(super) fn prepare(
    figures: &HouseholdFigures,
    status: FilingStatus,
    compensation: Amount,
    magi_floor: Amount,
    p: &IraParams,
    tax_year: u16,
    warn: &mut Warnings,
) -> Prepared {
    let Some(ira) = figures.ira.as_ref() else {
        return Prepared::default();
    };
    let mut holders = Vec::new();
    for on in iras_on_return(ira, status, compensation, p) {
        let h = on.holder;
        let who = on.owner.as_str();
        for (list, rows) in [
            ("conversions", &h.conversions),
            ("distributions", &h.distributions),
        ] {
            for row in rows {
                if !row.date.starts_with(&format!("{tax_year}-")) {
                    warn.push_joined(
                        "ira_distribution_outside_year",
                        format!(
                            "ira.{who}.{list} has {} dated {}, outside {tax_year} — it is \
                             counted in {tax_year}'s Form 8606 as recorded; a conversion or \
                             distribution belongs to the year it left the IRA",
                            row.amount.money(),
                            row.date
                        ),
                    );
                }
            }
        }
        let contributions = on.within_limit();
        let in_year = (contributions - h.contributed_after_year_end).clamp_low();
        // Line 1 when the deduction is settled without the IRA income: none
        // of the contribution past a band's end, all of it with no band.
        let settled = match on.band {
            None => Some(Amount::ZERO),
            Some(b) if magi_floor >= b.end => Some(contributions),
            Some(_) => None,
        };
        let inputs = Inputs {
            owner: on.owner,
            basis: h.basis_carryforward,
            contributions,
            in_year,
            converted: h.converted(),
            distributed: h.distributed(),
            worksheet: settled.is_none() && h.contributed.is_positive(),
        };
        let year_end_source =
            YearEndSource::of(h.year_end_value, h.year_end_reading.as_ref(), tax_year);
        let year_end = h.year_end_value.unwrap_or_else(|| {
            (h.basis_carryforward + in_year + h.broker_match - inputs.out()).clamp_low()
        });
        let (magi_taxable, magi_conversion) = if inputs.out().is_zero() {
            (Amount::ZERO, Amount::ZERO)
        } else if inputs.worksheet {
            let w = worksheet(&inputs, year_end);
            (w.line9, w.line10)
        } else {
            let c = compute(&inputs, settled.unwrap_or(Amount::ZERO), year_end);
            let conversion = c.part_ii.as_ref().map_or(Amount::ZERO, |p| p.line18);
            (c.taxable, conversion)
        };
        holders.push(Pending {
            inputs,
            conversions: h.conversions.clone(),
            distributions: h.distributions.clone(),
            broker_match: h.broker_match,
            year_end,
            year_end_source,
            tax_year,
            magi_taxable,
            magi_conversion,
        });
    }
    Prepared { holders }
}

/// The warning a captured December 31 value carries when the pro-rata
/// reads it: a reading before December 31 is provisional, and one after it
/// carries what moved since. A hand figure and a reading taken on December
/// 31 say nothing more.
fn year_end_reading_note(who: &str, h: &Pending, warn: &mut Warnings) {
    let year_end = format!("{}-12-31", h.tax_year);
    let hand = format!(
        "a hand figure (`tax note figure ira.{who}.year_end_value`, from each account's \
         December statement or Form 5498 box 5) wins"
    );
    match &h.year_end_source {
        YearEndSource::Provisional(r) => warn.push_joined(
            "ira_year_end_value_provisional",
            format!(
                "the {who}'s December 31 value of all traditional, SEP and SIMPLE IRAs (Form \
                 8606 line 6) is provisional: {} is the captured traditional IRA balance as of \
                 {} (`tax pull`'s positions fill), standing in for the {year_end} balance; \
                 the market, contributions, a broker match and conversions between that date \
                 and December 31 change it. A capture whose figures are dated December 31 to \
                 January {YEAR_END_WINDOW_DAYS} reads the year-end balance (`tax pull --only \
                 positions` in that window; for an imported feed, first import an export dated \
                 in it, then pull, at any later time); {hand}. Only the captured accounts are \
                 in it",
                h.year_end.money(),
                r.describe()
            ),
        ),
        YearEndSource::Captured(r) => {
            let latest = r.captures.values().max().unwrap_or(&r.as_of);
            let after = crate::core::time::iso_days(latest)
                .zip(crate::core::time::iso_days(&year_end))
                .map_or(0, |(l, y)| l - y);
            if after > 0 {
                warn.push_joined(
                    "ira_year_end_value_captured",
                    format!(
                        "the {who}'s December 31 value (Form 8606 line 6) is {}, the captured \
                         traditional IRA balance as of {} — up to {after} day(s) after \
                         December 31, so market moves and any deposit or conversion since are \
                         in it; {hand}. Only the captured accounts are in it",
                        h.year_end.money(),
                        r.describe()
                    ),
                );
            }
        }
        YearEndSource::Stated | YearEndSource::Assumed => {}
    }
}

/// The second pass: each IRA's Form 8606 with line 1 from the deduction,
/// and the warnings that name what it assumed. Holders with no basis, no
/// nondeductible contribution and nothing out of the IRA are left out.
pub(super) fn complete(
    prepared: &Prepared,
    deduction: Option<&IraDeduction>,
    warn: &mut Warnings,
) -> Vec<Form8606> {
    let mut out = Vec::new();
    for h in &prepared.holders {
        let i = &h.inputs;
        let who = i.owner.as_str();
        let line1 = deduction
            .and_then(|d| d.holders.iter().find(|x| x.owner == i.owner))
            .map_or(Amount::ZERO, |x| x.nondeductible);
        let c = compute(i, line1, h.year_end);
        if c.part_i.is_none() && c.part_ii.is_none() && i.out().is_zero() {
            continue;
        }
        let at_zero = compute(i, line1, Amount::ZERO).taxable;
        let pro_rata_taxable = (c.taxable - at_zero).clamp_low();

        // The December 31 value mattered when there was basis to share out.
        let shares_basis = i.out().is_positive()
            && (c.part_i.is_some() || c.worksheet.as_ref().is_some_and(|w| w.line3.is_positive()));
        let year_end_assumed = h.year_end_source == YearEndSource::Assumed && shares_basis;
        if shares_basis {
            year_end_reading_note(who, h, warn);
        }
        if year_end_assumed {
            let matched = if h.broker_match.is_positive() {
                format!(", the {} broker match", h.broker_match.money())
            } else {
                String::new()
            };
            warn.push_joined(
                "ira_year_end_value_assumed",
                format!(
                    "the {who}'s December 31 value of all traditional, SEP and SIMPLE IRAs \
                     (Form 8606 line 6, `ira.{who}.year_end_value`) is not recorded, so the \
                     pro-rata rule runs on an assumed {}: the money known to have gone in, at \
                     cost ({} basis carried in, {} contributed by December 31{matched}), less \
                     the {} converted or distributed — no growth, and no pre-tax balance from \
                     earlier years. Any other traditional, SEP or SIMPLE balance on December 31 \
                     (an old IRA, a 401(k) rolled into an IRA) makes more of the conversion \
                     taxable; record the value from each account's Form 5498 box 5 or December \
                     statement, or let `tax pull --only positions` read it from the captured \
                     IRAs",
                    h.year_end.money(),
                    i.basis.money(),
                    i.in_year.money(),
                    i.out().money()
                ),
            );
        }
        if let (Some(w), Some(p)) = (&c.worksheet, &c.part_i) {
            let how =
                match p.distributed.as_ref().and_then(|d| d.pro_rata.as_ref()) {
                    None => format!(
                    "line 5 ({}) covers worksheet line 8 ({}), so Form 8606 takes line 13 from \
                     it and leaves lines 6–12 blank",
                    p.distributed.as_ref().map_or(Amount::ZERO, |d| d.line5).money(),
                    w.line8.money()
                ),
                    Some(_) => format!(
                        "line 5 is below worksheet line 8 ({}), so Form 8606 runs in full; its \
                     taxable amount ({}) is the return's and the rental allowance's, and the \
                     deduction stays as the worksheet's MAGI set it",
                        w.line8.money(),
                        c.taxable.money()
                    ),
                };
            warn.push_joined(
                "ira_worksheet_1_1",
                format!(
                    "the {who}'s contribution may not be fully deductible and the year has a \
                     conversion or distribution, so the MAGI the IRA deduction keys on counts \
                     {} taxable — Pub 590-B Worksheet 1-1, every contribution for the year \
                     treated as basis; {how}",
                    w.line9.money()
                ),
            );
        }
        if pro_rata_taxable.is_positive() {
            let matched = if h.broker_match.is_positive() {
                format!(
                    "; the {} broker match is pre-tax money with no basis — taxable whether it \
                     is converted or left in the IRA",
                    h.broker_match.money()
                )
            } else {
                String::new()
            };
            let basis_left = c.part_i.as_ref().map_or(Amount::ZERO, |p| p.line14);
            warn.push_joined(
                "ira_pro_rata",
                format!(
                    "the {who}'s December 31 traditional, SEP and SIMPLE IRA value of {}{} \
                     makes {} of the year's conversions and distributions taxable under the \
                     pro-rata rule (§ 408(d)(2); Form 8606 lines 6–10): {} taxable, against {} \
                     with no balance left on December 31; {} of basis carries to next year on \
                     line 14{matched}",
                    h.year_end.money(),
                    h.year_end_source.clause(),
                    pro_rata_taxable.money(),
                    c.taxable.money(),
                    at_zero.money(),
                    basis_left.money()
                ),
            );
        }
        if i.distributed.is_positive() {
            warn.push_joined(
                "ira_early_distribution",
                format!(
                    "the {who}'s {} of traditional IRA distributions is taxed as ordinary \
                     income; the 10% additional tax on a distribution before age 59½ (§ 72(t), \
                     Form 5329) and its exceptions are not modeled (conversions are exempt, \
                     § 408A(d)(3)(A)(ii)); federal tax withheld from it (Form 1099-R box 4) is \
                     the payment `retirement_withholding`, filled from the brokerage feeds or \
                     recorded from the 1099-R",
                    i.distributed.money()
                ),
            );
        }
        out.push(Form8606 {
            owner: i.owner,
            converted: i.converted,
            distributed: i.distributed,
            conversions: h.conversions.clone(),
            distributions: h.distributions.clone(),
            broker_match: h.broker_match,
            year_end_value: h.year_end,
            year_end_source: h.year_end_source.clone(),
            year_end_assumed,
            shares_basis,
            worksheet: c.worksheet,
            part_i: c.part_i,
            part_ii: c.part_ii,
            taxable: c.taxable,
            pro_rata_taxable,
        });
    }
    out
}

#[cfg(test)]
mod tests;
