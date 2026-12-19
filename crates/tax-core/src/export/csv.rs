//! CSV writers for Form 8949 rows: the Form 8949 statement (TaxAct's field
//! names) and Cash App Taxes' upload layout.

use super::rows::{Basis, Book, Term, Unfilable};
use super::{plain, us_date};

/// RFC 4180 field quoting: only when the field needs it.
fn csv_field(s: &str) -> String {
    if s.contains([',', '"', '\n', '\r']) {
        format!("\"{}\"", s.replace('"', "\"\""))
    } else {
        s.to_string()
    }
}

fn csv_line(fields: &[String]) -> String {
    let mut line = fields
        .iter()
        .map(|f| csv_field(f))
        .collect::<Vec<_>>()
        .join(",");
    line.push_str("\r\n");
    line
}

/// The CSV statement's header. Field names follow TaxAct's "Create Your Own
/// Spreadsheet" list, so its column mapper finds them by name.
pub const CSV_HEADER: [&str; 11] = [
    "Description",
    "Date Acquired",
    "Date Sold",
    "Sales Proceeds",
    "Cost or Other Basis",
    "Wash Sale",
    "Adjustment Code",
    "Adjustment Amount",
    "Gain or Loss",
    "Reporting Category",
    "Long/Short",
];

/// The Form 8949 statement as CSV: columns (a)–(h) plus the box and the
/// holding period, one row per lot. A book with a known reason
/// ([`Book::unfilable`]) is refused with that reason.
pub fn csv(book: &Book, basis: Basis) -> Result<String, Unfilable> {
    if let Some(why) = book.unfilable() {
        return Err(why);
    }
    let mut out = csv_line(&CSV_HEADER.map(String::from));
    for row in &book.rows {
        let wash = !row.wash_disallowed.is_zero();
        out.push_str(&csv_line(&[
            row.description(),
            us_date(&row.acquired),
            us_date(&row.sold),
            plain(row.proceeds),
            plain(row.basis),
            if wash { "W".into() } else { String::new() },
            if wash { "W".into() } else { String::new() },
            if wash {
                plain(row.wash_disallowed)
            } else {
                String::new()
            },
            plain(row.gain()),
            basis.letter(row.term).to_string(),
            match row.term {
                Term::Short => "Short",
                Term::Long => "Long",
                Term::Unknown => "Unknown",
            }
            .into(),
        ]));
    }
    Ok(out)
}

/// Cash App Taxes' upload header, in its required order.
pub const CASHAPP_HEADER: [&str; 7] = [
    "Security name and quantity",
    "Date Acquired",
    "Date Sold",
    "Proceeds",
    "Cost Basis",
    "Wash Sale Loss Disallowed",
    "Reporting Category",
];

/// The Cash App Taxes CSV: seven columns, MM/DD/YYYY dates, bare decimals,
/// a blank wash column when nothing was disallowed. A book with a known
/// reason ([`Book::unfilable`]) is refused with that reason.
pub fn cashapp_csv(book: &Book, basis: Basis) -> Result<String, Unfilable> {
    if let Some(why) = book.unfilable() {
        return Err(why);
    }
    let mut out = csv_line(&CASHAPP_HEADER.map(String::from));
    for row in &book.rows {
        out.push_str(&csv_line(&[
            row.description(),
            us_date(&row.acquired),
            us_date(&row.sold),
            plain(row.proceeds),
            plain(row.basis),
            if row.wash_disallowed.is_zero() {
                String::new()
            } else {
                plain(row.wash_disallowed)
            },
            basis.letter(row.term).to_string(),
        ]));
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::export::rows::tests::golden_book;
    use crate::export::test_support::{assert_crlf, lf};

    #[test]
    fn csv_matches_the_golden_file() {
        let book = golden_book();
        let out = csv(&book, Basis::Reported).expect("filable");
        assert_crlf(&out);
        assert_eq!(lf(&out), include_str!("testdata/form8949.csv.golden"));
    }

    #[test]
    fn cashapp_csv_matches_the_golden_file() {
        let book = golden_book();
        let out = cashapp_csv(&book, Basis::Reported).expect("filable");
        assert_crlf(&out);
        assert_eq!(
            lf(&out),
            include_str!("testdata/form8949-cashapp.csv.golden")
        );
    }

    /// A book with undated rows, or rows that disagree with the engine, is
    /// refused by both writers, with the reason.
    #[test]
    fn an_unfilable_book_is_refused() {
        let mut undated = golden_book();
        undated.undated_rows = 1;
        assert_eq!(
            csv(&undated, Basis::Reported),
            Err(Unfilable::UndatedRows(1))
        );
        assert_eq!(
            cashapp_csv(&undated, Basis::Reported),
            Err(Unfilable::UndatedRows(1))
        );
        let mut diverged = golden_book();
        diverged.rows_gain += crate::estimate::amount::Amount::parse("1.00").unwrap();
        let why = csv(&diverged, Basis::Reported).expect_err("refused");
        assert_eq!(why.code(), "export_engine_divergence");
        assert!(cashapp_csv(&diverged, Basis::Reported).is_err());
    }

    #[test]
    fn fields_are_quoted_only_when_needed() {
        assert_eq!(csv_field("10 XYZ"), "10 XYZ");
        assert_eq!(csv_field("a,b"), "\"a,b\"");
        assert_eq!(csv_field("say \"hi\""), "\"say \"\"hi\"\"\"");
    }
}
