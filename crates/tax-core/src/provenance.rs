//! Figure provenance — the command-layer view of a scenario's **data trail**.
//!
//! Every figure in the estimate scenario has one of three trails: a `pulled`
//! stamp (a machine fill wrote it — `tax pull`), a `sources` ledger entry (a
//! person or an agent typed it and recorded where it came from — `tax note
//! figure`), or nothing. This module is the ONE place that knows how a
//! figure's dotted path maps onto both, so `tax note figure`, `tax estimate
//! --why`, the estimate DTO's `provenance` block and `tax doctor` all answer
//! "where did this number come from" the same way.
//!
//! The engine (`estimate::*`) never reads any of it: provenance is read from
//! the scenario's raw JSON here, in the command layer, and the figures flow
//! into the engine exactly as before.
//!
//! ## Figure paths
//!
//! A figure is addressed by a **dotted key path** into the scenario JSON —
//! `wages`, `itemized.charitable`, `withholding_plan.per_check_extra`,
//! `schedule_e.0.depreciation`, `filing_split.spouse_a.wages`. The grammar
//! lives in the leaf module `crate::figure_path` (re-exported here), so the
//! schema layer can validate ledger keys without depending on this module.
//!
//! ## What counts as a figure
//!
//! Every numeric leaf of the scenario — a JSON number, or a string that
//! parses as money — except the paths in [`crate::figure_path::NON_FIGURE_PATHS`]: the envelope
//! (`schema`, `tax_year`, `filing_status`, `note`), the two provenance maps
//! and the decisions ledger themselves, and the schema's non-money numeric
//! leaves (a yield rate, a months-of-cover preference). Money and the
//! tax-fact counts (dependents, resident days, remaining checks) are
//! figures; labels, dates, booleans and enum strings are not. When a
//! non-money numeric field joins the schema it joins that list, or the
//! doctor will demand a trail for it.
//!
//! ## Which trail a figure has
//!
//! A `sources` entry is the trail only while its recorded `value` still
//! equals the live figure — the ledger describes a number, not a slot. When
//! the live figure has moved on: a covering `pulled` stamp means the machine
//! wrote the current value (an exact provider lift refreshes regardless of
//! stamps), so the stamp is the trail and the entry is reported as
//! superseded; with no stamp the entry is **stale** — a distinct state the
//! doctor flags, because a false trail is worse than none.
//!
//! ## How a `pulled` stamp covers a path
//!
//! A stamp keyed exactly by the path covers it. A stamp keyed by a *prefix*
//! of the path covers the nested figure too, with one refinement: the rental
//! worksheet's stamp (`pulled.schedule_e`) carries per-line stamps (`lines`),
//! and then only the lines it names — on worksheet entry 0 — are the
//! machine's; every other line of that worksheet (`depreciation`, `hoa`,
//! the `owner_paid` adders) is a hand figure that needs a ledger entry. A
//! multi-property fill stamps each further worksheet under its own index
//! (`pulled["schedule_e.2"]`), whose lines name entry 2's.

use std::collections::BTreeMap;

use serde_json::{json, Map, Value};

use crate::estimate::amount::{Amount, Rate};
use crate::estimate::scenario::{PulledStamp, SourceEntry};
use crate::projections::{self, Projections};
// The path grammar and the figure predicate are a leaf module
// (`figure_path`) so the schema layer can validate ledger keys and decision
// links with them without depending on this command-layer module;
// re-exported here because every caller of this module speaks paths.
pub use crate::figure_path::{is_figure_path, pointer, segments, Segment};

/// The node at a figure path, if any.
pub fn get<'a>(scenario: &'a Value, path: &str) -> Option<&'a Value> {
    scenario.pointer(&pointer(path).ok()?)
}

/// The money reading of a scenario leaf — a JSON number or a money string.
/// Anything else (a label, a date, a boolean) is not a figure. A numeric
/// leaf that is NOT money (a rate, a preference) is excluded by path —
/// [`crate::figure_path::NON_FIGURE_PATHS`] — not by shape, since it looks exactly like money.
pub fn node_amount(node: &Value) -> Option<Amount> {
    match node {
        Value::Number(n) => Amount::parse(&n.to_string()).ok(),
        Value::String(s) => Amount::parse(s).ok(),
        _ => None,
    }
}

/// One figure of the scenario: its path and its value.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Figure {
    pub path: String,
    pub value: Amount,
}

/// Every figure in the scenario, in document order (see the module doc for
/// what counts as one).
pub fn figures(scenario: &Value) -> Vec<Figure> {
    let mut out = Vec::new();
    let Some(obj) = scenario.as_object() else {
        return out;
    };
    for (key, node) in obj {
        walk(node, key.clone(), &mut out);
    }
    out
}

fn walk(node: &Value, path: String, out: &mut Vec<Figure>) {
    if !is_figure_path(&path) {
        return;
    }
    match node {
        Value::Object(map) => {
            for (k, v) in map {
                walk(v, format!("{path}.{k}"), out);
            }
        }
        Value::Array(items) => {
            for (i, v) in items.iter().enumerate() {
                walk(v, format!("{path}.{i}"), out);
            }
        }
        leaf => {
            if let Some(value) = node_amount(leaf) {
                out.push(Figure { path, value });
            }
        }
    }
}

/// Where a figure's trail leads.
#[derive(Debug, Clone, PartialEq)]
pub enum Trail {
    /// A `sources` ledger entry whose recorded value IS the live figure (a
    /// hand figure with its source and rationale).
    Sourced(SourceEntry),
    /// A `pulled` stamp: the key it sits under (the path itself, or the
    /// nested figure's covering stamp), the provider, the date, and — for a
    /// per-line worksheet stamp — the line it names. `superseded` is a
    /// ledger entry for the same path whose value the machine has since
    /// overwritten (an exact lift refreshes regardless of stamps).
    /// `captures` is the stamp's per-provider capture dates, for a figure
    /// derived from several captures (`as_of` is then their oldest); empty
    /// on a one-provider stamp.
    Pulled {
        key: String,
        provider: String,
        as_of: String,
        line: Option<String>,
        superseded: Option<SourceEntry>,
        captures: BTreeMap<String, String>,
        /// The pay date of the check of the year before the figure was
        /// projected from (`crate::projections`); `None` on every other.
        projected_from: Option<String>,
    },
    /// A ledger entry exists but no longer describes the live figure, and
    /// no stamp explains the change: the number was edited outside `tax
    /// note figure`. A finding — a false trail is worse than none.
    Stale { entry: SourceEntry, live: Amount },
    /// Nothing: the figure has no recorded origin.
    None,
}

/// Does a ledger entry describe the live figure — its recorded value IS
/// the figure's current value? The ONE predicate behind [`Trail::Sourced`]
/// and the burn-rate precedence (`estimate::burn_trailed`).
pub fn describes_live(entry: &SourceEntry, live: Option<Amount>) -> bool {
    Amount::parse(&entry.value).ok() == live
}

/// [`trail`], with the projections kept beside the scenario: a pulled figure
/// one of them still describes names the check it was projected from.
pub fn trail_in(scenario: &Value, projections: &Projections, path: &str) -> Trail {
    let mut trail = trail(scenario, path);
    if let Trail::Pulled {
        key,
        projected_from,
        ..
    } = &mut trail
    {
        if key == path {
            *projected_from = projections::from(scenario, projections, path).map(str::to_string);
        }
    }
    trail
}

/// The trail for one figure path — see the module doc for the precedence.
/// A malformed ledger entry reads as no entry rather than panicking; the
/// strict `Scenario` parser reports it properly on the next `tax estimate`.
pub fn trail(scenario: &Value, path: &str) -> Trail {
    let entry = scenario
        .get("sources")
        .and_then(|s| s.get(path))
        .and_then(|e| serde_json::from_value::<SourceEntry>(e.clone()).ok());
    let live = get(scenario, path).and_then(node_amount);
    if let Some(e) = &entry {
        if describes_live(e, live) {
            return Trail::Sourced(e.clone());
        }
    }
    match covering_stamp(scenario, path) {
        Some((key, stamp, line)) => {
            // The stamp reads through its one typed shape. A malformed stamp
            // keeps what it can as plain strings (`?` otherwise); the strict
            // `Scenario` parser reports it on the next `tax estimate`.
            let (provider, as_of, captures) =
                match serde_json::from_value::<PulledStamp>(stamp.clone()) {
                    Ok(s) => (s.provider, s.as_of, s.captures.unwrap_or_default()),
                    Err(_) => {
                        let raw = |k: &str| {
                            stamp
                                .get(k)
                                .and_then(Value::as_str)
                                .unwrap_or("?")
                                .to_string()
                        };
                        (raw("provider"), raw("as_of"), BTreeMap::new())
                    }
                };
            Trail::Pulled {
                key,
                provider,
                as_of,
                line,
                superseded: entry,
                captures,
                projected_from: None,
            }
        }
        None => match (entry, live) {
            (Some(entry), Some(live)) => Trail::Stale { entry, live },
            _ => Trail::None,
        },
    }
}

/// The `pulled` stamp covering `path`, with its key and (for a per-line
/// stamp) the line matched — see the module doc for the covering rule.
fn covering_stamp<'a>(
    scenario: &'a Value,
    path: &str,
) -> Option<(String, &'a Value, Option<String>)> {
    let pulled = scenario.get("pulled")?.as_object()?;
    if let Some(stamp) = pulled.get(path) {
        return Some((path.to_string(), stamp, None));
    }
    // Longest covering prefix first, so `a.b` beats `a` for `a.b.c`.
    let mut keys: Vec<&String> = pulled
        .keys()
        .filter(|k| path.starts_with(&format!("{k}.")))
        .collect();
    keys.sort_by_key(|k| std::cmp::Reverse(k.len()));
    for key in keys {
        let stamp = &pulled[key];
        let rest = &path[key.len() + 1..];
        match stamp.get("lines").and_then(Value::as_object) {
            Some(lines) => {
                // Per-line stamps name the machine's own lines of one
                // worksheet: entry 0 under `schedule_e`, or — a keyed
                // worksheet's stamp — the entry its key indexes
                // (`schedule_e.2` stamps `schedule_e.2.<line>`).
                let indexed = key
                    .rsplit_once('.')
                    .is_some_and(|(_, last)| last.chars().all(|c| c.is_ascii_digit()));
                let line = if indexed {
                    Some(rest).filter(|r| !r.contains('.'))
                } else {
                    rest.strip_prefix("0.")
                };
                if let Some(line) = line {
                    if lines.contains_key(line) {
                        return Some((key.clone(), stamp, Some(line.to_string())));
                    }
                }
            }
            None => return Some((key.clone(), stamp, None)),
        }
    }
    None
}

/// Remove the `pulled` stamp covering `path` so the machine stops treating
/// the figure as its own (a per-line stamp loses just that line). Returns
/// whether anything was removed.
pub fn remove_pulled_stamp(scenario: &mut Value, path: &str) -> bool {
    let Some((key, _, line)) = covering_stamp(scenario, path).map(|(k, s, l)| (k, s.clone(), l))
    else {
        return false;
    };
    let Some(pulled) = scenario.get_mut("pulled").and_then(Value::as_object_mut) else {
        return false;
    };
    match line {
        Some(line) => pulled
            .get_mut(&key)
            .and_then(|s| s.get_mut("lines"))
            .and_then(Value::as_object_mut)
            .and_then(|lines| lines.remove(&line))
            .is_some(),
        None => pulled.remove(&key).is_some(),
    }
}

/// The exact `tax note figure` invocation that would give a figure a trail —
/// the doctor's fix line and the `--why` hint for an untrailed figure. The
/// source and rationale are placeholders the person fills in.
pub fn fix_invocation(path: &str, value: Amount) -> String {
    format!(
        "tax note figure {path} --value {} --source <document|cli|owner|computed>:<ref> \
         --why \"<rationale>\"",
        value.money().amount
    )
}

/// The trail as a DTO fragment: `{ kind: sourced|pulled|none, … }` — what the
/// estimate DTO carries per figure and what `--why` emits.
pub fn trail_value(trail: &Trail) -> Value {
    match trail {
        Trail::Sourced(entry) => {
            let mut v = serde_json::to_value(entry).unwrap_or_else(|_| json!({}));
            if let Some(obj) = v.as_object_mut() {
                obj.insert("kind".into(), json!("sourced"));
            }
            v
        }
        Trail::Pulled {
            key,
            provider,
            as_of,
            line,
            superseded,
            captures,
            projected_from,
        } => {
            let mut v = json!({
                "kind": "pulled",
                "stamp": key,
                "provider": provider,
                "as_of": as_of,
                "line": line,
                "superseded": superseded.as_ref().and_then(|e| serde_json::to_value(e).ok()),
            });
            if !captures.is_empty() {
                v["captures"] = json!(captures);
            }
            if let Some(date) = projected_from {
                v["projected_from"] = json!(date);
            }
            v
        }
        Trail::Stale { entry, live } => {
            let mut v = serde_json::to_value(entry).unwrap_or_else(|_| json!({}));
            if let Some(obj) = v.as_object_mut() {
                obj.insert("kind".into(), json!("sourced-stale"));
                obj.insert("live_value".into(), json!(live.money().amount));
            }
            v
        }
        Trail::None => json!({ "kind": "none" }),
    }
}

/// Every figure's trail, keyed by path — the estimate DTO's `provenance`.
pub fn provenance_map(scenario: &Value, projections: &Projections) -> Map<String, Value> {
    figures(scenario)
        .iter()
        .map(|f| {
            let trail = trail_in(scenario, projections, &f.path);
            (f.path.clone(), trail_value(&trail))
        })
        .collect()
}

// The one-off vocabulary: the sale comparison's input, read here off the
// ledger. The predecessor defined it in `estimate::sale_compare`.
/// A figure the `sources` ledger marks `recurring: false` (`tax note figure
/// --recurring false`): one-off income or expense a repeated year drops.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OneOff {
    /// The figure path (`unlinked_wages`, `schedule_e.0.repairs`).
    pub path: String,
    /// The live figure.
    pub value: Amount,
    pub rationale: String,
    /// Why the marker is NOT applied, when it is not.
    pub skipped: Option<OneOffSkip>,
}

/// Why a `recurring: false` marker is not applied. The marker belongs to the
/// ledger entry, and the entry describes one value: once the live figure has
/// moved on, the marker is no longer known to describe it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum OneOffSkip {
    /// A pull rewrote the figure since the entry was recorded.
    Pulled { provider: String, as_of: String },
    /// The figure was edited outside the ledger since the entry.
    Stale { recorded: String },
    /// The scenario has no figure at the path.
    Missing,
}

impl OneOffSkip {
    pub fn as_str(&self) -> &'static str {
        match self {
            OneOffSkip::Pulled { .. } => "pulled",
            OneOffSkip::Stale { .. } => "stale",
            OneOffSkip::Missing => "missing",
        }
    }
}

/// Every figure the `sources` ledger marks `recurring: false`, in ledger
/// order. The `rental_sale` block is skipped: the sale is one event, and
/// the sale comparison moves it itself. A malformed entry is passed over,
/// as [`trail`] does.
pub fn one_offs(scenario: &Value) -> Vec<OneOff> {
    let Some(sources) = scenario.get("sources").and_then(Value::as_object) else {
        return Vec::new();
    };
    sources
        .iter()
        .filter(|(path, _)| {
            is_figure_path(path) && *path != "rental_sale" && !path.starts_with("rental_sale.")
        })
        .filter_map(|(path, node)| {
            let entry = serde_json::from_value::<SourceEntry>(node.clone()).ok()?;
            if entry.recurring {
                return None;
            }
            let live = get(scenario, path).and_then(node_amount);
            let skipped = match (trail(scenario, path), live) {
                (_, None) => Some(OneOffSkip::Missing),
                (Trail::Sourced(_), _) => None,
                (
                    Trail::Pulled {
                        provider, as_of, ..
                    },
                    _,
                ) => Some(OneOffSkip::Pulled { provider, as_of }),
                (Trail::Stale { entry, .. }, _) => Some(OneOffSkip::Stale {
                    recorded: entry.value,
                }),
                (Trail::None, _) => Some(OneOffSkip::Missing),
            };
            Some(OneOff {
                path: path.clone(),
                value: live.unwrap_or(Amount::ZERO),
                rationale: entry.rationale,
                skipped,
            })
        })
        .collect()
}

/// The scenario with the figure at each path multiplied by `share` (0 drops
/// it, 1 keeps it), to the cent. A figure spelled as a JSON integer (a count)
/// stays one, rounded to the whole unit; anything else is written as the
/// string-decimal. The figures must exist ([`one_offs`] only hands over live
/// ones).
pub fn scaled(scenario: &Value, paths: &[&str], share: Rate) -> Result<Value, String> {
    let mut out = scenario.clone();
    for path in paths {
        let node = get(scenario, path).ok_or_else(|| format!("no figure at `{path}`"))?;
        let amount = node_amount(node).ok_or_else(|| format!("`{path}` is not a figure"))?;
        let integer = matches!(node, Value::Number(n) if n.is_i64() || n.is_u64());
        let cents = share.apply(amount).cents();
        let new = if integer {
            // Half away from zero, as `Rate::apply` rounds cents.
            json!((cents + cents.signum() * 50) / 100)
        } else {
            Value::String(Amount::from_cents(cents).money().amount)
        };
        set(&mut out, path, new)?;
    }
    Ok(out)
}

/// Write `new` at a figure path, creating intermediate objects and arrays
/// as needed (an array grows by appending — index `len` is allowed, `len+1`
/// is not). Returns the node it replaced. Refuses to descend through a
/// non-container.
pub fn set(scenario: &mut Value, path: &str, new: Value) -> Result<Option<Value>, String> {
    let segs = segments(path)?;
    set_in(scenario, &segs, new, path)
}

fn set_in(
    node: &mut Value,
    segs: &[Segment],
    new: Value,
    path: &str,
) -> Result<Option<Value>, String> {
    let (head, tail) = segs.split_first().expect("segments is non-empty");
    let last = tail.is_empty();
    match head {
        Segment::Key(k) => {
            let obj = node
                .as_object_mut()
                .ok_or_else(|| format!("figure path `{path}`: `{k}`'s parent is not an object"))?;
            if last {
                return Ok(obj.insert(k.clone(), new));
            }
            let child = obj.entry(k.clone()).or_insert_with(|| empty_for(&tail[0]));
            set_in(child, tail, new, path)
        }
        Segment::Index(i) => {
            let arr = node.as_array_mut().ok_or_else(|| {
                format!("figure path `{path}`: index {i}'s parent is not an array")
            })?;
            if *i > arr.len() {
                return Err(format!(
                    "figure path `{path}`: index {i} is past the end (the array has {} entries; \
                     a new entry is index {})",
                    arr.len(),
                    arr.len()
                ));
            }
            if *i == arr.len() {
                arr.push(if last {
                    Value::Null
                } else {
                    empty_for(&tail[0])
                });
            }
            if last {
                let prev = std::mem::replace(&mut arr[*i], new);
                return Ok(if prev.is_null() { None } else { Some(prev) });
            }
            set_in(&mut arr[*i], tail, new, path)
        }
    }
}

fn empty_for(next: &Segment) -> Value {
    match next {
        Segment::Key(_) => Value::Object(Map::new()),
        Segment::Index(_) => Value::Array(Vec::new()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The one predicate has the reader's subtree semantics: nothing under
    /// `pulled`/`sources`/`decisions` is a figure, so `tax note figure
    /// sources.x.value` can never rewrite a ledger entry through the figure
    /// writer.
    #[test]
    fn non_figure_paths_exclude_their_subtrees() {
        assert!(!is_figure_path("pulled"));
        assert!(!is_figure_path("pulled.wages"));
        assert!(!is_figure_path("sources.wages.value"));
        assert!(!is_figure_path("decisions.0.figures"));
        assert!(!is_figure_path("savings.hysa_apy"));
        assert!(is_figure_path("wages"));
        assert!(is_figure_path("savings.cash_on_hand"));
        // A prefix that is not a path component stays a figure.
        assert!(is_figure_path("sourcesx"));
    }

    /// A business's facts never read as figures, even when they parse as
    /// money (a business-use percent, a numeric description); its income
    /// and each cost's amount do.
    #[test]
    fn only_a_business_s_money_is_a_figure() {
        let s = json!({
            "businesses": [{
                "name": "2026",
                "began": "2026-03-01",
                "gross_receipts": "1000",
                "costs": [{
                    "date": "2026-03-02", "amount": "40", "category": "office",
                    "business_use": "62.5", "description": "123"
                }]
            }]
        });
        let paths: Vec<String> = figures(&s).into_iter().map(|f| f.path).collect();
        assert_eq!(
            paths,
            ["businesses.0.gross_receipts", "businesses.0.costs.0.amount"]
        );
        assert!(!is_figure_path("businesses.0.costs.0.business_use"));
        // The election years are facts, though each is a number.
        assert!(!is_figure_path("businesses.0.de_minimis_years.0"));
        assert!(is_figure_path("businesses.1.other_income"));
    }

    fn sample() -> Value {
        json!({
            "schema": "estimate-scenario/v1",
            "tax_year": 2026,
            "filing_status": "mfj",
            "note": "synthetic",
            "wages": "100000",
            "interest": 250,
            "short_term_gains": "0",
            "dependents_ctc": 1,
            "has_401k": true,
            "hsa_coverage": "family",
            "itemized": { "charitable": "500" },
            "withholding_plan": { "remaining_checks": 8, "per_check_regular": "1000", "per_check_extra": "200" },
            "schedule_e": [{
                "property": "unit A", "rents": "2000", "repairs": "300",
                "depreciation": "1234.56", "owner_paid": { "repairs": "50" }
            }],
            "estimated_payments": [{ "date": "2026-04-15", "amount": "250" }],
            "savings": { "cash_on_hand": "5000", "hysa_apy": "0.04", "emergency_months_target": 6 },
            "pulled": {
                "wages": { "provider": "insp", "as_of": "2026-08-01" },
                "withholding_plan.remaining_checks": { "provider": "insp", "as_of": "2026-08-01" },
                "schedule_e": { "provider": "rental", "as_of": "2026-09-01",
                                "lines": { "rents": "2000.00", "repairs": "300.00" } }
            },
            "sources": {
                "schedule_e.0.depreciation": {
                    "value": "1234.56",
                    "source": { "kind": "computed", "ref": "building_basis / 27.5" },
                    "rationale": "straight line",
                    "recorded_on": "2026-02-17"
                }
            }
        })
    }

    #[test]
    fn paths_parse_and_point() {
        assert_eq!(
            pointer("schedule_e.0.depreciation").unwrap(),
            "/schedule_e/0/depreciation"
        );
        assert_eq!(pointer("wages").unwrap(), "/wages");
        assert!(segments("").is_err());
        assert!(segments("a..b").is_err());
        assert!(segments("Wages").is_err());
        assert!(segments("a/b").is_err());
        assert_eq!(
            segments("filing_split.spouse_a.wages").unwrap(),
            vec![
                Segment::Key("filing_split".into()),
                Segment::Key("spouse_a".into()),
                Segment::Key("wages".into())
            ]
        );
    }

    #[test]
    fn figures_are_the_numeric_leaves_outside_the_envelope() {
        let paths: Vec<String> = figures(&sample()).into_iter().map(|f| f.path).collect();
        assert_eq!(
            paths,
            vec![
                "wages",
                "interest",
                "short_term_gains",
                "dependents_ctc",
                "itemized.charitable",
                "withholding_plan.remaining_checks",
                "withholding_plan.per_check_regular",
                "withholding_plan.per_check_extra",
                "schedule_e.0.rents",
                "schedule_e.0.repairs",
                "schedule_e.0.depreciation",
                "schedule_e.0.owner_paid.repairs",
                "estimated_payments.0.amount",
                "savings.cash_on_hand",
            ]
        );
        // tax_year, booleans, labels, dates and enum strings are not figures —
        // nor are the schema's non-money numeric leaves (a yield rate, a
        // months-of-cover preference), excluded by full path.
        assert!(!paths
            .iter()
            .any(|p| p == "tax_year" || p.contains("date") || p == "has_401k"));
        assert!(!paths
            .iter()
            .any(|p| p == "savings.hysa_apy" || p == "savings.emergency_months_target"));
    }

    #[test]
    fn a_trail_is_a_ledger_entry_a_stamp_or_nothing() {
        let s = sample();
        assert!(
            matches!(trail(&s, "schedule_e.0.depreciation"), Trail::Sourced(e) if e.value == "1234.56")
        );
        assert!(matches!(
            trail(&s, "wages"),
            Trail::Pulled { key, provider, line: None, .. } if key == "wages" && provider == "insp"
        ));
        // A nested stamp keyed by the dotted path.
        assert!(matches!(
            trail(&s, "withholding_plan.remaining_checks"),
            Trail::Pulled { .. }
        ));
        // The worksheet stamp covers only the lines it names, on entry 0.
        assert!(matches!(
            trail(&s, "schedule_e.0.rents"),
            Trail::Pulled { key, line: Some(line), .. } if key == "schedule_e" && line == "rents"
        ));
        assert_eq!(trail(&s, "schedule_e.0.owner_paid.repairs"), Trail::None);
        assert_eq!(trail(&s, "withholding_plan.per_check_extra"), Trail::None);
        assert_eq!(trail(&s, "interest"), Trail::None);
        // A stamp without per-line detail covers the whole nested figure.
        let mut whole = sample();
        whole["pulled"]["schedule_e"] = json!({ "provider": "rental", "as_of": "2026-09-01" });
        assert!(matches!(
            trail(&whole, "schedule_e.0.depreciation"),
            Trail::Sourced(_)
        ));
        assert!(matches!(
            trail(&whole, "schedule_e.0.owner_paid.repairs"),
            Trail::Pulled { .. }
        ));
    }

    #[test]
    fn a_ledger_entry_is_the_trail_only_while_it_describes_the_live_figure() {
        // The figure moved on with no stamp to explain it: stale, a finding.
        let mut s = sample();
        s["schedule_e"][0]["depreciation"] = json!("1300");
        assert!(matches!(
            trail(&s, "schedule_e.0.depreciation"),
            Trail::Stale { entry, live } if entry.value == "1234.56" && live == Amount::from_dollars(1300)
        ));
        // The machine overwrote it (an exact lift re-pulled a hand figure):
        // the stamp is the trail and the entry is reported as superseded.
        let mut s = sample();
        s["sources"]["wages"] = json!({
            "value": "90000.00",
            "source": { "kind": "owner", "ref": "stated" },
            "rationale": "estimate",
            "recorded_on": "2026-07-01"
        });
        assert!(matches!(
            trail(&s, "wages"),
            Trail::Pulled { superseded: Some(e), .. } if e.value == "90000.00"
        ));
        // Spelling differences are not staleness: "250" vs 250.00.
        let mut s = sample();
        s["sources"]["interest"] = json!({
            "value": "250.00",
            "source": { "kind": "document", "ref": "1099-INT" },
            "rationale": "box 1",
            "recorded_on": "2026-07-01"
        });
        assert!(matches!(trail(&s, "interest"), Trail::Sourced(_)));
    }

    #[test]
    fn removing_a_stamp_hands_the_figure_to_the_owner() {
        let mut s = sample();
        assert!(remove_pulled_stamp(&mut s, "wages"));
        assert!(s["pulled"].get("wages").is_none());
        assert!(!remove_pulled_stamp(&mut s, "wages"));
        // A per-line stamp loses just the line; the worksheet stamp stays.
        assert!(remove_pulled_stamp(&mut s, "schedule_e.0.repairs"));
        assert!(s["pulled"]["schedule_e"]["lines"].get("repairs").is_none());
        assert_eq!(s["pulled"]["schedule_e"]["lines"]["rents"], "2000.00");
        // A keyed worksheet's stamp at its index covers that entry's lines.
        s["pulled"]["schedule_e.1"] = json!({ "provider": "rental", "as_of": "2026-09-01",
            "key": "2", "lines": { "rents": "900.00" } });
        assert!(matches!(
            trail(&s, "schedule_e.1.rents"),
            Trail::Pulled { .. }
        ));
        assert!(matches!(trail(&s, "schedule_e.1.hoa"), Trail::None));
        assert!(remove_pulled_stamp(&mut s, "schedule_e.1.rents"));
        assert!(s["pulled"]["schedule_e.1"]["lines"].get("rents").is_none());
        assert_eq!(trail(&s, "schedule_e.0.repairs"), Trail::None);
    }

    #[test]
    fn set_creates_intermediates_and_reports_the_previous_node() {
        let mut s = sample();
        assert_eq!(
            set(&mut s, "wages", json!("110000")).unwrap(),
            Some(json!("100000"))
        );
        assert_eq!(
            set(&mut s, "prior_year.total_tax", json!("9000")).unwrap(),
            None
        );
        assert_eq!(s["prior_year"]["total_tax"], "9000");
        assert_eq!(set(&mut s, "schedule_e.1.hoa", json!("100")).unwrap(), None);
        assert_eq!(s["schedule_e"][1]["hoa"], "100");
        assert!(set(&mut s, "schedule_e.5.hoa", json!("100")).is_err());
        assert!(set(&mut s, "wages.nested", json!("1")).is_err());
        assert!(set(&mut s, "schedule_e.property", json!("1")).is_err());
    }

    fn one_off_entry(value: &str) -> Value {
        json!({
            "value": value,
            "source": { "kind": "owner", "ref": "stated" },
            "rationale": "a one-time payment",
            "recorded_on": "2026-07-01",
            "recurring": false
        })
    }

    #[test]
    fn one_offs_apply_only_while_the_entry_describes_the_live_figure() {
        let mut s = sample();
        // Live: applied.
        s["sources"]["interest"] = one_off_entry("250");
        // The figure moved on outside the ledger: stale, not applied.
        s["sources"]["itemized.charitable"] = one_off_entry("400");
        // A pull rewrote it: not applied.
        s["sources"]["wages"] = one_off_entry("90000");
        // No figure there at all.
        s["sources"]["unlinked_wages"] = one_off_entry("10");
        // The sale is never a one-off figure, marker or not.
        s["rental_sale"] = json!({ "sale_price": "1000" });
        s["sources"]["rental_sale.sale_price"] = one_off_entry("1000");
        let got = one_offs(&s);
        let by = |path: &str| got.iter().find(|o| o.path == path).unwrap();
        assert_eq!(got.len(), 4, "{got:?}");
        assert_eq!(by("interest").skipped, None);
        assert_eq!(by("interest").value, Amount::from_dollars(250));
        assert_eq!(by("interest").rationale, "a one-time payment");
        assert_eq!(
            by("itemized.charitable").skipped,
            Some(OneOffSkip::Stale {
                recorded: "400".into()
            })
        );
        assert!(matches!(
            &by("wages").skipped,
            Some(OneOffSkip::Pulled { provider, .. }) if provider == "insp"
        ));
        assert_eq!(by("unlinked_wages").skipped, Some(OneOffSkip::Missing));
        // A recurring entry (the default) is not a one-off.
        assert!(!got.iter().any(|o| o.path == "schedule_e.0.depreciation"));
    }

    #[test]
    fn scaling_keeps_the_spelling_and_rounds() {
        let s = sample();
        let half = Rate::from_millionths(500_000);
        let out = scaled(
            &s,
            &["wages", "interest", "dependents_ctc", "itemized.charitable"],
            half,
        )
        .unwrap();
        assert_eq!(out["wages"], "50000.00");
        // An integer stays an integer, rounded half away from zero.
        assert_eq!(out["interest"], 125);
        assert_eq!(out["dependents_ctc"], 1);
        assert_eq!(out["itemized.charitable"], Value::Null);
        assert_eq!(out["itemized"]["charitable"], "250.00");
        let zero = scaled(&s, &["wages"], Rate::from_millionths(0)).unwrap();
        assert_eq!(zero["wages"], "0.00");
        assert!(scaled(&s, &["unlinked_wages"], half).is_err());
    }

    #[test]
    fn the_dto_fragment_and_the_fix_line() {
        let s = sample();
        let map = provenance_map(&s, &Projections::new());
        assert_eq!(map["wages"]["kind"], "pulled");
        assert_eq!(map["wages"]["provider"], "insp");
        assert_eq!(map["schedule_e.0.depreciation"]["kind"], "sourced");
        assert_eq!(
            map["schedule_e.0.depreciation"]["source"]["ref"],
            "building_basis / 27.5"
        );
        assert_eq!(map["schedule_e.0.rents"]["line"], "rents");
        assert_eq!(map["interest"]["kind"], "none");
        let mut stale = s.clone();
        stale["schedule_e"][0]["depreciation"] = json!("1300");
        let map = provenance_map(&stale, &Projections::new());
        assert_eq!(map["schedule_e.0.depreciation"]["kind"], "sourced-stale");
        assert_eq!(map["schedule_e.0.depreciation"]["value"], "1234.56");
        assert_eq!(map["schedule_e.0.depreciation"]["live_value"], "1300.00");
        assert_eq!(
            fix_invocation("interest", Amount::from_dollars(250)),
            "tax note figure interest --value 250.00 --source <document|cli|owner|computed>:<ref> --why \"<rationale>\""
        );
    }
}
