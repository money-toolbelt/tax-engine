//! The browser's door to tax-core. Inputs and outputs cross as JSON strings,
//! the same DTOs the predecessor CLI printed with `--json`.
//!
//! The data root crosses as one JSON object of data-root-relative path to
//! file contents (`{"estimates/2026-scenario.json": "{…}", …}`): the files
//! the portal fetched from Drive. A value may be the file's text or the
//! parsed JSON itself. The map must be complete: a missing key or `null`
//! reads as a file that does not exist, so a file the portal could not
//! fetch fails the call rather than being left out (the README's tax-wasm
//! section lists what the readers read).

use tax_core::drive::{Backend, MemoryRoot};
use tax_core::store::Store;
use wasm_bindgen::prelude::*;

/// This build's version.
#[wasm_bindgen]
pub fn version() -> String {
    env!("CARGO_PKG_VERSION").to_string()
}

/// The tax years this build carries parameters for.
#[wasm_bindgen]
pub fn param_years() -> Vec<u16> {
    tax_core::params::YEARS.to_vec()
}

/// The parameter file for `year` as JSON, or an error naming the year.
#[wasm_bindgen]
pub fn params(year: u16) -> Result<String, JsError> {
    tax_core::params::raw(year)
        .map(str::to_string)
        .ok_or_else(|| JsError::new(&format!("no parameters for tax year {year}")))
}

/// The rules catalog (`params/rules.json`): every rule's plain-English
/// explanation and citations, for guidance shown before any figure exists.
#[wasm_bindgen]
pub fn rules() -> String {
    tax_core::estimate::rules::RULES_JSON.to_string()
}

/// The year's estimate (`tax-estimate/v1`), as `tax estimate --json --year
/// <tax_year> --as-of <as_of>` printed it, plus the fields tax-engine adds
/// (`realized.by_month`, `realized.breakdown`, `income.schedule_c_net`,
/// `business` and `form_4562`, see the README). `as_of`
/// is an ISO date; it is also the "today" the predecessor read from the
/// clock.
#[wasm_bindgen]
pub fn estimate(files_json: &str, tax_year: u16, as_of: &str) -> Result<String, JsError> {
    estimate_json(files_json, tax_year, as_of).map_err(|e| JsError::new(&e))
}

/// The filing-status comparison (`tax-filing-status/v1`): one joint return
/// against two separate ones, from the scenario's `filing_split`, as `tax
/// estimate --json --split` printed it.
#[wasm_bindgen]
pub fn filing_status_split(
    files_json: &str,
    tax_year: u16,
    as_of: &str,
) -> Result<String, JsError> {
    split_json(files_json, tax_year, as_of).map_err(|e| JsError::new(&e))
}

fn store_of(files_json: &str) -> Result<Store, String> {
    let root = MemoryRoot::from_json(files_json).map_err(|e| e.to_string())?;
    Ok(Store::new(Backend::new(root)))
}

/// [`estimate`] without the JavaScript error type, so it runs natively.
pub(crate) fn estimate_json(
    files_json: &str,
    tax_year: u16,
    as_of: &str,
) -> Result<String, String> {
    let store = store_of(files_json)?;
    let v = tax_core::commands::estimate::estimate(&store, tax_year, as_of)
        .map_err(|e| e.to_string())?;
    serde_json::to_string(&v).map_err(|e| e.to_string())
}

/// [`filing_status_split`] without the JavaScript error type.
pub(crate) fn split_json(files_json: &str, tax_year: u16, as_of: &str) -> Result<String, String> {
    let store = store_of(files_json)?;
    let v =
        tax_core::commands::estimate::split(&store, tax_year, as_of).map_err(|e| e.to_string())?;
    serde_json::to_string(&v).map_err(|e| e.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    const SCENARIO: &str = r#"{"estimates/2026-scenario.json": {"schema": "estimate-scenario/v1", "filing_status": "single", "wages": "50000"}}"#;

    #[test]
    fn estimate_takes_a_files_map() {
        let out: serde_json::Value =
            serde_json::from_str(&estimate_json(SCENARIO, 2026, "2026-06-30").unwrap()).unwrap();
        assert_eq!(out["schema"], "tax-estimate/v1");
        assert_eq!(out["scenario_path"], "estimates/2026-scenario.json");
    }

    /// The realized block carries the fields tax-engine adds to
    /// `tax-estimate/v1`: the figure by month and by book and symbol.
    #[test]
    fn the_estimate_carries_realized_by_month_and_breakdown() {
        const ROOT: &str = "../tax-core/tests/fixtures/households/capital-gains-trades/root";
        let files: serde_json::Map<String, serde_json::Value> = [
            "estimates/2026-scenario.json",
            "trades/2025/schw.json",
            "trades/2026/schw.json",
        ]
        .into_iter()
        .map(|rel| {
            let text = std::fs::read_to_string(format!("{ROOT}/{rel}")).unwrap();
            (rel.to_string(), serde_json::Value::String(text))
        })
        .collect();
        let files = serde_json::Value::Object(files).to_string();
        let out: serde_json::Value =
            serde_json::from_str(&estimate_json(&files, 2026, "2026-10-31").unwrap()).unwrap();
        let realized = &out["realized"];
        let months = realized["by_month"].as_array().unwrap();
        assert_eq!(months.len(), 12);
        assert_eq!(months[0]["month"], "2026-01");
        assert!(months[0]["short_term"].is_string(), "decimal strings");
        let book = &realized["breakdown"][0];
        assert_eq!(book["book"], "schw");
        assert!(book["symbols"][0]["short_term"]["proceeds"].is_string());
    }

    #[test]
    fn errors_name_the_problem() {
        let err = estimate_json("{}", 2026, "2026-06-30").unwrap_err();
        assert!(err.contains("2026-scenario.json"), "{err}");
        assert!(estimate_json(SCENARIO, 2026, "2026-02-30").is_err());
        assert!(estimate_json("[]", 2026, "2026-06-30").is_err());
    }

    #[test]
    fn the_split_compares_the_returns_or_names_the_missing_split() {
        const SPLIT: &str = r#"{"estimates/2026-scenario.json": {"schema": "estimate-scenario/v1", "filing_status": "mfj", "wages": "90000",
            "filing_split": {"spouse_a": {"wages": "60000"}, "spouse_b": {"wages": "30000"}}}}"#;
        let out: serde_json::Value =
            serde_json::from_str(&split_json(SPLIT, 2026, "2026-06-30").unwrap()).unwrap();
        assert_eq!(out["schema"], "tax-filing-status/v1");
        assert!(out["mfj"].is_object() && out["mfs"].is_object(), "{out}");
        let err = split_json(SCENARIO, 2026, "2026-06-30").unwrap_err();
        assert!(err.contains("filing_split"), "{err}");
    }
}
