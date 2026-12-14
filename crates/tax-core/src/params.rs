//! The cited tax-law parameters, one file per tax year (`tax-params/v1`),
//! plus the due-date rules (`tax-due-dates/v1`). They are public law, not
//! personal data, and are compiled into the crate.
//!
//! Every value block carries a `source` citation and a `confidence` of
//! `confirmed` or `pending`.

use serde_json::Value;

/// The committed parameter files, one row per tax year, oldest first. This
/// is the one registry: adding `params/tyYYYY.json` is one new row here and
/// one in [`YEARS`] (a test holds the two together), and
/// [`crate::estimate::params`] loads through [`raw`].
const FILES: &[(u16, &str)] = &[
    (2026, include_str!("../params/ty2026.json")),
    (2027, include_str!("../params/ty2027.json")),
];

/// The tax years this build carries parameters for, oldest first.
pub const YEARS: &[u16] = &[2026, 2027];

const DUE_DATES: &str = include_str!("../params/due-dates.json");

/// The raw parameter file for `year`, or `None` when this build has none.
pub fn raw(year: u16) -> Option<&'static str> {
    FILES
        .iter()
        .find(|(y, _)| *y == year)
        .map(|(_, json)| *json)
}

/// The due-date rules file.
pub fn due_dates_raw() -> &'static str {
    DUE_DATES
}

/// The parameter file for `year`, parsed.
pub fn for_year(year: u16) -> Option<Value> {
    raw(year).map(|s| serde_json::from_str(s).expect("compiled-in params parse"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_years_are_the_files() {
        let years: Vec<u16> = FILES.iter().map(|(y, _)| *y).collect();
        assert_eq!(years, YEARS);
    }

    #[test]
    fn every_year_parses_and_names_itself() {
        for &y in YEARS {
            let p = for_year(y).unwrap();
            assert_eq!(p["schema"], "tax-params/v1");
            assert_eq!(p["tax_year"], u64::from(y));
        }
        assert!(for_year(2019).is_none());
    }

    #[test]
    fn every_value_block_is_cited() {
        for &y in YEARS {
            let p = for_year(y).unwrap();
            for (key, block) in p.as_object().unwrap() {
                let Some(obj) = block.as_object() else {
                    continue;
                };
                if !obj.contains_key("value") {
                    continue;
                }
                assert!(
                    obj.get("source")
                        .and_then(Value::as_str)
                        .is_some_and(|s| !s.is_empty()),
                    "{y} {key}: no source"
                );
                let c = obj.get("confidence").and_then(Value::as_str);
                assert!(
                    matches!(c, Some("confirmed" | "pending")),
                    "{y} {key}: confidence {c:?}"
                );
            }
        }
    }

    #[test]
    fn due_dates_parse() {
        let d: Value = serde_json::from_str(due_dates_raw()).unwrap();
        assert!(d["rules"].is_array() || d["rules"].is_object());
    }
}
