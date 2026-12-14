//! ISO date parsing and formatting as civil `(year, month, day)` triples.
//! No clock: "today" is always an argument (`as_of`).

use crate::error::CliError;

/// A civil `(year, month, day)` date.
pub type Civil = (i64, u32, u32);

/// ISO `YYYY-MM-DD`.
pub fn fmt_iso((y, m, d): Civil) -> String {
    format!("{y:04}-{m:02}-{d:02}")
}

/// Parse an ISO `YYYY-MM-DD` value, with basic range validation.
pub fn parse_iso(s: &str) -> Result<Civil, CliError> {
    let bad = || CliError::Usage(format!("expected an ISO date (YYYY-MM-DD), got `{s}`"));
    let parts: Vec<&str> = s.split('-').collect();
    if parts.len() != 3 {
        return Err(bad());
    }
    let y: i64 = parts[0].parse().map_err(|_| bad())?;
    let m: u32 = parts[1].parse().map_err(|_| bad())?;
    let d: u32 = parts[2].parse().map_err(|_| bad())?;
    if !(1..=12).contains(&m) || !(1..=31).contains(&d) || parts[0].len() != 4 {
        return Err(bad());
    }
    Ok((y, m, d))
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
    }
}
