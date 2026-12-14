//! ISO date parsing and formatting as civil `(year, month, day)` triples.
//! No clock: "today" is always an argument (`as_of`).

use crate::error::CliError;

/// A civil `(year, month, day)` date.
pub type Civil = (i64, u32, u32);

/// ISO `YYYY-MM-DD`.
pub fn fmt_iso((y, m, d): Civil) -> String {
    format!("{y:04}-{m:02}-{d:02}")
}

/// Parse an ISO `YYYY-MM-DD` value. The month and day may be written
/// without their leading zero (`2026-4-5`), as the predecessor accepted, so
/// a ragged date in a scenario reads and is then written back padded. Every
/// field is ASCII digits (no sign), the year has four, and the day must be
/// one the month has.
pub fn parse_iso(s: &str) -> Result<Civil, CliError> {
    let bad = || CliError::Usage(format!("expected an ISO date (YYYY-MM-DD), got `{s}`"));
    let parts: Vec<&str> = s.split('-').collect();
    let digits = |p: &str, len: std::ops::RangeInclusive<usize>| {
        len.contains(&p.len()) && p.bytes().all(|b| b.is_ascii_digit())
    };
    if parts.len() != 3
        || !digits(parts[0], 4..=4)
        || !digits(parts[1], 1..=2)
        || !digits(parts[2], 1..=2)
    {
        return Err(bad());
    }
    let y: u16 = parts[0].parse().map_err(|_| bad())?;
    let m: u8 = parts[1].parse().map_err(|_| bad())?;
    let d: u8 = parts[2].parse().map_err(|_| bad())?;
    if !(1..=12).contains(&m) || d == 0 || d > crate::core::time::days_in_month(y, m) {
        return Err(bad());
    }
    Ok((i64::from(y), u32::from(m), u32::from(d)))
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
        assert_eq!(parse_iso("2024-3-5").unwrap(), (2024, 3, 5));
        assert!(parse_iso("2024-003-05").is_err());
        assert!(parse_iso("2024-03-05T00:00:00Z").is_err());
    }
}
