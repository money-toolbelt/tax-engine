//! ISO date parsing and formatting as civil `(year, month, day)` triples.
//! No clock: "today" is always an argument (`as_of`).

use crate::error::CliError;

/// A civil `(year, month, day)` date.
pub type Civil = (i64, u32, u32);

/// ISO `YYYY-MM-DD`.
pub fn fmt_iso((y, m, d): Civil) -> String {
    format!("{y:04}-{m:02}-{d:02}")
}

/// Parse an ISO `YYYY-MM-DD` value: exactly ten characters, digits at fixed
/// places, and a day the month has. The validation is
/// [`crate::core::time::iso_days`]'s, so the two readers agree.
pub fn parse_iso(s: &str) -> Result<Civil, CliError> {
    let bad = || CliError::Usage(format!("expected an ISO date (YYYY-MM-DD), got `{s}`"));
    if s.len() != 10 || crate::core::time::iso_days(s).is_none() {
        return Err(bad());
    }
    let field = |r: std::ops::Range<usize>| s[r].parse::<u32>().map_err(|_| bad());
    Ok((i64::from(field(0..4)?), field(5..7)?, field(8..10)?))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_trips() {
        assert_eq!(fmt_iso((2024, 3, 5)), "2024-03-05");
        assert_eq!(parse_iso("2024-03-05").unwrap(), (2024, 3, 5));
        assert!(parse_iso("2024-13-05").is_err());
        assert!(parse_iso("24-03-05").is_err());
        assert!(parse_iso("2024/03/05").is_err());
        assert!(parse_iso("2024-02-30").is_err());
        assert!(parse_iso("2024-04-31").is_err());
        assert_eq!(parse_iso("2024-02-29").unwrap(), (2024, 2, 29));
        assert!(parse_iso("+202-03-05").is_err());
        assert!(parse_iso("2024-+3-05").is_err());
        assert!(parse_iso("2024-3-5").is_err());
        assert!(parse_iso("2024-03-05T00:00:00Z").is_err());
    }
}
