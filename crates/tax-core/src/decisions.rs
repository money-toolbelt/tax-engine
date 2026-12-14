//! The decisions ledger — the command-layer view of the scenario's **"why
//! not" trail**, sibling of [`crate::provenance`].
//!
//! The figure ledger (`sources`) records why a VALUE is what it is. This
//! ledger (`decisions[]`) records a CHOICE that is not a figure: an election
//! not taken, a path chosen over another, a headroom kept — with the
//! alternatives rejected and why, the premises the choice rests on, and
//! what would make it worth revisiting. It exists because rejected
//! alternatives are exactly what a later session needs to avoid
//! re-litigating, and were never written down (docs/ideas/IDEAS.md,
//! 2026-09-20).
//!
//! This module is the ONE place that reads `decisions[]` out of the raw
//! scenario JSON and writes it back, so `tax note decide`, `tax note figure
//! --decision`, `tax estimate --why`, `tax decisions` and `tax doctor` all
//! agree on what a decision is and how a figure links to one. The engine
//! never reads any of it.
//!
//! A figure and a decision link from either side: a decision names the
//! figure paths it governs (`figures`), and a figure's ledger entry names
//! the decisions it follows from (`sources.<path>.decisions`). Readers take
//! the union — [`linked_to_figure`].

use serde_json::Value;

use crate::estimate::scenario::{Decision, DecisionBody, Rejected};
use crate::provenance;

/// Every readable decision in the scenario, in file order, plus one message
/// per entry that does not parse (`decisions[i]: <what serde said>`). The
/// degradation is per element — like `provenance::trail`, where a
/// malformed ledger entry costs only its own path — so one typo'd decision
/// never hides the others, and the doctor can count and name the
/// unreadable ones (the strict `Scenario` parser, `tax estimate`, names
/// the field).
pub fn read(scenario: &Value) -> (Vec<Decision>, Vec<String>) {
    let mut decisions = Vec::new();
    let mut unreadable = Vec::new();
    match scenario.get("decisions") {
        None | Some(Value::Null) => {}
        Some(Value::Array(items)) => {
            for (i, item) in items.iter().enumerate() {
                match serde_json::from_value::<Decision>(item.clone()) {
                    Ok(d) => decisions.push(d),
                    Err(e) => unreadable.push(format!("decisions[{i}]: {e}")),
                }
            }
        }
        Some(_) => unreadable.push("decisions: not an array".into()),
    }
    (decisions, unreadable)
}

/// The readable decisions only. Every surface that can report an
/// unreadable entry (a DTO, a warning, an error message) goes through
/// [`read`] instead, so a short list is never mistaken for a short ledger.
pub fn all(scenario: &Value) -> Vec<Decision> {
    read(scenario).0
}

/// The "and N entries are unreadable" suffix for an error that lists the
/// known ids, so an id that IS in the file but does not parse is not
/// reported as simply unknown. Empty when every entry reads.
pub fn unreadable_suffix(unreadable: &[String]) -> String {
    if unreadable.is_empty() {
        String::new()
    } else {
        format!(
            " ({} unreadable: {} — `tax estimate` names the field)",
            unreadable.len(),
            unreadable.join("; ")
        )
    }
}

/// The decision with this id, if any.
pub fn find(scenario: &Value, id: &str) -> Option<Decision> {
    all(scenario).into_iter().find(|d| d.id == id)
}

/// The decisions behind one figure: those whose `figures` name the path,
/// plus those the figure's own ledger entry links (`decisions`), each once,
/// in file order — and, beside them, the unreadable entries that would
/// link the same way as far as their raw JSON says (an `id` the entry
/// links, or a `figures` element naming the path), so `--why` can say "a
/// decision behind this figure does not parse" instead of "none".
pub fn linked_to_figure(scenario: &Value, path: &str) -> (Vec<Decision>, Vec<String>) {
    let from_entry: Vec<String> = scenario
        .get("sources")
        .and_then(|s| s.get(path))
        .and_then(|e| e.get("decisions"))
        .and_then(|d| serde_json::from_value(d.clone()).ok())
        .unwrap_or_default();
    let (readable, _) = read(scenario);
    let linked = readable
        .into_iter()
        .filter(|d| d.body.figures.iter().any(|f| f == path) || from_entry.contains(&d.id))
        .collect();
    let mut unreadable = Vec::new();
    if let Some(items) = scenario.get("decisions").and_then(Value::as_array) {
        for (i, item) in items.iter().enumerate() {
            if let Err(e) = serde_json::from_value::<Decision>(item.clone()) {
                let raw_id = item.get("id").and_then(Value::as_str);
                let names_path = item
                    .get("figures")
                    .and_then(Value::as_array)
                    .is_some_and(|f| f.iter().any(|v| v.as_str() == Some(path)));
                if names_path || raw_id.is_some_and(|id| from_entry.iter().any(|l| l == id)) {
                    unreadable.push(format!("decisions[{i}]: {e}"));
                }
            }
        }
    }
    (linked, unreadable)
}

/// Insert or replace the decision with `decision.id`, keeping file order
/// for a replacement. Returns the version it replaced. Replacing an entry
/// that does not parse is **refused**: the ledger promises never to drop a
/// version, and an unreadable one cannot be carried into the history — it
/// has to be fixed by hand first (`tax estimate` names the field).
pub fn upsert(scenario: &mut Value, decision: &Decision) -> Result<Option<Decision>, String> {
    let node = serde_json::to_value(decision).map_err(|e| format!("serializing decision: {e}"))?;
    let obj = scenario
        .as_object_mut()
        .ok_or("the scenario is not an object")?;
    let list = obj
        .entry("decisions")
        .or_insert_with(|| Value::Array(Vec::new()));
    let Some(items) = list.as_array_mut() else {
        return Err("the scenario's `decisions` is not an array — fix it by hand first".into());
    };
    let at = items
        .iter()
        .position(|d| d.get("id") == Some(&Value::String(decision.id.clone())));
    match at {
        Some(i) => {
            let old = serde_json::from_value::<Decision>(items[i].clone()).map_err(|e| {
                format!(
                    "decisions[{i}] (id `{}`) does not parse ({e}) — fix it by hand first, or \
                     it would be overwritten with its history lost",
                    decision.id
                )
            })?;
            items[i] = node;
            Ok(Some(old))
        }
        None => {
            items.push(node);
            Ok(None)
        }
    }
}

/// The decision's linked figure paths that are NOT figures of the scenario
/// — a decision recorded before its figure, or a path that was mistyped.
/// The doctor's `decision-links` finding and `note decide`'s warning.
pub fn dangling_figures(scenario: &Value, decision: &Decision) -> Vec<String> {
    let present = provenance::figures(scenario);
    decision
        .body
        .figures
        .iter()
        .filter(|f| !present.iter().any(|p| &p.path == *f))
        .cloned()
        .collect()
}

/// The default id for a new decision: the topic slugified, then the date —
/// `extra-withholding-headroom-2026-09-20`. Distinct topics on one day get
/// distinct ids; the same topic re-decided on the same day is the same
/// decision (an update), which is the intent.
pub fn derive_id(topic: &str, date: &str) -> String {
    let mut slug = String::new();
    for c in topic.chars() {
        let c = c.to_ascii_lowercase();
        if c.is_ascii_lowercase() || c.is_ascii_digit() {
            slug.push(c);
        } else if !slug.ends_with('-') && !slug.is_empty() {
            slug.push('-');
        }
    }
    let slug = slug.trim_end_matches('-');
    if slug.is_empty() {
        date.to_string()
    } else {
        format!("{slug}-{date}")
    }
}

/// Parse one `--not "<option>: <because>"` argument. The first `:` splits;
/// both halves must be non-empty.
pub fn parse_rejected(raw: &str) -> Result<Rejected, String> {
    let Some((option, because)) = raw.split_once(':') else {
        return Err(format!("--not must be `<option>: <because>` (got `{raw}`)"));
    };
    let (option, because) = (option.trim(), because.trim());
    if option.is_empty() || because.is_empty() {
        return Err(format!(
            "--not needs both an option and a reason, `<option>: <because>` (got `{raw}`)"
        ));
    }
    Ok(Rejected {
        option: option.to_string(),
        because: because.to_string(),
    })
}

/// The prose line `tax note decide` appends to the year's notes — the whole
/// decision in one sentence, so the notes file stays a complete history
/// even for a reader without the JSON.
pub fn prose(decision: &Decision, replaced: Option<&DecisionBody>) -> String {
    let b = &decision.body;
    let mut line = format!("decision {}: {} — chose {}", decision.id, b.topic, b.chosen);
    for r in &b.rejected {
        line.push_str(&format!("; not {} ({})", r.option, r.because));
    }
    if !b.premises.is_empty() {
        line.push_str(&format!("; premises: {}", b.premises.join("; ")));
    }
    if !b.revisit_when.is_empty() {
        line.push_str(&format!("; revisit when: {}", b.revisit_when.join("; ")));
    }
    if !b.figures.is_empty() {
        line.push_str(&format!("; figures: {}", b.figures.join(", ")));
    }
    if !b.sources.is_empty() {
        line.push_str(&format!("; sources: {}", b.sources.join(", ")));
    }
    if let Some(old) = replaced {
        line.push_str(&format!(
            " (supersedes the {} version: chose {})",
            old.decided_on, old.chosen
        ));
    }
    line
}

/// The text rendering of one decision, indented by `indent` — shared by
/// `tax decisions show`, `tax decisions list --revisit` and `tax estimate
/// --why`, so a decision reads the same everywhere.
pub fn render(decision: &Decision, indent: &str) -> String {
    let b = &decision.body;
    let mut out = format!(
        "{indent}{} ({}) {}\n{indent}  chose: {}\n",
        decision.id, b.decided_on, b.topic, b.chosen
    );
    for r in &b.rejected {
        out.push_str(&format!("{indent}  not: {} — {}\n", r.option, r.because));
    }
    for p in &b.premises {
        out.push_str(&format!("{indent}  premise: {p}\n"));
    }
    for r in &b.revisit_when {
        out.push_str(&format!("{indent}  revisit when: {r}\n"));
    }
    if !b.figures.is_empty() {
        out.push_str(&format!("{indent}  figures: {}\n", b.figures.join(", ")));
    }
    if !b.sources.is_empty() {
        out.push_str(&format!("{indent}  sources: {}\n", b.sources.join(", ")));
    }
    if let Some(session) = &b.session {
        out.push_str(&format!("{indent}  session: {session}\n"));
    }
    for (i, old) in decision.history.iter().rev().enumerate() {
        out.push_str(&format!(
            "{indent}  previously ({}, version {}): chose {}\n",
            old.decided_on,
            decision.history.len() - i,
            old.chosen
        ));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn decision(id: &str, figures: &[&str]) -> Decision {
        Decision {
            id: id.into(),
            body: DecisionBody {
                decided_on: "2026-09-20".into(),
                topic: "extra withholding".into(),
                chosen: "keep 200".into(),
                rejected: vec![Rejected {
                    option: "drop to 90".into(),
                    because: "no headroom".into(),
                }],
                premises: vec!["bonus timing unknown".into()],
                revisit_when: vec!["bonus date known".into()],
                figures: figures.iter().map(|s| s.to_string()).collect(),
                sources: vec![],
                session: None,
            },
            history: vec![],
        }
    }

    fn sample() -> Value {
        json!({
            "schema": "estimate-scenario/v1",
            "filing_status": "mfj",
            "wages": "100000",
            "withholding_plan": { "remaining_checks": 8, "per_check_regular": "1000", "per_check_extra": "200" },
            "sources": {
                "wages": {
                    "value": "100000", "source": { "kind": "owner", "ref": "stated" },
                    "rationale": "r", "recorded_on": "2026-09-20",
                    "decisions": ["by-entry"]
                }
            },
            "decisions": [
                serde_json::to_value(decision("by-figure", &["withholding_plan.per_check_extra"])).unwrap(),
                serde_json::to_value(decision("by-entry", &[])).unwrap(),
                serde_json::to_value(decision("dangling", &["wages", "itemized.charitable"])).unwrap(),
            ]
        })
    }

    #[test]
    fn readers_see_the_ledger_and_link_from_either_side() {
        let s = sample();
        assert_eq!(all(&s).len(), 3);
        assert_eq!(find(&s, "by-entry").unwrap().id, "by-entry");
        assert!(find(&s, "nope").is_none());
        let ids = |path: &str| -> Vec<String> {
            linked_to_figure(&s, path)
                .0
                .into_iter()
                .map(|d| d.id)
                .collect()
        };
        assert_eq!(
            ids("withholding_plan.per_check_extra"),
            vec!["by-figure".to_string()]
        );
        // The entry's own link, and the decision naming the path — once each.
        assert_eq!(
            ids("wages"),
            vec!["by-entry".to_string(), "dangling".to_string()]
        );
        assert!(ids("interest").is_empty());
        assert!(all(&json!({ "schema": "x" })).is_empty());
        // Degradation is per element: one typo'd entry costs only itself,
        // and is counted and named for the doctor.
        let mut s = sample();
        s["decisions"][1]["premise"] = json!(["typo"]);
        let (ok, unreadable) = read(&s);
        let ids: Vec<&str> = ok.iter().map(|d| d.id.as_str()).collect();
        assert_eq!(ids, vec!["by-figure", "dangling"]);
        assert_eq!(unreadable.len(), 1);
        assert!(
            unreadable[0].starts_with("decisions[1]: unknown field `premise`"),
            "{unreadable:?}"
        );
        assert!(unreadable_suffix(&unreadable).starts_with(" (1 unreadable: decisions[1]:"));
        assert_eq!(unreadable_suffix(&[]), "");
        let (ok, unreadable) = read(&json!({ "decisions": "not a list" }));
        assert!(ok.is_empty());
        assert_eq!(unreadable, vec!["decisions: not an array".to_string()]);
        // A figure's readers see the unreadable entries that would link to
        // it (by raw id from the entry, or by a raw `figures` element) and
        // no others.
        let (linked, unreadable) = linked_to_figure(&s, "wages");
        assert_eq!(linked.len(), 1, "the readable `dangling` still names wages");
        assert_eq!(
            unreadable.len(),
            1,
            "`by-entry` is linked from the entry and unreadable"
        );
        assert!(unreadable[0].starts_with("decisions[1]:"));
        assert!(linked_to_figure(&s, "withholding_plan.per_check_extra")
            .1
            .is_empty());
    }

    #[test]
    fn upsert_keeps_order_and_reports_the_replaced_version() {
        let mut s = sample();
        let mut d = decision("by-entry", &["wages"]);
        d.body.chosen = "changed".into();
        let old = upsert(&mut s, &d).unwrap().unwrap();
        assert_eq!(old.body.chosen, "keep 200");
        let ids: Vec<&str> = s["decisions"]
            .as_array()
            .unwrap()
            .iter()
            .map(|d| d["id"].as_str().unwrap())
            .collect();
        assert_eq!(ids, vec!["by-figure", "by-entry", "dangling"]);
        assert_eq!(s["decisions"][1]["chosen"], "changed");
        assert!(upsert(&mut s, &decision("new", &[])).unwrap().is_none());
        assert_eq!(s["decisions"].as_array().unwrap().len(), 4);
        let mut bare = json!({ "schema": "x" });
        upsert(&mut bare, &decision("first", &[])).unwrap();
        assert_eq!(bare["decisions"][0]["id"], "first");
        // Replacing an entry that does not parse is refused, untouched: its
        // history could not be carried and would be lost.
        let mut s = sample();
        s["decisions"][1]["premise"] = json!(["typo"]);
        let before = s.clone();
        let err = upsert(&mut s, &decision("by-entry", &[])).unwrap_err();
        assert!(
            err.starts_with("decisions[1] (id `by-entry`) does not parse"),
            "{err}"
        );
        assert_eq!(s, before);
    }

    #[test]
    fn dangling_is_a_linked_path_the_scenario_has_no_figure_at() {
        let s = sample();
        assert!(dangling_figures(&s, &find(&s, "by-figure").unwrap()).is_empty());
        assert_eq!(
            dangling_figures(&s, &find(&s, "dangling").unwrap()),
            vec!["itemized.charitable".to_string()]
        );
    }

    #[test]
    fn ids_derive_from_the_topic_and_the_date() {
        assert_eq!(
            derive_id("Extra withholding: headroom?", "2026-09-20"),
            "extra-withholding-headroom-2026-09-20"
        );
        assert_eq!(
            derive_id("§ 475(f) election", "2026-09-20"),
            "475-f-election-2026-09-20"
        );
        assert_eq!(derive_id("???", "2026-09-20"), "2026-09-20");
    }

    #[test]
    fn a_rejected_option_is_option_colon_because() {
        let r = parse_rejected("drop to 90: no headroom for a Q4 bonus").unwrap();
        assert_eq!(r.option, "drop to 90");
        assert_eq!(r.because, "no headroom for a Q4 bonus");
        // The first colon splits, so the reason may contain one.
        assert_eq!(
            parse_rejected("appraisal: none exists: county value used")
                .unwrap()
                .because,
            "none exists: county value used"
        );
        assert!(parse_rejected("no colon").is_err());
        assert!(parse_rejected("empty reason:").is_err());
        assert!(parse_rejected(": empty option").is_err());
    }

    #[test]
    fn the_prose_line_and_the_render_carry_every_part() {
        let mut d = decision("keep-200", &["withholding_plan.per_check_extra"]);
        let line = prose(&d, None);
        assert_eq!(
            line,
            "decision keep-200: extra withholding — chose keep 200; not drop to 90 (no headroom); \
             premises: bonus timing unknown; revisit when: bonus date known; \
             figures: withholding_plan.per_check_extra"
        );
        let old = d.body.clone();
        d.body.chosen = "drop to 90".into();
        d.history.push(old.clone());
        assert!(
            prose(&d, Some(&old)).ends_with("(supersedes the 2026-09-20 version: chose keep 200)")
        );
        let text = render(&d, "  ");
        assert!(
            text.starts_with("  keep-200 (2026-09-20) extra withholding\n    chose: drop to 90\n")
        );
        assert!(text.contains("    not: drop to 90 — no headroom\n"));
        assert!(text.contains("    revisit when: bonus date known\n"));
        assert!(text.ends_with("    previously (2026-09-20, version 1): chose keep 200\n"));
    }
}
