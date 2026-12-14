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
/// (unmatched closes, unresolved options, skipped rows).
pub fn caveats(book: &Book, basis: Basis) -> Vec<Warning> {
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
pub(crate) mod tests {
    use super::*;
    use crate::estimate::realized::{parse_qty, CashSigning, Effect, Trade};

    pub(crate) fn amt(s: &str) -> Amount {
        Amount::parse(s).unwrap()
    }

    pub(crate) fn trade(date: &str, symbol: &str, qty: &str, net: &str, effect: Effect) -> Trade {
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

    pub(crate) fn of(provider: &str, trades: Vec<Trade>) -> ProviderTrades {
        ProviderTrades {
            provider: provider.into(),
            trades,
            ..ProviderTrades::default()
        }
    }

    pub(crate) const EOY: &str = "2026-12-31";

    /// The golden book: every row shape the export writes, all dummy
    /// figures, hand-computed below.
    ///
    /// - XYZ: buy 10 for 1000.00, sell 10 for 1250.00 → +250.00.
    /// - ABC: buy 10 for 1000.00, sell 4 for 480.00 → basis 400.00, +80.00;
    ///   6 stay open.
    /// - LMN: two lots (5 for 500.00 on 04-01, 5 for 550.00 on 04-02), one
    ///   sale of 10 for 1100.00 on 04-10 → two rows, 550.00 each:
    ///   +50.00 and 0.00.
    /// - DEF: buy 10 for 1000.00 on 06-01, sell 10 for 900.00 on 06-10
    ///   (−100.00), buy 10 again for 950.00 on 06-20 (the replacement),
    ///   sell those 10 for 1000.00 on 07-15. The 100.00 loss is disallowed
    ///   (W) and moves into the replacement's basis: 950.00 + 100.00 =
    ///   1050.00, so the second sale shows −50.00. Net −50.00, the same as
    ///   the plain cash flows.
    /// - SPY OPT: write 1 contract for 300.00 on 08-03, buy it back for
    ///   120.00 on 08-17 → a short sale, +180.00, both dates 08-17.
    /// - OLD: a close with no opening in the year → no row.
    ///
    /// Σ = 250 + 80 + 50 + 0 − 50 + 180 = 510.00 = the engine's short_term.
    pub(crate) fn golden_book() -> Book {
        let schw = of(
            "schw",
            vec![
                trade("2026-02-02", "OLD", "-5", "700.00", Effect::Closing),
                trade("2026-03-02", "XYZ", "10", "-1000.00", Effect::Opening),
                trade("2026-03-09", "XYZ", "-10", "1250.00", Effect::Closing),
                trade("2026-04-01", "LMN", "5", "-500.00", Effect::Opening),
                trade("2026-04-02", "LMN", "5", "-550.00", Effect::Opening),
                trade("2026-04-10", "LMN", "-10", "1100.00", Effect::Closing),
                trade("2026-05-01", "ABC", "10", "-1000.00", Effect::Opening),
                trade("2026-05-03", "ABC", "-4", "480.00", Effect::Closing),
                trade(
                    "2026-08-03",
                    "SPY   261218C00500000",
                    "-1",
                    "300.00",
                    Effect::Opening,
                ),
                trade(
                    "2026-08-17",
                    "SPY   261218C00500000",
                    "1",
                    "-120.00",
                    Effect::Closing,
                ),
            ],
        );
        let rhd = of(
            "rhd",
            vec![
                trade("2026-06-01", "DEF", "10", "-1000.00", Effect::Infer),
                trade("2026-06-10", "DEF", "-10", "900.00", Effect::Infer),
                trade("2026-06-20", "DEF", "10", "-950.00", Effect::Infer),
                trade("2026-07-15", "DEF", "-10", "1000.00", Effect::Infer),
            ],
        );
        build(&[rhd, schw], EOY)
    }

    #[test]
    fn golden_rows_reconcile_with_the_engine() {
        let book = golden_book();
        assert!(book.warnings.is_empty(), "{:?}", book.warnings);
        assert!(book.agrees());
        assert_eq!(book.rows_gain, amt("510.00"));
        assert_eq!(book.realized.short_term, amt("510.00"));
        assert_eq!(book.deferred_into_open_basis, Amount::ZERO);
        assert_eq!(book.rows.len(), 7, "OLD has no row");
        let def: Vec<_> = book.rows.iter().filter(|r| r.symbol == "DEF").collect();
        assert_eq!(def[0].wash_disallowed, amt("100.00"));
        assert_eq!(def[0].gain(), Amount::ZERO);
        assert_eq!(def[1].basis, amt("1050.00"));
        assert_eq!(def[1].gain(), amt("-50.00"));
        let spy = book.rows.iter().find(|r| r.short_sale).unwrap();
        assert_eq!(
            (spy.acquired.as_str(), spy.sold.as_str()),
            ("2026-08-17", "2026-08-17")
        );
        assert_eq!((spy.proceeds, spy.basis), (amt("300.00"), amt("120.00")));
    }

    /// A date-only feed listing same-day closes before their openings
    /// still writes one row per round trip, and the rows reconcile with the
    /// engine to the cent: proceeds 1300.00 + 100.00, basis 1000.00 +
    /// 40.00 (the bought-back call), gain 300.00 + 60.00.
    #[test]
    fn same_day_closes_listed_first_reconcile_to_the_cent() {
        let book = build(
            &[of(
                "schw",
                vec![
                    trade("2026-04-01", "XYZ", "-10", "1300.00", Effect::Closing),
                    trade("2026-04-01", "XYZ", "10", "-1000.00", Effect::Opening),
                    trade(
                        "2026-04-01",
                        "SPY   261218C00500000",
                        "1",
                        "-40.00",
                        Effect::Closing,
                    ),
                    trade(
                        "2026-04-01",
                        "SPY   261218C00500000",
                        "-1",
                        "100.00",
                        Effect::Opening,
                    ),
                ],
            )],
            EOY,
        );
        assert!(book.agrees(), "{}", book.reconciliation());
        assert_eq!(book.rows.len(), 2);
        assert_eq!(book.rows_gain, amt("360.00"));
        assert_eq!(book.realized.short_term, amt("360.00"));
        assert_eq!(book.realized.unmatched_closes, 0);
        assert!(book.realized.open_lots.is_empty());
        let t = totals(&book.rows, Basis::Reported);
        assert_eq!(
            (t[0].proceeds, t[0].basis),
            (amt("1400.00"), amt("1040.00"))
        );
    }

    #[test]
    fn totals_sum_per_box() {
        let book = golden_book();
        let t = totals(&book.rows, Basis::Reported);
        assert_eq!(t.len(), 1);
        assert_eq!(t[0].letter, 'A');
        assert_eq!(t[0].rows, 7);
        assert_eq!(t[0].proceeds, amt("5030.00"));
        assert_eq!(t[0].basis, amt("4620.00"));
        assert_eq!(t[0].adjustments, amt("100.00"));
        assert_eq!(t[0].gain, amt("510.00"));
        let b = totals(&book.rows, Basis::NoForm);
        assert_eq!(b[0].letter, 'C');
    }

    #[test]
    fn basis_picks_the_box() {
        assert_eq!(Basis::NotReported.letter(Term::Short), 'B');
        assert_eq!(Basis::NotReported.letter(Term::Long), 'E');
        assert_eq!(Basis::NoForm.letter(Term::Unknown), '?');
        assert_eq!(Basis::NotReported.name(), "not-reported");
    }

    /// A pair held more than a year: the row takes the engine's Long term
    /// (box D), and the long-term part reconciles with the engine's
    /// `long_term`, not only the total.
    #[test]
    fn a_long_term_pair_is_a_long_term_row() {
        let book = build(
            &[of(
                "schw",
                vec![
                    trade("2025-03-02", "XYZ", "10", "-1000.00", Effect::Opening),
                    trade("2026-03-09", "XYZ", "-10", "1250.00", Effect::Closing),
                    trade("2026-03-02", "ABC", "10", "-1000.00", Effect::Opening),
                    trade("2026-03-09", "ABC", "-10", "1100.00", Effect::Closing),
                ],
            )],
            EOY,
        );
        let xyz = book.rows.iter().find(|r| r.symbol == "XYZ").unwrap();
        assert_eq!(xyz.term, Term::Long);
        assert_eq!(book.rows_long_gain, amt("250.00"));
        assert_eq!(book.section_1256_long_gain, Amount::ZERO);
        assert_eq!(book.realized.long_term, amt("250.00"));
        assert_eq!(book.realized.short_term, amt("100.00"));
        assert!(book.agrees());
        assert_eq!(book.unfilable(), None);
        let letters: Vec<char> = totals(&book.rows, Basis::Reported)
            .iter()
            .map(|t| t.letter)
            .collect();
        assert_eq!(letters, ['A', 'D']);

        // The same total split differently between the terms is a divergence.
        let mut split = book.clone();
        split.rows_long_gain = Amount::ZERO;
        assert!(matches!(
            split.unfilable(),
            Some(Unfilable::EngineDivergence { .. })
        ));
    }

    /// A wash replacement's row (§ 1223(3)): column (b) is the tacked
    /// date and the box follows it. The replacement bought 2025-09-15 takes
    /// on 184 days, so it reads acquired 2025-03-15 and, sold 2026-03-16,
    /// lands in box D with its W-carried basis; the washed sale stays in A.
    #[test]
    fn a_wash_replacement_row_carries_the_tacked_date_and_box() {
        let book = build(
            &[of(
                "schw",
                vec![
                    trade("2025-03-01", "TCK", "10", "-1000.00", Effect::Opening),
                    trade("2025-09-01", "TCK", "-10", "600.00", Effect::Closing),
                    trade("2025-09-15", "TCK", "10", "-650.00", Effect::Opening),
                    trade("2026-03-16", "TCK", "-10", "700.00", Effect::Closing),
                ],
            )],
            EOY,
        );
        let rows: Vec<(&str, &str, char, Amount, Amount)> = book
            .rows
            .iter()
            .map(|r| {
                (
                    r.acquired.as_str(),
                    r.sold.as_str(),
                    Basis::Reported.letter(r.term),
                    r.basis,
                    r.gain(),
                )
            })
            .collect();
        assert_eq!(
            rows,
            vec![
                (
                    "2025-03-01",
                    "2025-09-01",
                    'A',
                    amt("1000.00"),
                    Amount::ZERO
                ),
                (
                    "2025-03-15",
                    "2026-03-16",
                    'D',
                    amt("1050.00"),
                    amt("-350.00")
                ),
            ]
        );
        assert_eq!(book.rows_long_gain, amt("-350.00"));
        assert!(book.agrees());
    }

    #[test]
    fn a_divergent_or_undated_book_is_unfilable() {
        let mut book = golden_book();
        assert_eq!(book.unfilable(), None);
        book.rows_gain += Amount::from_cents(1);
        let divergence = book.unfilable().unwrap();
        assert!(matches!(
            divergence,
            Unfilable::EngineDivergence { rows, engine, .. }
                if rows == amt("510.01") && engine == amt("510.00")
        ));
        assert_eq!(divergence.code(), "export_engine_divergence");
        let mut book = golden_book();
        book.undated_rows = 2;
        assert_eq!(book.unfilable(), Some(Unfilable::UndatedRows(2)));
    }

    /// A replacement still OPEN at the end keeps the deferred loss out of
    /// every row, exactly as the engine keeps it out of short_term's pairs
    /// and adds it back.
    #[test]
    fn a_loss_washed_into_an_open_lot_is_carried() {
        let book = build(
            &[of(
                "schw",
                vec![
                    trade("2026-06-01", "DEF", "10", "-1000.00", Effect::Opening),
                    trade("2026-06-10", "DEF", "-10", "900.00", Effect::Closing),
                    trade("2026-06-20", "DEF", "10", "-950.00", Effect::Opening),
                ],
            )],
            EOY,
        );
        assert_eq!(book.rows.len(), 1);
        assert_eq!(book.rows[0].wash_disallowed, amt("100.00"));
        assert_eq!(book.rows[0].gain(), Amount::ZERO);
        assert_eq!(book.deferred_into_open_basis, amt("100.00"));
        assert!(book.agrees());
        assert!(book.warnings.is_empty());
    }

    /// A loss washed by a purchase in a retirement account: the losing row
    /// carries code W with the disallowed loss in column (g), no row and no
    /// open lot takes it back, and a caveat says the broker's 1099-B will
    /// not show it (the replacement is in another account; Rev. Rul.
    /// 2008-5). The rows still agree with the engine.
    #[test]
    fn a_loss_washed_by_an_ira_purchase_carries_code_w() {
        let mut schw = of(
            "schw",
            vec![
                trade("2026-06-01", "DEF", "10", "-1000.00", Effect::Opening),
                trade("2026-06-10", "DEF", "-10", "900.00", Effect::Closing),
            ],
        );
        let mut bought = trade("2026-06-20", "DEF", "10", "-950.00", Effect::Opening);
        bought.account = Some("SAMPLE09".into());
        schw.wash_only = vec![realized::WashOnlyTrade {
            trade: bought,
            retirement: true,
            owner: crate::estimate::account_tax::WashOwner::Household,
        }];
        let book = build(&[schw], EOY);
        assert_eq!(book.rows.len(), 1);
        assert_eq!(book.rows[0].wash_disallowed, amt("100.00"));
        assert_eq!(book.rows[0].gain(), Amount::ZERO);
        assert_eq!(book.deferred_into_open_basis, Amount::ZERO);
        assert!(book.realized.open_lots.is_empty());
        assert!(book.agrees(), "{}", book.reconciliation());
        let csv = super::super::csv::csv(&book.rows, Basis::Reported);
        let row = csv.lines().nth(1).expect("one row");
        assert!(row.contains(",W,W,100.00,"), "{row}");
        let warnings = caveats(&book, Basis::Reported);
        let w = warnings
            .iter()
            .find(|w| w.code == "export_wash_retirement")
            .expect("the retirement wash is named");
        assert!(w.message.contains("$100.00"), "{}", w.message);
        assert!(
            w.message.contains("1099-B will not show it"),
            "{}",
            w.message
        );
        assert!(!warnings.iter().any(|w| w.code == "export_wash_carried"));
    }

    /// Half the replacement closes within the year: half the deferred loss
    /// raises that row's basis, half stays carried.
    #[test]
    fn a_partly_closed_replacement_splits_the_deferral() {
        let book = build(
            &[of(
                "schw",
                vec![
                    trade("2026-06-01", "DEF", "10", "-1000.00", Effect::Opening),
                    trade("2026-06-10", "DEF", "-10", "900.00", Effect::Closing),
                    trade("2026-06-20", "DEF", "10", "-950.00", Effect::Opening),
                    trade("2026-07-15", "DEF", "-5", "500.00", Effect::Closing),
                ],
            )],
            EOY,
        );
        assert_eq!(book.rows[1].basis, amt("525.00"), "475.00 + 50.00");
        assert_eq!(book.deferred_into_open_basis, amt("50.00"));
        assert!(book.agrees());
        assert!(book.warnings.is_empty());
    }

    /// The broad reading reaches the rows: a call sold at a loss and another
    /// strike's call bought and sold after it. Exact leaves both rows
    /// unadjusted; broad puts the W on the first and the basis on the second,
    /// and both books reconcile with their own engine run.
    #[test]
    fn the_broad_reading_moves_the_w_adjustment_onto_the_rows() {
        let option = |date: &str, symbol: &str, qty: &str, net: &str, effect: Effect| {
            let mut t = trade(date, symbol, qty, net, effect);
            t.expires = Some("2026-12-18".into());
            t
        };
        let book = |identity: WashIdentity| {
            build_with(
                &[of(
                    "schw",
                    vec![
                        option(
                            "2026-06-01",
                            "OPT 2026-12-18 call 50.00",
                            "1",
                            "-500.00",
                            Effect::Opening,
                        ),
                        option(
                            "2026-06-10",
                            "OPT 2026-12-18 call 50.00",
                            "-1",
                            "300.00",
                            Effect::Closing,
                        ),
                        option(
                            "2026-06-20",
                            "OPT 2026-12-18 call 55.00",
                            "1",
                            "-200.00",
                            Effect::Opening,
                        ),
                        option(
                            "2026-07-15",
                            "OPT 2026-12-18 call 55.00",
                            "-1",
                            "250.00",
                            Effect::Closing,
                        ),
                    ],
                )],
                EOY,
                identity,
            )
        };
        let exact = book(WashIdentity::Exact);
        assert_eq!(exact.rows[0].wash_disallowed, Amount::ZERO);
        assert_eq!(exact.rows[1].basis, amt("200.00"));
        assert!(exact.agrees());
        let broad = book(WashIdentity::Broad);
        assert_eq!(broad.rows[0].wash_disallowed, amt("200.00"));
        assert_eq!(broad.rows[1].basis, amt("400.00"), "200.00 + 200.00");
        assert_eq!(
            broad.rows_gain, exact.rows_gain,
            "an intra-year wash nets out"
        );
        assert!(broad.agrees());
    }

    /// A close that nets to a loss across a gaining and a losing lot: the W
    /// adjustment lands on the losing row only, and it is that row's WHOLE
    /// loss — § 1091 tests each lot sold, so the gaining lot neither offsets
    /// the loss nor uses up replacement shares (Pub 550, "Wash Sales").
    #[test]
    fn the_wash_adjustment_skips_a_gaining_slice() {
        let book = build(
            &[of(
                "schw",
                vec![
                    trade("2026-06-01", "DEF", "5", "-400.00", Effect::Opening),
                    trade("2026-06-02", "DEF", "5", "-700.00", Effect::Opening),
                    trade("2026-06-10", "DEF", "-10", "1000.00", Effect::Closing),
                    trade("2026-06-20", "DEF", "10", "-950.00", Effect::Opening),
                    trade("2026-07-15", "DEF", "-10", "1000.00", Effect::Closing),
                ],
            )],
            EOY,
        );
        // Slices: +100.00 and −200.00. The losing 5 shares are replaced by
        // the first 5 of the 06-20 shares, so all 200.00 is disallowed and
        // rides those 5: the 07-15 sale splits into their row (basis and
        // holding period carried, acquired 06-20 less the 8 days held) and
        // a plain row for the other 5.
        assert_eq!(book.rows[0].wash_disallowed, Amount::ZERO);
        assert_eq!(book.rows[1].wash_disallowed, amt("200.00"));
        let sale: Vec<(i64, &str, Amount)> = book.rows[2..]
            .iter()
            .map(|r| (r.quantity, r.acquired.as_str(), r.basis))
            .collect();
        assert_eq!(
            sale,
            vec![
                (5_000_000, "2026-06-12", amt("675.00")), // 475.00 + 200.00
                (5_000_000, "2026-06-20", amt("475.00")),
            ]
        );
        assert!(book.agrees());
        assert!(book.warnings.is_empty());
    }

    /// An option lot past expiry with no close is unresolved: no row.
    #[test]
    fn an_expired_option_lot_has_no_row() {
        let mut open = trade("2026-03-02", "XYZ C", "1", "-200.00", Effect::Opening);
        open.expires = Some("2026-03-20".into());
        let book = build(&[of("schw", vec![open])], EOY);
        assert!(book.rows.is_empty());
        assert!(book.agrees());
    }

    /// A § 1256 contract (an SPX option) pairs in the engine but has no
    /// Form 8949 row: it is counted, its gain named, and the rows plus it
    /// still equal the engine's figure.
    #[test]
    fn a_section_1256_pair_has_no_row() {
        let mut open = trade(
            "2026-03-02",
            "SPX 2026-12-18 call 5000.00",
            "1",
            "-900.00",
            Effect::Opening,
        );
        let mut close = trade(
            "2026-03-09",
            "SPX 2026-12-18 call 5000.00",
            "-1",
            "1200.00",
            Effect::Closing,
        );
        open.expires = Some("2026-12-18".into());
        close.expires = Some("2026-12-18".into());
        let book = build(
            &[of(
                "schw",
                vec![
                    open,
                    close,
                    trade("2026-03-02", "XYZ", "10", "-1000.00", Effect::Opening),
                    trade("2026-03-09", "XYZ", "-10", "1250.00", Effect::Closing),
                ],
            )],
            EOY,
        );
        assert_eq!(book.rows.len(), 1);
        assert_eq!(book.rows[0].symbol, "XYZ");
        assert_eq!(book.section_1256_pairs, 1);
        assert_eq!(book.section_1256_gain, amt("300.00"));
        assert_eq!(book.engine_gain(), amt("550.00"));
        assert!(book.agrees());
        assert_eq!(book.warnings[0].code, "export_section_1256_excluded");
        // The words name the § 1256 term that joins the two figures: held a
        // week, the SPX gain is still 60% long-term.
        assert_eq!(
            book.reconciliation(),
            "the rows sum to $250.00 ($0.00 long-term) plus $300.00 of § 1256 pairs left \
             out ($180.00 long-term); the realized-gains engine computes $550.00 ($180.00 \
             long-term) from the same trades"
        );
    }

    /// A § 1256 pair held over a year: its gain is in neither `rows_gain`
    /// nor `rows_long_gain`, and the long-term check adds back its 60%
    /// beside them — the holding period does not make it all long-term.
    #[test]
    fn a_long_term_section_1256_pair_reconciles_beside_the_rows() {
        let open = trade("2025-03-02", "/ESH27", "1", "-900.00", Effect::Opening);
        let close = trade("2026-03-09", "/ESH27", "-1", "1200.00", Effect::Closing);
        let book = build(&[of("schw", vec![open, close])], EOY);
        assert!(book.rows.is_empty());
        assert_eq!(book.rows_long_gain, Amount::ZERO);
        assert_eq!(book.section_1256_long_gain, amt("180.00"));
        assert_eq!(book.realized.long_term, amt("180.00"));
        assert_eq!(book.realized.short_term, amt("120.00"));
        assert!(book.agrees());
    }

    /// A trade whose date does not parse still pairs (the engine counts its
    /// P/L), but its row is Unknown: box `?`, counted and named.
    #[test]
    fn an_undated_row_is_counted_and_named() {
        let book = build(
            &[of(
                "schw",
                vec![
                    trade("2026-03-02", "XYZ", "10", "-1000.00", Effect::Opening),
                    trade("2026-13-45", "XYZ", "-10", "1250.00", Effect::Closing),
                ],
            )],
            EOY,
        );
        assert_eq!(book.rows.len(), 1);
        assert_eq!(book.undated_rows, 1);
        assert_eq!(book.rows[0].term, Term::Unknown);
        assert!(book.agrees());
        assert_eq!(book.unfilable(), Some(Unfilable::UndatedRows(1)));
        assert_eq!(book.warnings[0].code, "export_undated_rows");
        let t = totals(&book.rows, Basis::Reported);
        assert_eq!(
            t[0].letter, '?',
            "an undated row is never folded into box A"
        );
    }

    fn round_trips(n: usize) -> Book {
        let mut trades = Vec::new();
        for i in 0..n {
            let symbol = format!("S{i}");
            trades.push(trade(
                "2026-03-02",
                &symbol,
                "1",
                "-100.00",
                Effect::Opening,
            ));
            trades.push(trade(
                "2026-03-09",
                &symbol,
                "-1",
                "110.00",
                Effect::Closing,
            ));
        }
        build(&[of("p", trades)], EOY)
    }

    fn codes(w: &[Warning]) -> Vec<&str> {
        w.iter().map(|w| w.code.as_str()).collect()
    }

    #[test]
    fn more_rows_than_the_importers_take_is_named() {
        let at = round_trips(IMPORT_ROW_LIMIT);
        assert!(!codes(&caveats(&at, Basis::Reported)).contains(&"export_row_limit"));
        let over = round_trips(IMPORT_ROW_LIMIT + 1);
        assert!(codes(&caveats(&over, Basis::Reported)).contains(&"export_row_limit"));
    }

    #[test]
    fn caveats_follow_the_basis_and_end_with_the_engine_warnings() {
        let book = golden_book();
        let c = caveats(&book, Basis::NotReported);
        assert!(c[0].message.contains("box B (short-term) or E (long-term)"));
        assert!(c[0].message.contains("not-reported"));
        let tail = &c[c.len() - book.realized.warnings.len()..];
        assert_eq!(codes(tail), codes(&book.realized.warnings));
    }

    #[test]
    fn quantities_render_exactly() {
        assert_eq!(qty_text(10_000_000), "10");
        assert_eq!(qty_text(500_000), "0.5");
        assert_eq!(qty_text(1_000_001), "1.000001");
    }
}
