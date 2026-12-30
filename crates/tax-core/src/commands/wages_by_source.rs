//! `income.wages_by_source`: the estimate's box-1 wages and box-2 federal
//! withholding, line by line, as the scenario holds them. Added in
//! tax-engine; the predecessor printed only the totals.
//!
//! The scenario keeps wages per earner (the top level, or each `filing_split`
//! spouse when the top level is empty) and, for each, per kind of source:
//! the payroll-fed figure (`wages`, `federal_withholding_ytd`, which a pull
//! stamps with its provider) and the hand-entered figure for an employer no
//! pull reaches (`unlinked_wages`, `unlinked_federal_withholding_ytd`). Each
//! line is one of those. A line names its employer when its wages were
//! pulled and an entity in `entities.json` links that provider; otherwise
//! the employer is `null`, never guessed.
//!
//! The lines' wages sum to `income.wages` and their withholding to the
//! federal withholding the engine credits, because the engine folds exactly
//! these fields (`engine::with_additional`, `FilingSplit::combined`). A line
//! with no wages and no withholding is left out.
//!
//! `income.social_security_wages` is the Social Security wages (W-2 boxes 3
//! and 7) beside them, one entry per earner: the scenario records box 3
//! summed over every W-2 of an earner, so it is not split across the lines.
//! An earner's entry is `null` when the scenario does not record it; the
//! engine's Schedule SE assumption is in `schedule_se`, not repeated here.

use serde_json::{json, Value};

use crate::estimate::amount::Amount;
use crate::estimate::scenario::{HouseholdFigures, Scenario};
use crate::store::Entity;

/// The citations every line carries: what the figures are on the form.
fn citations() -> Value {
    json!([
        {
            "text": "Form W-2, box 1 (wages) and box 2 (federal income tax withheld); Form 1040, lines 1a and 25a",
            "url": "https://www.irs.gov/forms-pubs/about-form-w-2"
        }
    ])
}

/// The figure paths of one earner's two kinds of line.
struct Paths {
    earner: Option<&'static str>,
    wages: String,
    withholding: String,
    unlinked_wages: String,
    unlinked_withholding: String,
}

impl Paths {
    fn of(earner: Option<&'static str>) -> Paths {
        let p = |field: &str| match earner {
            Some(e) => format!("filing_split.{e}.{field}"),
            None => field.to_string(),
        };
        Paths {
            earner,
            wages: p("wages"),
            withholding: p("federal_withholding_ytd"),
            unlinked_wages: p("unlinked_wages"),
            unlinked_withholding: p("unlinked_federal_withholding_ytd"),
        }
    }
}

/// The employer an entity names for a pulled wage figure: the entity that
/// links the stamp's provider, preferring one of kind `employer`.
fn employer<'a>(entities: &'a [Entity], trail: &Value) -> Option<&'a Entity> {
    if trail["kind"] != "pulled" {
        return None;
    }
    let provider = trail["provider"].as_str()?;
    let linked: Vec<&Entity> = entities
        .iter()
        .filter(|e| e.linked_cli() == Some(provider))
        .collect();
    linked
        .iter()
        .find(|e| e.kind == "employer")
        .or_else(|| linked.first())
        .copied()
}

fn line(
    earner: Option<&str>,
    source: &str,
    wages: Amount,
    withholding: Amount,
    paths: (&str, &str),
    provenance: &Value,
    entity: Option<&Entity>,
) -> Value {
    let trail = |path: &str| {
        provenance
            .get(path)
            .cloned()
            .unwrap_or_else(|| json!({ "kind": "none" }))
    };
    json!({
        "id": format!("wages.{}{source}", earner.map(|e| format!("{e}.")).unwrap_or_default()),
        "earner": earner,
        "source": source,
        "employer": entity.map(|e| e.name.clone()),
        "entity_id": entity.map(|e| e.id.clone()),
        "wages": wages.money(),
        "federal_withholding": withholding.money(),
        "wages_path": paths.0,
        "withholding_path": paths.1,
        "wages_trail": trail(paths.0),
        "withholding_trail": trail(paths.1),
        "citation": citations(),
    })
}

fn lines_of(
    f: &HouseholdFigures,
    paths: &Paths,
    provenance: &Value,
    entities: &[Entity],
) -> Vec<Value> {
    let mut out = Vec::new();
    if !f.wages.is_zero() || !f.federal_withholding_ytd.is_zero() {
        let entity = employer(entities, &provenance[&paths.wages]);
        out.push(line(
            paths.earner,
            "payroll",
            f.wages,
            f.federal_withholding_ytd,
            (&paths.wages, &paths.withholding),
            provenance,
            entity,
        ));
    }
    if !f.unlinked_wages.is_zero() || !f.unlinked_federal_withholding_ytd.is_zero() {
        out.push(line(
            paths.earner,
            "unlinked",
            f.unlinked_wages,
            f.unlinked_federal_withholding_ytd,
            (&paths.unlinked_wages, &paths.unlinked_withholding),
            provenance,
            None,
        ));
    }
    out
}

/// The lines, from the same figures the plain estimate computes over
/// ([`Scenario::effective_figures`]): each spouse's when the top level is
/// empty and a `filing_split` holds them, the top level's otherwise.
/// `provenance` is the estimate DTO's `provenance` map.
pub(crate) fn wages_by_source(
    scenario: &Scenario,
    provenance: &Value,
    entities: &[Entity],
) -> Vec<Value> {
    match &scenario.filing_split {
        Some(split) if scenario.figures.is_empty() => {
            let mut out = lines_of(
                &split.spouse_a,
                &Paths::of(Some("spouse_a")),
                provenance,
                entities,
            );
            out.extend(lines_of(
                &split.spouse_b,
                &Paths::of(Some("spouse_b")),
                provenance,
                entities,
            ));
            out
        }
        _ => lines_of(&scenario.figures, &Paths::of(None), provenance, entities),
    }
}

/// The citations of a Social Security wages entry.
fn box3_citations() -> Value {
    json!([
        {
            "text": "Form W-2, boxes 3 and 7 (Social Security wages and tips); Schedule SE, line 8a",
            "url": "https://www.irs.gov/forms-pubs/about-form-w-2"
        }
    ])
}

fn box3(earner: Option<&str>, recorded: Option<Amount>, path: &str, provenance: &Value) -> Value {
    json!({
        "earner": earner,
        "social_security_wages": recorded.map(|a| a.money()),
        "recorded": recorded.is_some(),
        "path": path,
        "trail": provenance.get(path).cloned().unwrap_or_else(|| json!({ "kind": "none" })),
        "citation": box3_citations(),
    })
}

/// Each earner's Social Security wages as the scenario records them: the
/// top level's filer (`social_security_wages`) and, on a joint return, the
/// spouse (`spouse_social_security_wages`), or each `filing_split` spouse's
/// own when the top level is empty. An earner with no wages and none
/// recorded is left out.
pub(crate) fn social_security_wages(scenario: &Scenario, provenance: &Value) -> Vec<Value> {
    let has = |wages: Amount, unlinked: Amount, recorded: Option<Amount>| {
        recorded.is_some() || !wages.is_zero() || !unlinked.is_zero()
    };
    let mut out = Vec::new();
    match &scenario.filing_split {
        Some(split) if scenario.figures.is_empty() => {
            for (earner, f) in [("spouse_a", &split.spouse_a), ("spouse_b", &split.spouse_b)] {
                if has(f.wages, f.unlinked_wages, f.social_security_wages) {
                    out.push(box3(
                        Some(earner),
                        f.social_security_wages,
                        &format!("filing_split.{earner}.social_security_wages"),
                        provenance,
                    ));
                }
            }
        }
        _ => {
            let f = &scenario.figures;
            if has(f.wages, f.unlinked_wages, f.social_security_wages) {
                out.push(box3(
                    None,
                    f.social_security_wages,
                    "social_security_wages",
                    provenance,
                ));
            }
            if let Some(spouse) = f.spouse_social_security_wages {
                out.push(box3(
                    Some("spouse"),
                    Some(spouse),
                    "spouse_social_security_wages",
                    provenance,
                ));
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn scenario(text: &str) -> Scenario {
        serde_json::from_str(text).unwrap()
    }

    fn entity(id: &str, name: &str, kind: &str, cli: &str) -> Entity {
        serde_json::from_value(json!({
            "id": id, "name": name, "kind": kind, "source_cli": cli
        }))
        .unwrap()
    }

    /// The lines' `key` amounts summed, in cents.
    fn sum(lines: &[Value], key: &str) -> i64 {
        lines
            .iter()
            .map(|l| {
                l[key]["amount"]
                    .as_str()
                    .unwrap()
                    .replace('.', "")
                    .parse::<i64>()
                    .unwrap()
            })
            .sum()
    }

    #[test]
    fn a_pulled_line_names_its_employer_and_an_unlinked_one_does_not() {
        let s = scenario(
            r#"{ "schema": "estimate-scenario/v1", "filing_status": "single",
                 "wages": "81437.12", "federal_withholding_ytd": "6871.43",
                 "unlinked_wages": "11923.57", "unlinked_federal_withholding_ytd": "913.21" }"#,
        );
        let provenance = json!({
            "wages": { "kind": "pulled", "provider": "demo-payroll", "as_of": "2026-06-30" },
            "federal_withholding_ytd": { "kind": "pulled", "provider": "demo-payroll", "as_of": "2026-06-30" }
        });
        let entities = [
            entity("demo-bank", "Demo Bank (invented)", "bank", "demo-payroll"),
            entity(
                "demo-employer",
                "Demo Employer (invented)",
                "employer",
                "demo-payroll",
            ),
        ];
        let lines = wages_by_source(&s, &provenance, &entities);
        assert_eq!(lines.len(), 2);
        assert_eq!(lines[0]["id"], "wages.payroll");
        assert_eq!(lines[0]["employer"], "Demo Employer (invented)");
        assert_eq!(lines[0]["entity_id"], "demo-employer");
        assert_eq!(lines[0]["wages_trail"]["kind"], "pulled");
        assert_eq!(lines[1]["id"], "wages.unlinked");
        assert_eq!(lines[1]["employer"], Value::Null);
        assert_eq!(lines[1]["wages_trail"]["kind"], "none");
        assert_eq!(sum(&lines, "wages"), 9_336_069);
        assert_eq!(sum(&lines, "federal_withholding"), 778_464);
        assert_eq!(
            lines[0]["citation"][0]["url"],
            "https://www.irs.gov/forms-pubs/about-form-w-2"
        );
    }

    #[test]
    fn a_hand_entered_wage_names_no_employer() {
        let s = scenario(
            r#"{ "schema": "estimate-scenario/v1", "filing_status": "single",
                 "wages": "48211.09", "federal_withholding_ytd": "3917.66" }"#,
        );
        let entities = [entity(
            "demo-employer",
            "Demo Employer (invented)",
            "employer",
            "demo-payroll",
        )];
        let lines = wages_by_source(&s, &json!({}), &entities);
        assert_eq!(lines.len(), 1);
        assert_eq!(lines[0]["employer"], Value::Null);
        assert_eq!(lines[0]["wages_trail"]["kind"], "none");
    }

    #[test]
    fn a_split_only_scenario_has_each_spouses_lines() {
        let s = scenario(
            r#"{ "schema": "estimate-scenario/v1", "filing_status": "mfj",
                 "filing_split": {
                   "spouse_a": { "wages": "87313.41", "federal_withholding_ytd": "8807.19" },
                   "spouse_b": { "wages": "58719.83", "federal_withholding_ytd": "4931.77",
                                 "unlinked_wages": "2917.31" } } }"#,
        );
        let lines = wages_by_source(&s, &json!({}), &[]);
        let ids: Vec<&str> = lines.iter().map(|l| l["id"].as_str().unwrap()).collect();
        assert_eq!(
            ids,
            [
                "wages.spouse_a.payroll",
                "wages.spouse_b.payroll",
                "wages.spouse_b.unlinked"
            ]
        );
        assert_eq!(
            lines[2]["wages_path"],
            "filing_split.spouse_b.unlinked_wages"
        );
        assert_eq!(sum(&lines, "wages"), 14_895_055);
        assert_eq!(sum(&lines, "federal_withholding"), 1_373_896);
    }

    #[test]
    fn box_3_is_one_entry_per_earner_and_null_when_not_recorded() {
        let s = scenario(
            r#"{ "schema": "estimate-scenario/v1", "filing_status": "mfj",
                 "wages": "93127.44", "unlinked_wages": "4381.09",
                 "social_security_wages": "101893.17",
                 "spouse_social_security_wages": "38214.62" }"#,
        );
        let provenance = json!({
            "social_security_wages": { "kind": "pulled", "provider": "demo-payroll", "as_of": "2026-06-30" }
        });
        let earners = social_security_wages(&s, &provenance);
        assert_eq!(earners.len(), 2);
        assert_eq!(earners[0]["earner"], Value::Null);
        assert_eq!(earners[0]["social_security_wages"]["amount"], "101893.17");
        assert_eq!(earners[0]["recorded"], true);
        assert_eq!(earners[0]["trail"]["kind"], "pulled");
        assert_eq!(earners[1]["earner"], "spouse");
        assert_eq!(earners[1]["path"], "spouse_social_security_wages");
        assert_eq!(earners[1]["trail"]["kind"], "none");

        let unrecorded = scenario(
            r#"{ "schema": "estimate-scenario/v1", "filing_status": "single", "wages": "52731.86" }"#,
        );
        let earners = social_security_wages(&unrecorded, &json!({}));
        assert_eq!(earners.len(), 1);
        assert_eq!(earners[0]["social_security_wages"], Value::Null);
        assert_eq!(earners[0]["recorded"], false);
        assert_eq!(
            earners[0]["citation"][0]["text"],
            "Form W-2, boxes 3 and 7 (Social Security wages and tips); Schedule SE, line 8a"
        );
    }

    #[test]
    fn a_split_records_each_spouses_own_box_3() {
        let s = scenario(
            r#"{ "schema": "estimate-scenario/v1", "filing_status": "mfj",
                 "filing_split": {
                   "spouse_a": { "wages": "87313.41", "social_security_wages": "91802.36" },
                   "spouse_b": { "wages": "58719.83" } } }"#,
        );
        let earners = social_security_wages(&s, &json!({}));
        let got: Vec<(&str, &str)> = earners
            .iter()
            .map(|e| (e["earner"].as_str().unwrap(), e["path"].as_str().unwrap()))
            .collect();
        assert_eq!(
            got,
            [
                ("spouse_a", "filing_split.spouse_a.social_security_wages"),
                ("spouse_b", "filing_split.spouse_b.social_security_wages")
            ]
        );
        assert_eq!(earners[0]["social_security_wages"]["amount"], "91802.36");
        assert_eq!(earners[1]["social_security_wages"], Value::Null);
    }

    #[test]
    fn no_wages_is_no_lines() {
        let s = scenario(
            r#"{ "schema": "estimate-scenario/v1", "filing_status": "single", "interest": "251.37" }"#,
        );
        assert!(wages_by_source(&s, &json!({}), &[]).is_empty());
        assert!(social_security_wages(&s, &json!({})).is_empty());
    }
}
