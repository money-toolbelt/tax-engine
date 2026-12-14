//! Tiny dependency-free ISO-8601 / UTC time formatting, and the crate's one
//! home for Gregorian calendar primitives.
//!
//! There is no clock here: tax-core never reads the time. A date that the
//! predecessor took from the wall clock ("today") arrives as an argument
//! (`as_of`), and a timestamp is formatted from seconds the caller supplies.

/// Is `year` a leap year (proleptic Gregorian rule)?
pub fn is_leap_year(year: u16) -> bool {
    year.is_multiple_of(4) && (!year.is_multiple_of(100) || year.is_multiple_of(400))
}

/// Days in month (1..=12) of `year`.
pub fn days_in_month(year: u16, month: u8) -> u8 {
    match month {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        2 if is_leap_year(year) => 29,
        2 => 28,
        _ => unreachable!("month is 1..=12"),
    }
}

/// Days in `year` — 366 in a leap year.
pub fn days_in_year(year: u16) -> u16 {
    if is_leap_year(year) {
        366
    } else {
        365
    }
}

/// Days since 1970-01-01 for a civil date (proleptic Gregorian — Howard
/// Hinnant's civil-from-days inverse). The primitive behind day-distance
/// arithmetic (the § 1091 ±30-day replacement window); negative before the
/// epoch, which the tax engine never sees but the math handles.
pub fn days_from_civil(y: i64, m: u32, d: u32) -> i64 {
    let y = if m <= 2 { y - 1 } else { y };
    let era = if y >= 0 { y } else { y - 399 } / 400;
    let yoe = y - era * 400; // [0, 399]
    let mp = i64::from((m + 9) % 12);
    let doy = (153 * mp + 2) / 5 + i64::from(d) - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

/// Day number of a 10-char ISO date (or an ISO datetime — the date prefix is
/// read), for day-distance arithmetic. An IMPOSSIBLE calendar date (June
/// 31st) is rejected rather than normalized — `days_from_civil` would
/// silently roll it into the next month, entering window arithmetic at a day
/// it does not belong to. Shared by the wash-sale scan and the fund-catalog
/// staleness check; both treat `None` as "name it, don't guess".
pub fn iso_days(date: &str) -> Option<i64> {
    let d = date.get(..10)?;
    // Every field is ASCII digits at fixed positions: `parse` alone would
    // take a sign ("2026-+1-+5"), and a garbled "-999" year would wrap into a
    // meaningless leap-year check.
    let shaped = d.bytes().enumerate().all(|(i, b)| {
        if i == 4 || i == 7 {
            b == b'-'
        } else {
            b.is_ascii_digit()
        }
    });
    if !shaped {
        return None;
    }
    let y: u16 = d.get(..4)?.parse().ok()?;
    let m: u32 = d.get(5..7)?.parse().ok()?;
    let day: u32 = d.get(8..10)?.parse().ok()?;
    if !(1..=12).contains(&m) || day == 0 || day > u32::from(days_in_month(y, m as u8)) {
        return None;
    }
    Some(days_from_civil(i64::from(y), m, day))
}

/// Is `date` (an ISO date, or the date prefix of a datetime) inside
/// `[start, end]`, two ISO dates, inclusive? A malformed or impossible date
/// is outside: a row that cannot be dated cannot be placed in a period.
/// Shared by the dated-row slicers (the MA residency window, the realized
/// pairs, the rental ledgers).
pub fn date_within(date: &str, start: &str, end: &str) -> bool {
    date.get(..10)
        .filter(|d| iso_days(d).is_some())
        .is_some_and(|d| d >= start && d <= end)
}

/// A validated calendar date with month arithmetic, for schedules that step
/// by month (the amortization engine). Ordered chronologically (field order
/// is year, month, day). The rest of the crate passes ISO strings; this is
/// the typed form when month stepping is needed.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub struct Ymd {
    pub year: u16,
    pub month: u8,
    pub day: u8,
}

impl Ymd {
    /// Parse a 10-character ISO date, rejecting an impossible calendar date.
    pub fn parse(raw: &str) -> Result<Ymd, String> {
        let bad = || format!("`{raw}` is not an ISO date (YYYY-MM-DD)");
        if raw.len() != 10 || iso_days(raw).is_none() {
            return Err(bad());
        }
        Ok(Ymd {
            year: raw[..4].parse().map_err(|_| bad())?,
            month: raw[5..7].parse().map_err(|_| bad())?,
            day: raw[8..10].parse().map_err(|_| bad())?,
        })
    }

    pub fn iso(self) -> String {
        format!("{:04}-{:02}-{:02}", self.year, self.month, self.day)
    }

    /// Days since 1970-01-01 (see [`iso_days`]).
    pub fn days(self) -> i64 {
        iso_days(&self.iso()).expect("a Ymd is a valid date")
    }

    /// `n` months later (or earlier, negative), keeping this date's day of
    /// month and clamping it to the target month's length: Jan 31 + 1 month
    /// is Feb 28 (or 29). The result saturates at January of year 0000 and
    /// December of 9999, the four-digit years an ISO date can name, so a
    /// date at either end of the range cannot step out of it.
    pub fn add_months(self, n: i32) -> Ymd {
        const LAST: i64 = 9999 * 12 + 11;
        let index =
            (i64::from(self.year) * 12 + i64::from(self.month) - 1 + i64::from(n)).clamp(0, LAST);
        let year = u16::try_from(index / 12).expect("clamped to years 0..=9999");
        let month = u8::try_from(index % 12 + 1).expect("clamped to months 1..=12");
        Ymd {
            year,
            month,
            day: self.day.min(days_in_month(year, month)),
        }
    }

    /// Whole calendar months from `self` to `later` (days ignored).
    pub fn months_until(self, later: Ymd) -> i32 {
        (i32::from(later.year) - i32::from(self.year)) * 12 + i32::from(later.month)
            - i32::from(self.month)
    }
}

/// On the wire a `Ymd` is its ISO date, read back through [`Ymd::parse`].
impl serde::Serialize for Ymd {
    fn serialize<S: serde::Serializer>(&self, ser: S) -> Result<S::Ok, S::Error> {
        ser.serialize_str(&self.iso())
    }
}

impl<'de> serde::Deserialize<'de> for Ymd {
    fn deserialize<D: serde::Deserializer<'de>>(de: D) -> Result<Self, D::Error> {
        let raw = String::deserialize(de)?;
        Ymd::parse(&raw).map_err(serde::de::Error::custom)
    }
}

/// Convert a UNIX epoch (seconds) to `YYYY-MM-DDTHH:MM:SSZ`. Proleptic
/// Gregorian, civil-from-days algorithm (Howard Hinnant).
pub fn format_iso_utc(epoch_secs: u64) -> String {
    let days = epoch_secs / 86_400;
    let secs_in_day = epoch_secs % 86_400;
    let hour = (secs_in_day / 3600) as u32;
    let min = ((secs_in_day % 3600) / 60) as u32;
    let sec = (secs_in_day % 60) as u32;

    let z = days as i64 + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = (z - era * 146_097) as u64;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe as i64 + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = if m <= 2 { y + 1 } else { y };
    format!("{y:04}-{m:02}-{d:02}T{hour:02}:{min:02}:{sec:02}Z")
}

/// The `YYYY-MM-DD` date of a day number — the inverse of [`iso_days`], for
/// turning window arithmetic back into a date to show. `None` before the
/// epoch (no tax date is).
pub fn iso_from_days(days: i64) -> Option<String> {
    let secs = u64::try_from(days).ok()?.checked_mul(86_400)?;
    Some(format_iso_utc(secs)[..10].to_string())
}

/// An instant as a fixed-width UTC key, `YYYY-MM-DDTHH:MM:SS.nnnnnnnnnZ`.
/// Only [`utc_instant`] builds one, so every value is canonical and the
/// derived byte-wise order is the order of the instants.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct UtcInstant(String);

impl std::fmt::Display for UtcInstant {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

/// An ISO 8601 datetime as a [`UtcInstant`]. Accepts a `T` or space
/// separator, a fraction of up to nine digits, and a `Z` or `±HH:MM` /
/// `±HHMM` / `±HH` offset. `None` for a bare date, a time with no zone (its
/// instant is unknown), or anything malformed.
pub fn utc_instant(raw: &str) -> Option<UtcInstant> {
    let days = iso_days(raw)?;
    let rest = raw.get(10..)?;
    let rest = rest.strip_prefix('T').or_else(|| rest.strip_prefix(' '))?;
    let field = |s: &str, at: usize, max: i64| -> Option<i64> {
        let v = s.get(at..at + 2)?;
        if !v.bytes().all(|b| b.is_ascii_digit()) {
            return None;
        }
        v.parse().ok().filter(|n| *n <= max)
    };
    if rest.get(2..3) != Some(":") || rest.get(5..6) != Some(":") {
        return None;
    }
    let secs = field(rest, 0, 23)? * 3600 + field(rest, 3, 59)? * 60 + field(rest, 6, 60)?;
    let mut rest = rest.get(8..)?;
    let mut nanos = 0i64;
    if let Some(frac) = rest.strip_prefix('.') {
        let digits = frac.bytes().take_while(u8::is_ascii_digit).count();
        if digits == 0 || digits > 9 {
            return None;
        }
        nanos = format!("{:0<9}", &frac[..digits]).parse().ok()?;
        rest = &frac[digits..];
    }
    let offset = match rest {
        "Z" | "z" => 0,
        _ => {
            let sign = match rest.get(..1)? {
                "+" => 1,
                "-" => -1,
                _ => return None,
            };
            let zone = rest[1..].replace(':', "");
            if !matches!(zone.len(), 2 | 4) {
                return None;
            }
            let hours = field(&zone, 0, 23)?;
            let minutes = if zone.len() == 4 {
                field(&zone, 2, 59)?
            } else {
                0
            };
            sign * (hours * 3600 + minutes * 60)
        }
    };
    let total = days * 86_400 + secs - offset;
    let day = iso_from_days(total.div_euclid(86_400))?;
    let s = total.rem_euclid(86_400);
    Some(UtcInstant(format!(
        "{day}T{:02}:{:02}:{:02}.{nanos:09}Z",
        s / 3600,
        s % 3600 / 60,
        s % 60
    )))
}

/// Day of the week of a day number: 0 = Sunday … 6 = Saturday (1970-01-01
/// was a Thursday).
pub fn weekday(days: i64) -> u8 {
    (days + 4).rem_euclid(7) as u8
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn utc_instant_is_a_fixed_width_key_that_orders_as_instants() {
        let key = |raw: &str| utc_instant(raw);
        let text = |raw: &str| key(raw).map(|k| k.to_string());
        assert_eq!(
            text("2026-04-01T14:30:00Z").as_deref(),
            Some("2026-04-01T14:30:00.000000000Z")
        );
        assert_eq!(
            text("2026-04-01 09:30:00.5-04:00").as_deref(),
            Some("2026-04-01T13:30:00.500000000Z")
        );
        assert_eq!(
            text("2026-12-31T23:30:00-0100").as_deref(),
            Some("2027-01-01T00:30:00.000000000Z"),
            "an offset can cross the day"
        );
        // The edges a byte comparison of the raw text gets wrong.
        assert!(key("2026-04-01T09:30:00-04:00") > key("2026-04-01T13:00:00Z"));
        assert!(key("2026-04-01T14:00:00.5Z") > key("2026-04-01T14:00:00Z"));
        for bad in [
            "2026-04-01",
            "2026-04-01T14:30:00",
            "2026-04-01T25:00:00Z",
            "2026-04-01T14:30Z",
            "2026-04-01T14:30:00.Z",
            "2026-04-01T14:30:00+5",
            "2026-06-31T14:30:00Z",
        ] {
            assert_eq!(key(bad), None, "{bad}");
        }
    }

    #[test]
    fn weekday_counts_from_a_thursday_epoch() {
        assert_eq!(weekday(0), 4);
        assert_eq!(weekday(iso_days("2027-01-31").unwrap()), 0, "a Sunday");
        assert_eq!(weekday(iso_days("2027-02-15").unwrap()), 1, "a Monday");
        assert_eq!(weekday(iso_days("2026-10-03").unwrap()), 6, "a Saturday");
    }

    #[test]
    fn iso_from_days_inverts_iso_days() {
        for date in ["1970-01-01", "2024-02-29", "2026-10-02", "2026-12-31"] {
            assert_eq!(
                iso_from_days(iso_days(date).unwrap()).as_deref(),
                Some(date)
            );
        }
        // ±30 days across month and year boundaries.
        let d = iso_days("2026-12-15").unwrap();
        assert_eq!(iso_from_days(d + 30).as_deref(), Some("2027-01-14"));
        assert_eq!(iso_from_days(d - 30).as_deref(), Some("2026-11-15"));
        assert_eq!(iso_from_days(-1), None);
    }

    #[test]
    fn the_calendar_primitives_follow_the_gregorian_rules() {
        // The century rule, both ways.
        assert!(is_leap_year(2024));
        assert!(!is_leap_year(2026));
        assert!(!is_leap_year(2100));
        assert!(is_leap_year(2000));
        assert_eq!(days_in_month(2026, 2), 28);
        assert_eq!(days_in_month(2024, 2), 29);
        assert_eq!(days_in_month(2026, 4), 30);
        assert_eq!(days_in_month(2026, 12), 31);
        assert_eq!(days_in_year(2026), 365);
        assert_eq!(days_in_year(2024), 366);
    }

    #[test]
    fn days_from_civil_matches_known_epochs_and_spans() {
        assert_eq!(days_from_civil(1970, 1, 1), 0);
        assert_eq!(days_from_civil(1970, 1, 2), 1);
        assert_eq!(days_from_civil(1969, 12, 31), -1);
        // 2024-02-29 exists and is one day before 2024-03-01.
        assert_eq!(
            days_from_civil(2024, 3, 1) - days_from_civil(2024, 2, 29),
            1
        );
        // A ±30-day window spanning a month boundary computes exactly.
        assert_eq!(
            days_from_civil(2026, 8, 15) - days_from_civil(2026, 7, 16),
            30
        );
        // 56 years × 365 + 14 leap days (1972..=2024) = 20,454.
        assert_eq!(days_from_civil(2026, 1, 1), 20_454);
    }

    /// The shared date-grammar rails (the wash-sale scan's undated rail and
    /// the fund-catalog staleness check both depend on them): impossible and
    /// garbled dates are rejected, never silently normalized or leap-checked
    /// against a wrapped year.
    #[test]
    fn iso_days_rejects_garbled_and_impossible_dates() {
        assert!(iso_days("2026-06-30").is_some());
        assert_eq!(iso_days("2026-06-31"), None, "June has 30 days");
        assert_eq!(iso_days("2026-02-29"), None, "2026 is not a leap year");
        assert!(iso_days("2024-02-29").is_some(), "2024 is");
        assert_eq!(iso_days("-999-02-29"), None, "a negative year never wraps");
        assert_eq!(iso_days("2026-00-10"), None);
        assert_eq!(iso_days("2026-13-01"), None);
        assert_eq!(iso_days("2026-05-00"), None);
        // A datetime's date prefix reads; day-distance is exact across it.
        assert_eq!(
            iso_days("2026-08-15T12:00:00Z"),
            iso_days("2026-08-15"),
            "datetime prefix"
        );
    }

    #[test]
    fn iso_utc_matches_known_epochs() {
        assert_eq!(format_iso_utc(0), "1970-01-01T00:00:00Z");
        assert_eq!(format_iso_utc(86_399), "1970-01-01T23:59:59Z");
        assert_eq!(format_iso_utc(86_400), "1970-01-02T00:00:00Z");
        // Leap day 2024-02-29T12:00:00Z.
        assert_eq!(format_iso_utc(1_709_208_000), "2024-02-29T12:00:00Z");
        // Year boundary 2025-12-31T23:59:59Z.
        assert_eq!(format_iso_utc(1_767_225_599), "2025-12-31T23:59:59Z");
    }

    #[test]
    fn a_signed_or_short_field_is_not_a_date() {
        for bad in [
            "2026-+1-05",
            "2026-01-+5",
            "+026-01-05",
            "2026-1-05x",
            "2026/01/05",
            "２026-01-05",
        ] {
            assert_eq!(iso_days(bad), None, "{bad}");
            assert!(Ymd::parse(bad).is_err(), "{bad}");
            assert!(!date_within(bad, "0000-01-01", "9999-12-31"), "{bad}");
        }
        assert!(iso_days("2026-01-05T10:00:00Z").is_some());
    }

    #[test]
    fn month_steps_saturate_at_the_four_digit_years() {
        let d = |s: &str| Ymd::parse(s).unwrap();
        assert_eq!(d("0000-03-31").add_months(-5), d("0000-01-31"));
        assert_eq!(d("0001-01-15").add_months(-600), d("0000-01-15"));
        assert_eq!(d("9999-11-30").add_months(3), d("9999-12-30"));
        assert_eq!(d("2026-01-31").add_months(i32::MIN), d("0000-01-31"));
        assert_eq!(d("2026-01-31").add_months(i32::MAX), d("9999-12-31"));
        assert_eq!(
            d("9999-12-31").add_months(0).days(),
            iso_days("9999-12-31").unwrap()
        );
    }
}
