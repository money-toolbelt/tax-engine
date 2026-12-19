//! TXF v042 writer for Form 8949 rows ([`super::rows::Disposition`]).

use super::rows::{Basis, Book, Term, Unfilable};
use super::{plain, us_date};

/// TXF v042. The header names the version, the exporting program and the
/// export date; each row is one detail (`TD`) record in format 5: security,
/// date acquired, date sold, cost basis, sales net, and the disallowed wash
/// amount (an empty `$` line when there is none, per the spec's Example 2).
/// Lines end CRLF, the Windows convention of the Quicken files TurboTax and
/// H&R Block were built to read. A book with a known reason
/// ([`Book::unfilable`]) is refused with that reason, and nothing is written.
pub fn txf(
    book: &Book,
    basis: Basis,
    program: &str,
    export_date_iso: &str,
) -> Result<String, Unfilable> {
    if let Some(why) = book.unfilable() {
        return Err(why);
    }
    let mut out = String::new();
    let mut line = |s: &str| {
        out.push_str(s);
        out.push_str("\r\n");
    };
    line("V042");
    line(&format!("A{program}"));
    line(&format!("D {}", us_date(export_date_iso)));
    line("^");
    for row in &book.rows {
        line("TD");
        line(&format!("N{}", refnum(basis, row.term)));
        line("C1");
        line("L1");
        line(&format!("P{}", row.description()));
        line(&format!("D{}", us_date(&row.acquired)));
        line(&format!("D{}", us_date(&row.sold)));
        line(&format!("${}", plain(row.basis)));
        line(&format!("${}", plain(row.proceeds)));
        if row.wash_disallowed.is_zero() {
            line("$");
        } else {
            line(&format!("${}", plain(row.wash_disallowed)));
        }
        line("^");
    }
    Ok(out)
}

/// The TXF v042 refnum (spec entries of 11/30/2011): 321/711/712
/// short-term, 323/713/714 long-term, 673/715/716 holding period unknown,
/// each triple in Form 8949 box order (basis reported, not reported, no
/// 1099-B).
fn refnum(basis: Basis, term: Term) -> u16 {
    match (basis, term) {
        (Basis::Reported, Term::Short) => 321,
        (Basis::NotReported, Term::Short) => 711,
        (Basis::NoForm, Term::Short) => 712,
        (Basis::Reported, Term::Long) => 323,
        (Basis::NotReported, Term::Long) => 713,
        (Basis::NoForm, Term::Long) => 714,
        (Basis::Reported, Term::Unknown) => 673,
        (Basis::NotReported, Term::Unknown) => 715,
        (Basis::NoForm, Term::Unknown) => 716,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::export::rows::tests::golden_book;
    use crate::export::test_support::{assert_crlf, lf};

    #[test]
    fn txf_matches_the_golden_file() {
        let book = golden_book();
        let out = txf(&book, Basis::Reported, "tax-cli test", "2026-09-23").expect("filable");
        assert_crlf(&out);
        assert_eq!(lf(&out), include_str!("testdata/form8949.txf.golden"));
    }

    /// A book with undated rows is refused: refnums 673/715/716 are never
    /// written through the public writer.
    #[test]
    fn an_undated_book_is_refused() {
        let mut book = golden_book();
        book.undated_rows = 2;
        assert_eq!(
            txf(&book, Basis::Reported, "tax-cli test", "2026-09-23"),
            Err(Unfilable::UndatedRows(2))
        );
    }

    #[test]
    fn basis_and_term_pick_the_refnum() {
        assert_eq!(refnum(Basis::NoForm, Term::Short), 712);
        assert_eq!(refnum(Basis::NoForm, Term::Long), 714);
        assert_eq!(refnum(Basis::Reported, Term::Long), 323);
        assert_eq!(refnum(Basis::NotReported, Term::Short), 711);
        assert_eq!(refnum(Basis::Reported, Term::Unknown), 673);
        assert_eq!(refnum(Basis::NoForm, Term::Unknown), 716);
    }
}
