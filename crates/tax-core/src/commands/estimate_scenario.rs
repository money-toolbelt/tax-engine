//! The scenario every estimate surface computes on: the year's stored file,
//! its withholding plan checked against the paystub the year-to-date
//! withholding came from (`commands::plan_source`). One loader, so no
//! surface that computes the year's tax — `tax estimate` in each mode, `tax
//! withholding`, `tax forms`, `tax next`, `tax optimize`, `tax holdings` —
//! can run on the plan as written while another runs on the checked one.
//! The rental projection (`commands::rental_projection`) projects this
//! scenario further; `tax forms` reads it as is.

use crate::error::CliError;
use serde_json::Value;

use super::plan_source::{self, PlanSource};
use crate::estimate::scenario::{scenario_rel, Scenario};
use crate::facts::FACTS_FILE;
use crate::projections::{self, Projections};
use crate::store::{Store, ENTITIES_FILE};

/// The checked scenario, the raw file it was read from (the provenance
/// readers' input — it keeps the plan as written), the path shown for it,
/// and the plan check's report.
pub(crate) struct EstimateScenario {
    pub scenario: Scenario,
    pub raw: Value,
    pub shown: String,
    pub plan_source: PlanSource,
    /// The figures `tax pull` projected from the last check of the year before,
    /// as far as they still describe `raw` (`crate::projections`).
    pub projections: Projections,
}

/// Read the year's scenario, the registry and the facts in one batch, for a
/// read-only run that loads all three whatever the store holds (`tax
/// estimate` and `tax next`, whose facts view reads the registry too): the
/// readers that load them one at a time later cost no more calls
/// (`Backend::prefetch`). A file the run would not read is not named, since
/// an absent one is asked for again on every run, cache or not.
pub(crate) fn prefetch(store: &Store, year: u16) {
    store.backend().prefetch(&[
        scenario_rel(year),
        ENTITIES_FILE.to_string(),
        FACTS_FILE.to_string(),
    ]);
}

/// Load the year's scenario and check its withholding plan. The file is
/// parsed by `Scenario::load_with_raw`, whose shape error names the line
/// and column; [`from_raw`] takes it from there.
pub(crate) fn load(store: &Store, year: u16) -> Result<EstimateScenario, CliError> {
    let (scenario, raw, shown) = Scenario::load_with_raw(store, year)?;
    Ok(checked(store, year, scenario, raw, shown))
}

/// The one constructor: check the parsed scenario's plan.
fn checked(
    store: &Store,
    year: u16,
    mut scenario: Scenario,
    raw: Value,
    shown: String,
) -> EstimateScenario {
    let plan_source = plan_source::reconcile(store, year, &mut scenario, &raw);
    let projections = projections::load(store, year, &raw);
    EstimateScenario {
        scenario,
        raw,
        shown,
        plan_source,
        projections,
    }
}
