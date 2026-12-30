//! The **rules catalog** — plain-English guidance for the rules the engine
//! applies, each with its citation, committed as data in
//! `params/rules.json` and embedded in the binary.
//!
//! The engine names the rule behind each treatment it decides (a cost's
//! line, a start-up cost's amortization) by id; the estimate carries
//! each business's rules in its `business[].rules`, with the figure each
//! produced, so a surface (the desktop app, the phone portal) can show the
//! explanation as a tooltip and link the citation without restating tax
//! law of its own. A rule id the engine names that the catalog lacks fails
//! a test, not a run.

use std::sync::OnceLock;

use serde::{Deserialize, Serialize};

/// The catalog as committed, for a caller that ships it whole.
pub const RULES_JSON: &str = include_str!("../../params/rules.json");

/// One rule's guidance.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Rule {
    /// Stable id (`sec195.startup`) — what the estimate names.
    pub id: String,
    /// The area of the return it belongs to (`business`).
    pub topic: String,
    pub title: String,
    /// A short plain-English explanation.
    pub explanation: String,
    /// The authority, one entry per source: statute, regulation, IRS
    /// guidance, case.
    pub citation: Vec<Citation>,
    /// The params block holding the rule's yearly figures, when it has any.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub params: Option<String>,
}

/// One source behind a rule, with where to read it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Citation {
    /// `IRC § 195(b)(1)`, `Treas. Reg. § 1.195-1`, `Notice 2026-11`.
    pub text: String,
    /// The source on law.cornell.edu or irs.gov; absent for a case.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub url: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct Catalog {
    #[allow(dead_code)]
    note: String,
    rules: Vec<Rule>,
}

/// Every rule, in catalog order.
pub fn all() -> &'static [Rule] {
    static RULES: OnceLock<Vec<Rule>> = OnceLock::new();
    RULES.get_or_init(|| {
        serde_json::from_str::<Catalog>(RULES_JSON)
            .expect("params/rules.json parses (checked by a test)")
            .rules
    })
}

/// The rule with this id.
pub fn get(id: &str) -> Option<&'static Rule> {
    all().iter().find(|r| r.id == id)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeSet;

    #[test]
    fn the_catalog_parses_with_unique_ids_and_every_field_filled() {
        let mut seen = BTreeSet::new();
        for r in all() {
            assert!(seen.insert(r.id.as_str()), "duplicate rule id {}", r.id);
            for (field, value) in [
                ("topic", &r.topic),
                ("title", &r.title),
                ("explanation", &r.explanation),
            ] {
                assert!(!value.trim().is_empty(), "{}: empty {field}", r.id);
            }
            assert!(!r.citation.is_empty(), "{}: no citation", r.id);
            for c in &r.citation {
                assert!(!c.text.trim().is_empty(), "{}: empty citation", r.id);
                if let Some(url) = &c.url {
                    assert!(
                        url.starts_with("https://www.irs.gov/")
                            || url.starts_with("https://www.law.cornell.edu/"),
                        "{}: url {url} is not a primary source",
                        r.id
                    );
                }
            }
            assert!(
                r.citation.iter().any(|c| c.url.is_some()),
                "{}: no citation links anywhere",
                r.id
            );
        }
    }

    #[test]
    fn a_rule_naming_params_names_a_real_block() {
        let ty2026: serde_json::Value =
            serde_json::from_str(include_str!("../../params/ty2026.json")).unwrap();
        for r in all() {
            if let Some(block) = &r.params {
                assert!(
                    ty2026.get(block).is_some(),
                    "{}: params block {block} missing",
                    r.id
                );
            }
        }
    }
}
