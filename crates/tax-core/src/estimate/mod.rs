//! `tax estimate` — the projection engine.
//!
//! Three pieces, deliberately separated so the arithmetic can be tested
//! without a filesystem, a clock, or a config file:
//!
//! - [`params`] — public IRS numbers for a tax year, committed under
//!   `params/`, every value carrying a citation and a confidence flag.
//! - [`scenario`] — the personal numbers, schema `estimate-scenario/v1`, read
//!   from the data root through the store backend. Never in this repo.
//! - [`engine`] — pure functions from (params, scenario) to an [`Estimate`].

pub mod account_tax;
pub mod after_tax;
pub mod amortization;
pub mod amount;
pub mod amt;
pub mod annualized;
pub mod bunching;
pub mod closing;
pub mod credits;
pub mod depreciation;
pub mod engine;
pub mod foreign_tax;
pub mod form_4797;
pub mod form_8606;
pub mod fund_catalog;
pub mod holdings;
pub mod investment_income;
pub mod next_dollar;
pub mod optimize;
pub mod ownership;
pub mod params;
pub mod private_activity;
pub mod pub15t;
pub mod realized;
pub mod rental_projection;
pub mod retirement;
pub mod return_of_capital;
pub mod savings;
pub mod scenario;
pub mod schedule_e;
pub mod spending;
pub mod split;
pub mod state_character;
pub mod state_ma;
pub mod withholding;

pub use engine::{compute, compute_as, Cheaper, Estimate};
pub use split::SplitAnalysis;

use serde::{Deserialize, Serialize};

/// Federal filing status. The four the engine has parameters for; QSS
/// (qualifying surviving spouse) uses the MFJ tables and can be added when a
/// scenario needs it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum FilingStatus {
    /// Married filing jointly (and qualifying surviving spouse).
    Mfj,
    /// Married filing separately.
    Mfs,
    Single,
    /// Head of household.
    Hoh,
}

impl FilingStatus {
    pub fn as_str(self) -> &'static str {
        match self {
            FilingStatus::Mfj => "mfj",
            FilingStatus::Mfs => "mfs",
            FilingStatus::Single => "single",
            FilingStatus::Hoh => "hoh",
        }
    }

    /// The status as the scenario spells it (`mfj`), by the same serde
    /// mapping the scenario parser uses — there is no second table.
    pub fn parse(raw: &str) -> Result<FilingStatus, String> {
        serde_json::from_value(serde_json::Value::String(raw.to_string()))
            .map_err(|_| format!("`{raw}` is not a filing status (mfj, mfs, single, hoh)"))
    }

    pub fn label(self) -> &'static str {
        match self {
            FilingStatus::Mfj => "married filing jointly",
            FilingStatus::Mfs => "married filing separately",
            FilingStatus::Single => "single",
            FilingStatus::Hoh => "head of household",
        }
    }
}

/// The Form W-4 Step 1(c) box. Married filing separately checks `Single`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum W4Status {
    Single,
    Mfj,
    Hoh,
}

impl W4Status {
    /// Parse a W-4 status from a payroll provider's label or the CLI's own
    /// vocabulary. Loose on case and separators; the pre-2020 "Married, but
    /// withhold at higher Single rate" is single. Unrecognized text is
    /// `None`: the caller asks for `--w4` rather than guessing.
    pub fn parse(raw: &str) -> Option<W4Status> {
        let n: String = raw
            .chars()
            .filter(char::is_ascii_alphanumeric)
            .collect::<String>()
            .to_ascii_lowercase();
        if n.is_empty() {
            return None;
        }
        if n == "hoh" || n.contains("head") {
            return Some(W4Status::Hoh);
        }
        if n == "mfs" || n.contains("single") || n.contains("separate") {
            return Some(W4Status::Single);
        }
        if n == "mfj"
            || n.contains("joint")
            || n.contains("married")
            || n.contains("survivingspouse")
            || n.contains("widow")
        {
            return Some(W4Status::Mfj);
        }
        None
    }

    /// The W-4 box that matches a return's filing status.
    pub fn for_return(status: FilingStatus) -> W4Status {
        match status {
            FilingStatus::Mfj => W4Status::Mfj,
            FilingStatus::Mfs | FilingStatus::Single => W4Status::Single,
            FilingStatus::Hoh => W4Status::Hoh,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            W4Status::Single => "single",
            W4Status::Mfj => "mfj",
            W4Status::Hoh => "hoh",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            W4Status::Single => "Single or Married filing separately",
            W4Status::Mfj => "Married filing jointly",
            W4Status::Hoh => "Head of household",
        }
    }
}

#[cfg(test)]
mod status_tests {
    use super::*;

    #[test]
    fn deserializes_from_the_scenario_vocabulary() {
        let s: FilingStatus = serde_json::from_str("\"mfj\"").unwrap();
        assert_eq!(s, FilingStatus::Mfj);
        assert_eq!(s.as_str(), "mfj");
        // An unknown status must fail loudly and list the alternatives.
        let err = serde_json::from_str::<FilingStatus>("\"married\"").unwrap_err();
        assert!(err.to_string().contains("mfj"), "{err}");
    }
}
