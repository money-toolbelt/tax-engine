//! The browser's door to tax-core. Inputs and outputs cross as JSON strings,
//! the same DTOs the collector prints with `--json`.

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
