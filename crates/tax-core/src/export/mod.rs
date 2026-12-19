//! Form 8949 export: the year's captured trades as per-lot dispositions,
//! written in the file formats consumer tax software can import. It is the
//! bridge that lets a filer use the numbers `tax` already computes without
//! re-entering them, before `tax` computes a whole return itself.
//!
//! ## Where the rows come from
//!
//! The realized-gains engine (`estimate::realized::compute`) pairs the
//! year's trades and runs the § 1091 pass; it keeps every matched slice as
//! a `Pair` with its wash adjustments and holding period, and its
//! `short_term + long_term` is the sum of those pairs. [`rows::build_with`]
//! maps each pair outside § 1256 to one Form 8949 row, so the figure and
//! the rows are one computation. A disallowed loss is the row's
//! column (g) adjustment with code W; loss deferred into replacement shares
//! raises the basis of the rows that later sell those specific shares; the
//! part deferred into shares still open at year end is carried
//! (`deferred_into_open_basis`).
//!
//! Pairs on § 1256 contracts (index options, futures) get no row: they go
//! on Form 6781, not Form 8949. They are counted, and their gain is named.
//!
//! ## What a row cannot know
//!
//! - **The Form 8949 box.** Whether the broker reported basis to the IRS
//!   (box A/D), reported a 1099-B without basis (B/E), or issued none (C/F)
//!   is a fact of the broker's 1099-B, not of the trades. The caller states
//!   it ([`rows::Basis`]); there is no default. `Reported` is what covered
//!   stock and option lots at US brokers usually are.
//! - **Lots opened before the year.** A close with no opening in the year's
//!   capture has no basis here. It is left out, and the engine's
//!   `realized_unmatched_closes` warning names it. The broker's 1099-B has
//!   those rows.
//! - **Return of capital.** A row's basis is the trade price's, which a
//!   return of capital does not lower, and the engine never sees income
//!   rows. Pass the payments ([`crate::estimate::return_of_capital::payments`])
//!   to [`rows::caveats`], which names each row sold after its shares were
//!   held through one. The writers do not adjust the basis.
//! - **A date that does not parse.** The row's holding period is
//!   [`rows::Term::Unknown`] and its box is `?`. [`rows::Book::unfilable`]
//!   reports it, and the writers refuse the book with that reason.
//!
//! Every writer takes the whole [`rows::Book`] and returns
//! `Result<String, rows::Unfilable>`: a book whose rows disagree with the
//! engine, or that holds an undated row, writes no file.
//!
//! ## Formats
//!
//! - [`txf::txf`]: Tax Exchange Format v042 (the spec is Intuit's; mirror at
//!   <https://taxdataexchange.org/docs/txf/v042/txf-spec.html>). Record
//!   format 5 for every row, as the spec's Example 2 allows. Refnums
//!   321/711/712 (short-term, boxes A/B/C) and 323/713/714 (long-term, D/E/F).
//!   Only desktop TurboTax and desktop H&R Block import TXF.
//! - [`csv::csv`]: a Form 8949 statement, one row per lot, with TaxAct's field
//!   names. TaxAct's CSV importer maps any column names through drop-downs.
//!   The same file, printed to PDF, is the statement FreeTaxUSA attaches to
//!   summary entries.
//! - [`csv::cashapp_csv`]: the seven-column layout Cash App Taxes' CSV upload
//!   expects.
//! - [`rows::totals`]: one summary line per box, for software with no file import
//!   (FreeTaxUSA).
//!
//! The predecessor's docs/export.md lists which filer accepts which format,
//! with sources.

pub mod csv;
pub mod rows;
pub mod txf;

use crate::estimate::amount::Amount;

/// Cents → `1234.56` / `-0.05`: no currency sign, no thousands separator.
fn plain(amount: Amount) -> String {
    let c = amount.cents();
    let sign = if c < 0 { "-" } else { "" };
    let c = c.unsigned_abs();
    format!("{sign}{}.{:02}", c / 100, c % 100)
}

/// ISO `YYYY-MM-DD` → `MM/DD/YYYY`, the date form TXF and every US filer's
/// CSV importer read. A malformed date passes through unchanged so the
/// importer rejects it visibly.
fn us_date(iso: &str) -> String {
    match (iso.get(..4), iso.get(5..7), iso.get(8..10)) {
        (Some(y), Some(m), Some(d)) if iso.len() == 10 => format!("{m}/{d}/{y}"),
        _ => iso.to_string(),
    }
}

#[cfg(test)]
mod test_support {
    /// A written file with its CRLF line ends turned to LF, for comparing
    /// against an LF golden file.
    pub fn lf(s: &str) -> String {
        s.replace("\r\n", "\n")
    }

    /// Every line of a written file ends CRLF.
    pub fn assert_crlf(s: &str) {
        assert!(s.ends_with("\r\n"));
        assert_eq!(
            s.matches('\n').count(),
            s.matches("\r\n").count(),
            "a bare LF slipped in"
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn money_and_dates_render_for_importers() {
        let amt = |s: &str| Amount::parse(s).unwrap();
        assert_eq!(plain(amt("-0.05")), "-0.05");
        assert_eq!(plain(amt("1234.5")), "1234.50");
        assert_eq!(us_date("2026-01-05"), "01/05/2026");
        assert_eq!(us_date("bad"), "bad");
    }
}
