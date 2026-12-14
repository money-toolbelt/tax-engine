//! The estimate's **rental projection** — the command half of
//! [`crate::estimate::rental_projection`]: read, call, render.
//!
//! The stored Schedule E worksheet is the year-to-date actuals `tax pull`
//! assembled (complete or refused); it is never rewritten here. At estimate
//! time this module reads what the projection needs — the year's stored
//! rental ledgers, by replaying the fill over them (`schedule_e_fill::replay`
//! — the same routing, cross-checks and refusals as the pull), the loan
//! summary, the prior year's loan capture and worksheets, the facts that
//! stop a property, the MA window — hands them to the pure
//! [`land`], and renders what it returns. Every estimate surface that reads
//! the year's liability (`tax estimate` in each mode, `tax next`, `tax
//! withholding`, `tax optimize`, `tax holdings`) runs on the projected copy,
//! so the federal figures, the § 469 carryforward, the MA layer and
//! `--sale-compare` all see one worksheet. `--no-rental-projection` runs them
//! on the actuals.

use crate::error::CliError;
use serde_json::{json, Value};

use super::estimate_scenario::{self, EstimateScenario};
/// The rental capture CLIs the predecessor's Schedule E fill joins: the
/// property manager's owner statements and the mortgage servicer's loan.
const OWNER_CLI: &str = "rpmfl";
const LOAN_CLI: &str = "pmac";
use crate::estimate::amortization::Ymd;
use crate::estimate::rental_projection::{horizon, Horizon};
use crate::estimate::scenario::Scenario;
use crate::rental;
use crate::store::Store;

/// The report status for a year whose stored rental ledgers the predecessor
/// would have projected from (see [`read`]).
pub(crate) const NOT_PORTED: &str = "not_ported";

/// The flag that turns the projection off, named in every report.
pub(crate) const OFF_FLAG: &str = "--no-rental-projection";

/// The scenario the estimate runs on — the stored one plus the projection —
/// the `rental_projection` report block, the additions themselves (so a
/// surface that rebuilds the year's figures from the raw file adds the same
/// projection to them), and what each projected `income.rental[i]` row of
/// the estimate DTO gains ([`patch_rental_rows`]).
pub(crate) struct Projected {
    pub scenario: Scenario,
    pub report: Value,
    pub rental_patch: Vec<(usize, Value)>,
}

/// Load the year's scenario (`commands::estimate_scenario`: the stored file
/// with its withholding plan checked) and project it ([`project_scenario`]).
/// The loaded scenario comes back beside the projection, for its raw file,
/// path and plan report.
pub(crate) fn load(
    store: &Store,
    year: u16,
    as_of: &str,
    enabled: bool,
) -> Result<(Projected, EstimateScenario), CliError> {
    let base = estimate_scenario::load(store, year)?;
    let projected = project_scenario(store, year, as_of, &base.scenario, enabled);
    Ok((projected, base))
}

/// The projected copy of `scenario` and its report. Never fails the
/// estimate: a projection input that cannot be read leaves the worksheet at
/// its actuals and says why (`status: unreadable`).
pub(crate) fn project_scenario(
    store: &Store,
    year: u16,
    as_of: &str,
    scenario: &Scenario,
    enabled: bool,
) -> Projected {
    let unchanged = |report: Value| Projected {
        scenario: scenario.clone(),
        report,
        rental_patch: Vec::new(),
    };
    if !has_worksheet(scenario) {
        return unchanged(status_only("no_worksheet", vec![]));
    }
    if !enabled {
        return unchanged(status_only(
            "off",
            vec![format!(
                "{OFF_FLAG}: the estimate runs on the stored worksheet — the year-to-date actuals"
            )],
        ));
    }
    if let Err(report) = horizon_of(year, as_of, scenario) {
        return unchanged(report);
    }
    match read(store, year) {
        Ok(Read::NoLedgers(report)) => unchanged(report),
        Err(e) => {
            let note = format!(
                "the projection's inputs could not be read ({e}) — the estimate runs on the \
                 year-to-date worksheet"
            );
            unchanged(status_only("unreadable", vec![note]))
        }
    }
}

fn status_only(status: &str, notes: Vec<String>) -> Value {
    json!({
        "status": status,
        "through": null,
        "end": null,
        "captured": {},
        "properties": [],
        "ma": null,
        "notes": notes,
        "disable": OFF_FLAG,
    })
}

fn has_worksheet(s: &Scenario) -> bool {
    !s.figures.schedule_e.is_empty()
        || s.filing_split
            .as_ref()
            .is_some_and(|f| !f.spouse_a.schedule_e.is_empty() || !f.spouse_b.schedule_e.is_empty())
}

fn ymd(raw: Option<&str>) -> Option<Ymd> {
    raw.and_then(|d| d.get(..10))
        .and_then(|d| Ymd::parse(d).ok())
}

/// The year's horizon, or the report of why nothing is projected.
fn horizon_of(year: u16, as_of: &str, scenario: &Scenario) -> Result<Horizon, Value> {
    let figures = scenario.effective_figures();
    let as_of = Ymd::parse(as_of)
        .map_err(|e| status_only("unreadable", vec![format!("the estimate's date: {e}")]))?;
    let close = figures
        .rental_sale
        .as_ref()
        .and_then(|s| ymd(s.close_date.as_deref()));
    horizon(year, as_of, figures.rental_disposed, close)
        .map_err(|skip| status_only(skip.as_str(), vec![skip.note(year)]))
}

// ------------------------------------------------------------- reading

enum Read {
    /// The stored ledgers do not assemble a whole year: the report.
    NoLedgers(Value),
}

/// Read the projection's inputs: the stored ledgers replayed through the
/// fill, the loan summary, the prior year's loan ledger and worksheets, the
/// stop facts and the MA window. A prior-year or facts read that fails is a
/// note, not a failure: the projection runs without it, and the run says so
/// ([`Projected::failed_reads`]).
fn read(store: &Store, year: u16) -> Result<Read, CliError> {
    let stored = rental::read_captures(store, year)?;
    let captured = |cli: &str| {
        rental::stored_for(&stored, cli)
            .and_then(rental::as_of)
            .map(str::to_string)
    };
    let (owner_as_of, loan_as_of) = (captured(OWNER_CLI), captured(LOAN_CLI));
    let no_ledgers = |why: String| {
        let mut r = status_only(
            "no_ledgers",
            vec![format!(
                "{why} — the worksheet is taken as entered (a hand-entered worksheet, or one \
                 no pull has filled this year)"
            )],
        );
        r["captured"] = json!({ OWNER_CLI: owner_as_of, LOAN_CLI: loan_as_of });
        Read::NoLedgers(r)
    };
    let replay_as_of = [&owner_as_of, &loan_as_of]
        .into_iter()
        .flatten()
        .filter(|d| d.starts_with(&format!("{year}-")))
        .max()
        .cloned();
    let Some(replay_as_of) = replay_as_of else {
        return Ok(no_ledgers(format!(
            "no {year} rental capture is stored (`rental/{year}/`)"
        )));
    };
    // The predecessor replayed `tax pull`'s Schedule E fill over the stored
    // ledgers here, and projected the rest of the year from them. That fill
    // is not ported to tax-core yet: say so, and run on the worksheet as
    // stored, rather than guess at what the replay would have added.
    let _ = replay_as_of;
    let mut r = status_only(
        NOT_PORTED,
        vec![format!(
            "the {year} rental ledgers are stored, but projecting the rest of the year from              them is not ported to tax-engine yet — the worksheet is taken as entered"
        )],
    );
    r["captured"] = json!({ OWNER_CLI: owner_as_of, LOAN_CLI: loan_as_of });
    Ok(Read::NoLedgers(r))
}

// ------------------------------------------------------------- rendering

/// Fold each projected worksheet's actuals into the estimate DTO's
/// `income.rental[]` rows (`actual_lines`, `actual_net`,
/// `projected_lines`).
pub(crate) fn patch_rental_rows(payload: &mut Value, patches: &[(usize, Value)]) {
    for (i, patch) in patches {
        let Some(row) = payload
            .pointer_mut(&format!("/income/rental/{i}"))
            .and_then(Value::as_object_mut)
        else {
            continue;
        };
        for (k, v) in patch.as_object().into_iter().flatten() {
            row.insert(k.clone(), v.clone());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_patch_folds_into_the_rental_rows() {
        let mut payload = json!({ "income": { "rental": [ { "net": "1.00" } ] } });
        patch_rental_rows(
            &mut payload,
            &[(0, json!({ "actual_net": "0.50" })), (3, json!({}))],
        );
        assert_eq!(payload["income"]["rental"][0]["actual_net"], "0.50");
        assert_eq!(payload["income"]["rental"][0]["net"], "1.00");
    }
}
