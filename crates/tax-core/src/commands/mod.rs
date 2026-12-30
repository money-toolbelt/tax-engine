//! The predecessor's command layer, as far as it builds a DTO from the data
//! root: what `tax estimate --json` read and assembled around the engine.
//! Rendering, writing and argument parsing stay with the callers (the
//! collector's CLI, the portal).

pub mod derive;
pub mod estimate;
pub(crate) mod estimate_dto;
pub(crate) mod estimate_scenario;
pub(crate) mod export;
pub(crate) mod ira_fill;
pub mod paycalendar;
pub(crate) mod plan_source;
pub(crate) mod rental_projection;
pub(crate) mod wages_by_source;

use crate::error::CliError;

/// `raw` as a normalized ISO date: the predecessor's `--as-of` check, which
/// rejects a date the calendar does not have (February 30th). Its message
/// names the `as_of` parameter, not the predecessor's flag.
pub(crate) fn as_of_arg(raw: Option<&str>) -> Result<String, CliError> {
    use crate::dates;
    let raw = raw.ok_or_else(|| CliError::Usage("an as-of date is required".into()))?;
    let bad = || CliError::Usage(format!("as_of `{raw}` is not an ISO date (YYYY-MM-DD)"));
    let iso = dates::fmt_iso(dates::parse_iso(raw).map_err(|_| bad())?);
    crate::core::time::iso_days(&iso).ok_or_else(bad)?;
    Ok(iso)
}
