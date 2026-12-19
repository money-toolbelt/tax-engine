//! Form 8949 rows from the realized-gains engine's pairs, the per-box
//! totals, the export's caveats, and when a book cannot be filed. The
//! pairing, the § 1091 pass and the holding period are the engine's own
//! (`estimate::realized::Pair`); this module only maps a pair to a row.
//! The file formats that write the rows are the sibling modules
//! [`super::txf`] and [`super::csv`].

use std::collections::BTreeMap;
use std::fmt;

use crate::estimate::amount::Amount;
use crate::estimate::engine::Warning;
pub use crate::estimate::realized::Term;
use crate::estimate::realized::{self, Pair, ProviderTrades, RealizedYtd, WashIdentity};
use crate::estimate::return_of_capital::{self, Payment};

/// TaxAct's import cap (the predecessor's docs/export.md), applied to every
/// format as a conservative default: the TXF importers publish no cap. The
/// other caps that document lists (Cash App 4,000, TaxSlayer 500) are not
/// checked one by one.
pub const IMPORT_ROW_LIMIT: usize = 2000;

/// What the broker's 1099-B says about basis. It picks the Form 8949 box.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Basis {
    /// Basis reported to the IRS: box A (short-term) / D (long-term).
    Reported,
    /// 1099-B issued, basis NOT reported to the IRS: box B / E.
    NotReported,
    /// No 1099-B at all: box C / F.
    NoForm,
}

impl Basis {
    /// The Form 8949 box letter. An unknown holding period has no box: `?`.
    pub fn letter(self, term: Term) -> char {
        match (self, term) {
            (_, Term::Unknown) => '?',
            (Basis::Reported, Term::Short) => 'A',
            (Basis::NotReported, Term::Short) => 'B',
            (Basis::NoForm, Term::Short) => 'C',
            (Basis::Reported, Term::Long) => 'D',
            (Basis::NotReported, Term::Long) => 'E',
            (Basis::NoForm, Term::Long) => 'F',
        }
    }

    /// The `--basis` value that selects this status.
    pub fn name(self) -> &'static str {
        match self {
            Basis::Reported => "reported",
            Basis::NotReported => "not-reported",
            Basis::NoForm => "no-form",
        }
    }
}

/// One Form 8949 row: one engine pair.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Disposition {
    pub provider: String,
    pub symbol: String,
    /// Quantity disposed of, positive millionths (the engine's unit).
    pub quantity: i64,
    /// Column (b), ISO. For a short sale the 8949 instructions ask for the
    /// date the covering property was acquired, which is the closing date.
    /// For wash-sale replacement shares it is the date their holding period
    /// runs from: the purchase date moved back by the washed shares' days
    /// held (§ 1223(3), which the Form 1099-B instructions name for these
    /// shares' holding period). Column (b) then agrees with the row's box.
    pub acquired: String,
    /// Column (c), ISO: the closing trade's date.
    pub sold: String,
    /// Column (d): the cash received, net of fees.
    pub proceeds: Amount,
    /// Column (e): the cash paid, net of fees, plus any wash-sale loss
    /// deferred into this lot from an earlier disallowance.
    pub basis: Amount,
    /// Column (g) with code W: the loss on this row disallowed by § 1091.
    /// Zero or positive.
    pub wash_disallowed: Amount,
    /// The lot was opened by a sell (a short sale or a written option).
    pub short_sale: bool,
    /// The engine's holding period for the pair.
    pub term: Term,
}

impl Disposition {
    /// A long lot: bought (cash out), then sold (cash in). A short lot: sold
    /// first (cash in), covered by the close (cash out).
    fn from_pair(pair: &Pair) -> Disposition {
        let (proceeds, cost) = if pair.short_sale {
            (pair.open_cash, -pair.close_cash)
        } else {
            (pair.close_cash, -pair.open_cash)
        };
        Disposition {
            provider: pair.provider.clone(),
            symbol: pair.symbol.clone(),
            quantity: pair.traded_quantity(),
            acquired: pair.acquired(),
            sold: pair.closed.clone(),
            proceeds,
            basis: cost + pair.wash_basis,
            wash_disallowed: pair.wash_disallowed,
            short_sale: pair.short_sale,
            term: pair.term,
        }
    }

    /// Column (h): (d) − (e) + (g).
    pub fn gain(&self) -> Amount {
        self.proceeds - self.basis + self.wash_disallowed
    }

    /// Column (a): quantity and symbol, e.g. `10 XYZ`. Runs of whitespace in
    /// a symbol (padded OCC option symbols) collapse to one space.
    pub fn description(&self) -> String {
        let symbol = self.symbol.split_whitespace().collect::<Vec<_>>().join(" ");
        format!("{} {symbol}", qty_text(self.quantity))
    }
}

/// The export's result: the rows, what was left out of them, and the
/// engine's figure they come from.
#[derive(Debug, Clone)]
pub struct Book {
    /// Ordered by sale date; ties keep pairing order.
    pub rows: Vec<Disposition>,
    /// Pairs on § 1256 contracts (the engine's `section_1256.pairs`). They
    /// belong on Form 6781 (60/40), not Form 8949, so they have no row.
    pub section_1256_pairs: usize,
    /// The engine's net of those pairs (`section_1256.matched_pl`), inside
    /// its figure but in no row.
    pub section_1256_gain: Amount,
    /// The engine's 60% of `section_1256_gain` (`section_1256.long_term`),
    /// long-term whatever the pairs' holding period (§ 1256(a)(3); Form 6781
    /// line 9).
    pub section_1256_long_gain: Amount,
    /// The part of the W adjustments whose loss moved into replacement
    /// shares still open at the end. No row of this year takes it back; it
    /// returns through those shares' basis when they close. It is the
    /// engine's `wash_sales.deferred_into_open_basis`.
    pub deferred_into_open_basis: Amount,
    /// Σ row gain.
    pub rows_gain: Amount,
    /// Σ gain of the rows whose term is Long (§ 1256 pairs excluded, like
    /// `rows_gain`).
    pub rows_long_gain: Amount,
    /// The realized-gains engine's result the rows are built from.
    pub realized: RealizedYtd,
    /// Rows whose holding period is Unknown (a date does not parse).
    pub undated_rows: usize,
    /// Warnings about the rows themselves. [`caveats`] adds the rest.
    pub warnings: Vec<Warning>,
}

impl Book {
    /// The engine's figure: short-term plus long-term.
    pub fn engine_gain(&self) -> Amount {
        self.realized.short_term + self.realized.long_term
    }

    /// The rows plus the engine's § 1256 totals equal the engine's figure,
    /// in total and in the long-term part. True by construction (the rows
    /// are the engine's other pairs, and its figure is their holding-period
    /// sums plus those totals); checked so a future change to either side
    /// cannot pass silently.
    pub fn agrees(&self) -> bool {
        self.rows_gain + self.section_1256_gain == self.engine_gain()
            && self.rows_long_gain + self.section_1256_long_gain == self.realized.long_term
    }

    /// The reconciliation in words: every term `agrees` checks, so a
    /// reader never sees two figures without the one that joins them.
    pub fn reconciliation(&self) -> String {
        sums_text(
            self.rows_gain,
            self.rows_long_gain,
            self.section_1256_gain,
            self.section_1256_long_gain,
            self.engine_gain(),
            self.realized.long_term,
        )
    }

    /// Why no file may be written from these rows, if one is known. The
    /// totals view still runs, so the reason can be seen.
    pub fn unfilable(&self) -> Option<Unfilable> {
        if !self.agrees() {
            return Some(Unfilable::EngineDivergence {
                rows: self.rows_gain,
                section_1256: self.section_1256_gain,
                engine: self.engine_gain(),
                rows_long: self.rows_long_gain,
                section_1256_long: self.section_1256_long_gain,
                engine_long: self.realized.long_term,
            });
        }
        if self.undated_rows > 0 {
            return Some(Unfilable::UndatedRows(self.undated_rows));
        }
        None
    }
}

/// A book whose rows are known to be wrong.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Unfilable {
    /// The rows (plus the § 1256 pairs left out) disagree with the
    /// realized-gains engine, in total or in the long-term part.
    EngineDivergence {
        rows: Amount,
        section_1256: Amount,
        engine: Amount,
        rows_long: Amount,
        section_1256_long: Amount,
        engine_long: Amount,
    },
    /// Rows whose date does not parse, so their holding period is unknown.
    UndatedRows(usize),
}

impl Unfilable {
    /// The warning code that names the same condition.
    pub fn code(&self) -> &'static str {
        match self {
            Unfilable::EngineDivergence { .. } => "export_engine_divergence",
            Unfilable::UndatedRows(_) => "export_undated_rows",
        }
    }
}

impl fmt::Display for Unfilable {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Unfilable::EngineDivergence {
                rows,
                section_1256,
                engine,
                rows_long,
                section_1256_long,
                engine_long,
            } => f.write_str(&sums_text(
                *rows,
                *rows_long,
                *section_1256,
                *section_1256_long,
                *engine,
                *engine_long,
            )),
            Unfilable::UndatedRows(n) => write!(
                f,
                "{n} row(s) carry a date that does not parse as YYYY-MM-DD, so their \
                 holding period is unknown"
            ),
        }
    }
}

/// The one wording of the reconciliation, shared by [`Book::reconciliation`]
/// and the divergence text.
fn sums_text(
    rows: Amount,
    rows_long: Amount,
    section_1256: Amount,
    section_1256_long: Amount,
    engine: Amount,
    engine_long: Amount,
) -> String {
    format!(
        "the rows sum to {} ({} long-term) plus {} of § 1256 pairs left out ({} long-term); \
         the realized-gains engine computes {} ({} long-term) from the same trades",
        rows.money(),
        rows_long.money(),
        section_1256.money(),
        section_1256_long.money(),
        engine.money(),
        engine_long.money()
    )
}

/// [`build_with`] under the default § 1091 identity reading.
#[cfg(test)]
pub fn build(sources: &[ProviderTrades], as_of: &str) -> Book {
    build_with(sources, as_of, WashIdentity::Exact)
}

/// Run the realized-gains engine over the year's trades and turn its pairs
/// into Form 8949 rows. `as_of` is the engine's clock: an option lot past
/// its expiration on that date is unresolved, not open. `identity` is the
/// § 1091 "substantially identical" reading the W adjustments use.
pub fn build_with(sources: &[ProviderTrades], as_of: &str, identity: WashIdentity) -> Book {
    let realized = realized::compute_with(sources, as_of, identity);
    // The § 1256 pairs go on Form 6781, not here: the engine's own totals
    // stand beside the rows, so the reconciliation checks the rows against
    // the figure the engine reports.
    let mut rows: Vec<Disposition> = realized
        .pairs
        .iter()
        .filter(|pair| pair.section_1256.is_none())
        .map(Disposition::from_pair)
        .collect();
    let section_1256_pairs = realized.section_1256.pairs;
    let section_1256_gain = realized.section_1256.matched_pl;
    let section_1256_long_gain = realized.section_1256.long_term;
    // Stable: ties keep pairing order (provider, then chronological).
    rows.sort_by(|a, b| a.sold.cmp(&b.sold));
    let rows_gain: Amount = rows.iter().map(Disposition::gain).sum();
    let rows_long_gain: Amount = rows
        .iter()
        .filter(|r| r.term == Term::Long)
        .map(Disposition::gain)
        .sum();
    let undated_rows = rows.iter().filter(|r| r.term == Term::Unknown).count();

    let mut warnings = Vec::new();
    if section_1256_pairs > 0 {
        warnings.push(Warning {
            code: "export_section_1256_excluded".into(),
            message: format!(
                "{section_1256_pairs} closed lot(s) on § 1256 contracts (index options, \
                 futures) with {} of gain are left out of the rows. They go on Form 6781, \
                 not Form 8949: {} long-term (60%) and {} short-term (40%), which the \
                 engine's figure carries; see realized_section_1256",
                section_1256_gain.money(),
                section_1256_long_gain.money(),
                (section_1256_gain - section_1256_long_gain).money()
            ),
        });
    }
    if undated_rows > 0 {
        let undated = Unfilable::UndatedRows(undated_rows);
        warnings.push(Warning {
            code: undated.code().into(),
            message: format!(
                "{undated} (box ?). Their trades were left out of the wash-sale scan. Fix the \
                 capture before filing"
            ),
        });
    }
    let mut book = Book {
        rows,
        section_1256_pairs,
        section_1256_gain,
        section_1256_long_gain,
        deferred_into_open_basis: realized.wash_sales.deferred_into_open_basis,
        rows_gain,
        rows_long_gain,
        realized,
        undated_rows,
        warnings,
    };
    if let Some(divergence @ Unfilable::EngineDivergence { .. }) = book.unfilable() {
        book.warnings.push(Warning {
            code: divergence.code().into(),
            message: format!("{divergence}. Do not file these rows until the two agree"),
        });
    }
    book
}

/// Everything a filer must know about the rows, in order: the row-level
/// warnings, the export's standing caveats, then the engine's warnings
/// (unmatched closes, unresolved options, skipped rows). `return_of_capital`
/// is the return of capital ([`return_of_capital::payments`] over the income
/// rows, which the engine never sees) of every year since the oldest lot
/// sold this year was bought: each row that sold shares held through a
/// payment is named, since its basis is the trade price's, including a lot
/// carried in from an earlier year or moved in kind from another broker.
pub fn caveats(book: &Book, basis: Basis, return_of_capital: &[Payment]) -> Vec<Warning> {
    let mut out = book.warnings.clone();
    out.push(Warning {
        code: "export_basis_assumption".into(),
        message: format!(
            "every row is placed in box {} (short-term) or {} (long-term) because --basis \
             is {}. The box is a fact of each broker's 1099-B; re-run with --basis for a \
             broker whose 1099-B says otherwise",
            basis.letter(Term::Short),
            basis.letter(Term::Long),
            basis.name()
        ),
    });
    out.push(Warning {
        code: "export_reconcile_1099b".into(),
        message: "these rows are paired from the captured trades, not read from the brokers' \
                  1099-Bs. Check each box's proceeds and basis against the 1099-B before \
                  filing: the IRS matches box A/D figures to what the broker reported. The W \
                  adjustments here span every captured account; a broker's 1099-B shows only \
                  its own"
            .into(),
    });
    let wash = &book.realized.wash_sales;
    if !book.deferred_into_open_basis.is_zero() || !wash.deferred_into_next_year.is_zero() {
        out.push(Warning {
            code: "export_wash_carried".into(),
            message: format!(
                "{} of the W adjustments moved into replacement shares still open at the \
                 end of the year, and {} into shares bought in the next year within 30 days \
                 of a December sale (IRC § 1091(a)). No row of this year takes it back; it \
                 raises those shares' basis when they are sold",
                book.deferred_into_open_basis.money(),
                wash.deferred_into_next_year.money()
            ),
        });
    }
    if !wash.disallowed_by_retirement.is_zero() {
        out.push(Warning {
            code: "export_wash_retirement".into(),
            message: format!(
                "{} of the W adjustments is loss washed by a purchase in a retirement \
                 account (IRC § 1091(a); Rev. Rul. 2008-5). It is disallowed for good: no \
                 replacement's basis takes it. The broker's 1099-B will not show it, since \
                 the replacement is in another account, so keep code W and the amount in \
                 column (g) on those rows",
                wash.disallowed_by_retirement.money()
            ),
        });
    }
    if !wash.carried_in.is_zero() {
        out.push(Warning {
            code: "export_wash_carried_in".into(),
            message: format!(
                "{} of the rows' basis is loss disallowed on an earlier year's sale and \
                 deferred into the shares these rows sold (IRC § 1091(d)); their date \
                 acquired includes the washed shares' holding period (§ 1223(3)). The \
                 broker's 1099-B shows it only when the wash was inside one account",
                wash.carried_in.money()
            ),
        });
    }
    let sold = return_of_capital::sold_across(
        return_of_capital,
        &book.realized.pairs,
        &book.realized.transfers,
    );
    if let Some(note) = return_of_capital::sold_note(&sold) {
        // Form 8949 instructions, column (g), code B.
        let step = match basis {
            Basis::Reported => {
                "the 1099-B reported the basis to the IRS (box A or D), so keep its basis \
                 in column (e) and enter the reduction as a positive adjustment in column \
                 (g) with code B"
            }
            Basis::NotReported | Basis::NoForm => {
                "enter the basis less what the shares received in column (e), with no \
                 adjustment for it"
            }
        };
        out.push(Warning {
            code: "export_return_of_capital".into(),
            message: format!(
                "{note}. These rows carry the trade-price basis. Where the 1099-B's basis \
                 already took the return of capital, file the 1099-B's figures; otherwise \
                 {step}"
            ),
        });
    }
    if book.rows.len() > IMPORT_ROW_LIMIT {
        out.push(Warning {
            code: "export_row_limit".into(),
            message: format!(
                "{} rows is more than TaxAct's {IMPORT_ROW_LIMIT}-row import cap, applied to \
                 every format as a conservative default. Enter one summary line per box \
                 instead and attach the CSV statement (Form 8949 instructions, Exception 2)",
                book.rows.len()
            ),
        });
    }
    out.extend(book.realized.warnings.iter().cloned());
    out
}

/// Millionths → the shortest exact decimal (`10`, `0.5`, `1.000001`).
fn qty_text(millionths: i64) -> String {
    let whole = millionths / 1_000_000;
    let frac = (millionths % 1_000_000).abs();
    if frac == 0 {
        return whole.to_string();
    }
    let digits = format!("{frac:06}");
    let digits = digits.trim_end_matches('0');
    let sign = if millionths < 0 && whole == 0 {
        "-"
    } else {
        ""
    };
    format!("{sign}{whole}.{digits}")
}

/// One Form 8949 box's totals: the summary line a filer types in when the
/// software cannot import rows.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BoxTotal {
    /// A–F, or `?` for rows whose holding period is unknown.
    pub letter: char,
    pub rows: usize,
    pub proceeds: Amount,
    pub basis: Amount,
    pub adjustments: Amount,
    pub gain: Amount,
}

/// Per-box totals in box order (A…F, then `?`); boxes with no rows are
/// left out. Undated rows total under `?`, never inside a real box.
pub fn totals(rows: &[Disposition], basis: Basis) -> Vec<BoxTotal> {
    let mut by_box: BTreeMap<(bool, char), BoxTotal> = BTreeMap::new();
    for row in rows {
        let letter = basis.letter(row.term);
        let t = by_box.entry((letter == '?', letter)).or_insert(BoxTotal {
            letter,
            rows: 0,
            proceeds: Amount::ZERO,
            basis: Amount::ZERO,
            adjustments: Amount::ZERO,
            gain: Amount::ZERO,
        });
        t.rows += 1;
        t.proceeds += row.proceeds;
        t.basis += row.basis;
        t.adjustments += row.wash_disallowed;
        t.gain += row.gain();
    }
    by_box.into_values().collect()
}

#[cfg(test)]
pub(crate) mod tests;
