//! Which pulled figures were **projected** from the last check of the year
//! before, kept beside the scenario in `estimates/<year>-projected.json`.
//!
//! `tax pull` projects `wages` and the `withholding_plan` from that check while
//! the year has no check of its own (`commands::pull`). The marker cannot sit in
//! the scenario: every struct of it is strict (`deny_unknown_fields`, the top
//! level and each `pulled` stamp alike), so a scenario that carried a new key
//! would be refused whole by every release before the marker, on any machine
//! the data root is shared with. Those releases never read this file.
//!
//! An entry records the stamp it was written beside (`provider`, `as_of`) and
//! the figure's value. It describes the figure only while all three still match
//! the scenario ([`live`]): a hand entry (`tax note figure` removes the stamp), a
//! later pull of any release, or an edit makes it stale, and a stale entry is
//! read as no entry. So the file can lag the scenario but never mislabel it.

use std::collections::{BTreeMap, BTreeSet};

use crate::error::CliError;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use crate::estimate::scenario::ESTIMATES_DIR;
use crate::store::Store;

/// The file's schema tag.
pub const SCHEMA: &str = "tax-projected/v1";

/// The year's file, beside its scenario.
pub fn rel(year: u16) -> String {
    format!("{ESTIMATES_DIR}/{year}-projected.json")
}

/// One projected figure: the check it was projected from, and what the
/// scenario held when it was written.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Projection {
    /// The pay date of the check of the year before.
    pub from: String,
    /// The `pulled` stamp written beside it.
    pub provider: String,
    pub as_of: String,
    /// The figure as written, verbatim.
    pub value: Value,
}

/// By figure path.
pub type Projections = BTreeMap<String, Projection>;

/// The file's text read as projections. A file that does not read is none: the
/// marker only explains a figure, and the next projecting pull rewrites it.
pub fn parse(text: &str) -> Projections {
    serde_json::from_str::<Value>(text)
        .ok()
        .filter(|v| v["schema"] == SCHEMA)
        .and_then(|v| serde_json::from_value(v["figures"].clone()).ok())
        .unwrap_or_default()
}

/// The year's file as stored: `None` when there is none.
pub fn read(store: &Store, year: u16) -> Result<Option<Projections>, CliError> {
    Ok(store.backend().read_file(&rel(year))?.map(|t| parse(&t)))
}

/// Can `path` be a projected figure: `wages`, a spouse block's, or a field of the
/// `withholding_plan`?
pub fn projects(path: &str) -> bool {
    path == "wages"
        || path.starts_with("withholding_plan.")
        || path.starts_with("filing_split.") && path.ends_with(".wages")
}

/// Is `path` the year-to-date federal withholding, of the top level or a spouse
/// block: the figure only a check of the year gives, and always stamps?
fn year_to_date(path: &str) -> bool {
    path == "federal_withholding_ytd"
        || path.starts_with("filing_split.") && path.ends_with(".federal_withholding_ytd")
}

/// Can `scenario` hold a projected figure: a pulled `wages` or `withholding_plan`
/// figure ([`projects`]) of a provider that has not yet stamped a year-to-date
/// withholding? A projection is made only while the year has no check of its own,
/// and that check stamps its withholding and replaces what was projected, so once
/// the year has a check the file is not read: a payroll user pays the read only in
/// the weeks before the year's first payday.
pub fn could_hold(scenario: &Value) -> bool {
    let Some(stamps) = scenario.get("pulled").and_then(Value::as_object) else {
        return false;
    };
    let checked: BTreeSet<&str> = stamps
        .iter()
        .filter(|(path, _)| year_to_date(path))
        .filter_map(|(_, stamp)| provider(stamp))
        .collect();
    stamps.iter().any(|(path, stamp)| {
        projects(path) && provider(stamp).is_some_and(|p| !checked.contains(p))
    })
}

fn provider(stamp: &Value) -> Option<&str> {
    stamp.get("provider").and_then(Value::as_str)
}

/// Does a pull that writes the scenario `after`, and turns the file's entries
/// `stored` into `now`, write the file first? The two writes are not one,
/// and the order is the one whose failure between them labels no figure wrongly:
///
/// - An entry added (or changed) describes the scenario `after`, not `before`, so
///   written first it is inert until the scenario follows. Written second, a
///   failure would leave a projected figure unlabeled, never a figure mislabeled.
/// - An entry dropped whose figure the scenario write changes or removes is inert
///   once the scenario is written, so the scenario goes first.
/// - An entry dropped whose figure and stamp the scenario write leaves as they are
///   (the first check of the year deriving the same amount the same day) stays
///   true of `after` whatever the scenario write does, so the file goes first.
///
/// An added entry is true of the scenario as it was only when the scenario already
/// held that very projection, so it labels nothing wrongly either way.
pub fn file_first(after: &Value, stored: &Projections, now: &Projections) -> bool {
    let added = now.iter().any(|(path, p)| stored.get(path) != Some(p));
    let kept_true = stored
        .iter()
        .any(|(path, p)| now.get(path) != Some(p) && describes(after, path, p));
    added || kept_true
}

/// The entries of the year's file that still describe `scenario`, for a reader.
/// A read that fails is none, as with a file that does not read. A scenario with
/// no pulled figure that can be projected costs no read: the file is absent in
/// most years, and an absent file is asked for again on every run.
pub fn load(store: &Store, year: u16, scenario: &Value) -> Projections {
    if !could_hold(scenario) {
        return Projections::new();
    }
    match read(store, year) {
        Ok(Some(all)) => live(scenario, &all),
        _ => Projections::new(),
    }
}

/// Does `p` still describe the figure at `path`: the same stamp, the same value?
pub fn describes(scenario: &Value, path: &str, p: &Projection) -> bool {
    let stamp = scenario.get("pulled").and_then(|s| s.get(path));
    stamp.is_some_and(|s| s["provider"] == p.provider.as_str() && s["as_of"] == p.as_of.as_str())
        && crate::provenance::get(scenario, path) == Some(&p.value)
}

/// The entries of `all` that still describe `scenario`.
pub fn live(scenario: &Value, all: &Projections) -> Projections {
    all.iter()
        .filter(|(path, p)| describes(scenario, path, p))
        .map(|(path, p)| (path.clone(), p.clone()))
        .collect()
}

/// The date `path`'s figure was projected from, when it was.
pub fn from<'a>(scenario: &Value, projections: &'a Projections, path: &str) -> Option<&'a str> {
    projections
        .get(path)
        .filter(|p| describes(scenario, path, p))
        .map(|p| p.from.as_str())
}

/// The file's JSON.
pub fn body(projections: &Projections) -> Value {
    json!({ "schema": SCHEMA, "figures": projections })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn scenario() -> Value {
        json!({
            "wages": "100000.00",
            "withholding_plan": { "remaining_checks": 24 },
            "pulled": {
                "wages": { "provider": "payroll", "as_of": "2027-01-02" },
                "withholding_plan.remaining_checks": { "provider": "payroll", "as_of": "2027-01-02" }
            }
        })
    }

    fn entry(value: Value) -> Projection {
        Projection {
            from: "2026-12-31".into(),
            provider: "payroll".into(),
            as_of: "2027-01-02".into(),
            value,
        }
    }

    #[test]
    fn an_entry_describes_only_the_figure_it_was_written_beside() {
        let s = scenario();
        let all: Projections = [
            ("wages".to_string(), entry(json!("100000.00"))),
            (
                "withholding_plan.remaining_checks".to_string(),
                entry(json!(24)),
            ),
        ]
        .into();
        assert_eq!(live(&s, &all), all);
        assert_eq!(from(&s, &all, "wages"), Some("2026-12-31"));

        // Another value, another stamp's date or provider, no stamp: stale.
        let mut moved = s.clone();
        moved["wages"] = json!("230000.00");
        let mut restamped = s.clone();
        restamped["pulled"]["wages"]["as_of"] = json!("2027-01-20");
        let mut other = s.clone();
        other["pulled"]["wages"]["provider"] = json!("another");
        let mut hand = s.clone();
        hand["pulled"].as_object_mut().unwrap().remove("wages");
        for s in [moved, restamped, other, hand] {
            assert_eq!(from(&s, &all, "wages"), None, "{s}");
            assert_eq!(live(&s, &all).len(), 1, "{s}");
        }
    }

    #[test]
    fn the_file_round_trips_and_a_file_that_does_not_read_is_none() {
        let all: Projections = [("wages".to_string(), entry(json!("100000.00")))].into();
        assert_eq!(parse(&body(&all).to_string()), all);
        for text in [
            "",
            "{",
            r#"{"schema":"tax-projected/v2","figures":{}}"#,
            r#"{"schema":"tax-projected/v1","figures":{"wages":{}}}"#,
        ] {
            assert!(parse(text).is_empty(), "{text}");
        }
    }

    /// The pull's three kinds of change to the file, each in the order
    /// [`file_first`] picks. A failure after the first write leaves the first file
    /// new and the second as it was; in that state no figure may read as projected
    /// that is not.
    #[test]
    fn a_failure_between_the_two_writes_labels_no_figure_wrongly() {
        let stamp = |as_of: &str| json!({ "provider": "payroll", "as_of": as_of });
        let projected = scenario();
        let empty = json!({ "withholding_plan": {} });
        // The first check of the year: other amounts, a later stamp, the count gone.
        let mut replaced = scenario();
        replaced["wages"] = json!("230000.00");
        replaced["pulled"]["wages"] = stamp("2027-01-16");
        replaced["withholding_plan"] = json!({});
        replaced["pulled"]
            .as_object_mut()
            .unwrap()
            .remove("withholding_plan.remaining_checks");
        // The first check of the year the same day, deriving the same amounts.
        let same = scenario();
        let marked: Projections = [
            ("wages".to_string(), entry(json!("100000.00"))),
            (
                "withholding_plan.remaining_checks".to_string(),
                entry(json!(24)),
            ),
        ]
        .into();
        let none = Projections::new();
        // (what, the scenario before, after, the file before, after, file first?).
        // Only the same-day case cannot keep every label: its figure and stamp are
        // the same in both scenarios, so the file it leaves first misses one label,
        // where the other order would leave a figure of the year labeled projected.
        let cases = [
            ("projects", &empty, &projected, &none, &marked, true),
            ("replaced", &projected, &replaced, &marked, &none, false),
            (
                "replaced the same day",
                &projected,
                &same,
                &marked,
                &none,
                true,
            ),
        ];
        for (what, before, after, stored, now, first) in cases {
            assert_eq!(file_first(after, stored, now), first, "{what}");
            // Each order's failure: the scenario left, the file left, and what is
            // true of that scenario.
            let failed = |file_first: bool| {
                if file_first {
                    (live(before, now), stored)
                } else {
                    (live(after, stored), now)
                }
            };
            let (labels, truth) = failed(first);
            for (path, p) in &labels {
                assert_eq!(truth.get(path), Some(p), "{what}: {path} mislabeled");
            }
            let missing = truth.len() - labels.len();
            assert_eq!(
                missing > 0,
                what.ends_with("same day"),
                "{what}: {labels:?}"
            );
            // The other order does worse: a label missing, or one wrong.
            let (labels, truth) = failed(!first);
            assert_ne!(&labels, truth, "{what}");
        }
    }

    #[test]
    fn only_a_provider_without_a_check_of_the_year_can_hold_a_projection() {
        let mut s = scenario();
        assert!(could_hold(&s));
        s["pulled"]["federal_withholding_ytd"] =
            json!({ "provider": "another", "as_of": "2027-01-02" });
        assert!(could_hold(&s), "another provider's check");
        s["pulled"]["federal_withholding_ytd"]["provider"] = json!("payroll");
        assert!(!could_hold(&s), "the payroll's own check of the year");
        let split = json!({ "pulled": {
            "filing_split.spouse_b.wages": { "provider": "payroll", "as_of": "2027-01-02" }
        }});
        assert!(could_hold(&split));
        let mut checked = split.clone();
        checked["pulled"]["filing_split.spouse_b.federal_withholding_ytd"] =
            json!({ "provider": "payroll", "as_of": "2027-01-16" });
        assert!(!could_hold(&checked));
        assert!(!could_hold(
            &json!({ "pulled": { "interest": { "provider": "payroll", "as_of": "x" } } })
        ));
        assert!(!could_hold(&json!({})));
    }
}
