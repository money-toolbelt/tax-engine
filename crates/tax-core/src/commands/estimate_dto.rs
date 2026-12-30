//! The core `tax-estimate/v1` DTO: the engine's [`Estimate`] as JSON, with
//! the rental projection, the plan check's report, the Massachusetts layer
//! and the figure trails beside it ([`core_payload`]). `tax estimate`
//! prints it with its side analyses added; the predecessor's snapshot
//! recorder, which is not ported, recorded it as is. Its own module so the
//! estimate command and a recorder can both build on it without depending
//! on each other.

use serde_json::{json, Value};

use crate::estimate::amount::{percent, Amount, Rate};
use crate::estimate::annualized::{Annualized, Penalty};
use crate::estimate::business::EntityForm;
use crate::estimate::credits::{DependentCare, Education};
use crate::estimate::depreciation::{percent_label, WorksheetDepreciation};
use crate::estimate::engine::{Actc, Installment, PlannedWithholding, SaleOutcome};
use crate::estimate::equipment::AssetYear;
use crate::estimate::equipment::Equipment;
use crate::estimate::form_4797::Section1231;
use crate::estimate::qbi::{QbiBusiness, QbiDeduction};
use crate::estimate::rules::{self, Rule};
use crate::estimate::scenario::{Scenario, ScheduleEProperty};
use crate::estimate::schedule_c::{
    BusinessResult, CostTreatment, ScheduleC, StartupCosts, Treatment,
};
use crate::estimate::schedule_se::ScheduleSe;
use crate::estimate::state_ma::MaEstimate;
use crate::estimate::Estimate;
use crate::provenance;

/// One rental worksheet as DTO: every line's ledger/hand figure under
/// `lines`, the owner-paid adders under `owner_paid` (only the non-zero
/// ones; `null` when the block is unused, so it reads as absent rather than
/// a wall of zeros), and the property's net — which is rents − (lines +
/// owner_paid), the engine's own arithmetic, restated here so a surface can
/// show "repairs 100.00 + 25.00 owner-paid" without re-deriving the sum.
/// `depreciation` is the schedule computed from the worksheet's recorded
/// assets (`null` when it records none).
pub(super) fn rental_value(
    w: &ScheduleEProperty,
    computed: Option<&WorksheetDepreciation>,
) -> Value {
    let lines: serde_json::Map<String, Value> = w
        .lines()
        .iter()
        .map(|(k, v)| (k.to_string(), json!(v.money())))
        .collect();
    let owner_paid = if w.owner_paid.is_empty() {
        Value::Null
    } else {
        w.owner_paid
            .lines()
            .iter()
            .filter(|(_, v)| !v.is_zero())
            .map(|(k, v)| (k.to_string(), json!(v.money())))
            .collect::<serde_json::Map<String, Value>>()
            .into()
    };
    json!({
        "property": w.property,
        "lines": lines,
        "owner_paid": owner_paid,
        "expenses": w.expenses().money(),
        "net": w.net().money(),
        "depreciation": computed.map(depreciation_value),
    })
}

/// A worksheet's computed depreciation schedule as DTO: whether the line
/// took the computed figure or a hand override, the totals, and each asset's
/// Table A-6 row.
fn depreciation_value(c: &WorksheetDepreciation) -> Value {
    json!({
        "source": if c.hand.is_some() { "override" } else { "computed" },
        "computed_full_year": c.full_year.money(),
        "computed_allowed": c.allowed.money(),
        "accumulated": c.accumulated.money(),
        "override": c.hand.map(|h| h.money()),
        "assets": c.assets.iter().map(|a| json!({
            "label": a.label,
            "recovery": a.recovery.as_str(),
            "placed_in_service": a.placed_in_service,
            "depreciable_basis": a.depreciable_basis.money(),
            "recovery_year": a.recovery_year.max(0),
            "percent": percent_label(a.percent_milli),
            "full_year": a.full_year.money(),
            "allowed": a.allowed.money(),
            "accumulated": a.accumulated.money(),
        })).collect::<Vec<Value>>(),
    })
}

/// What the core estimate is assembled from: the engine's estimate and MA
/// layer, and the scenario run it came from.
pub(super) struct Core<'a> {
    pub estimate: &'a Estimate,
    pub ma: Option<&'a MaEstimate>,
    pub year: u16,
    pub scenario_path: &'a str,
    pub rental_patch: &'a [(usize, Value)],
    pub rental_projection: Value,
    pub plan_source: &'a super::plan_source::PlanSource,
    /// The checked, projected scenario the estimate ran on.
    pub scenario: &'a Scenario,
    /// The stored file it was read from — the provenance readers' input.
    pub raw: &'a Value,
    /// Its projected figures (`crate::projections`), which their trails name.
    pub projections: &'a crate::projections::Projections,
}

/// The core `tax-estimate/v1` body: the estimate with the rental
/// projection beside its worksheets, where the withholding plan's numbers
/// came from, the Massachusetts layer, and the figure trails. A snapshot
/// records exactly this; `tax estimate` adds its side analyses to it.
pub(super) fn core_payload(c: &Core) -> Value {
    let mut payload = dto(c.estimate, c.year, c.scenario_path);
    // What the rental projection added, beside the worksheets it added to:
    // each `income.rental[]` row gains its year-to-date lines and net.
    super::rental_projection::patch_rental_rows(&mut payload, c.rental_patch);
    payload["rental_projection"] = c.rental_projection.clone();
    // Where each number of the withholding plan came from — the paystub the
    // YTD was pulled from, or the scenario as written (`plan_source`).
    payload["payments"]["withholding_plan_source"] = c.plan_source.report().clone();
    // Massachusetts part-year layer (Form 1-NR/PY): present only when the
    // scenario carries an `ma` block. Deliberately separate from the federal
    // totals — MA has its own balance, and the safe-harbor math is
    // federal-only. All judgement lives in `estimate::state_ma`.
    if let Some(m) = c.ma {
        payload["ma"] = json!({
            "resident_days": m.resident_days,
            "days_in_year": m.days_in_year,
            "flat_income": m.flat_income.money(),
            "short_term_gains": m.short_term.money(),
            // MA's capital loss ordering (M.G.L. c. 62 § 2(c)(2), (4)):
            // the nets, what each loss reduced, and the carryforwards.
            "capital_losses": {
                "short_term_net": m.capital.short_term_net.money(),
                "long_term_net": m.capital.long_term_net.money(),
                "short_term_carried_in": m.capital.short_term_carried_in.money(),
                "long_term_carried_in": m.capital.long_term_carried_in.money(),
                "short_term_against_interest_dividends":
                    m.capital.short_term_against_interest.money(),
                "short_term_against_long_term": m.capital.short_term_against_long_term.money(),
                "long_term_against_short_term": m.capital.long_term_against_short_term.money(),
                "long_term_against_interest_dividends":
                    m.capital.long_term_against_interest.money(),
                "offset_limit": m.capital.offset_limit.money(),
                "short_term_carryforward_to_next_year":
                    m.capital.short_term_carryforward_to_next_year.money(),
                "long_term_carryforward_to_next_year":
                    m.capital.long_term_carryforward_to_next_year.money(),
            },
            "exemptions": m.exemptions.money(),
            "flat_taxable": m.flat_taxable.money(),
            "flat_tax": m.flat_tax.money(),
            "short_term_tax": m.short_term_tax.money(),
            "surtax": m.surtax.money(),
            "total_tax": m.total_tax.money(),
            // Line 42a (the scenario's `ma.withholding`, the same name and
            // meaning) and line 42b (`ma.withholding_1099`). Their total is
            // output only: no scenario figure is named `withholding_total`.
            "withholding": m.withholding.money(),
            "withholding_1099": m.withholding_1099.money(),
            "withholding_total": m.withholding_total.money(),
            "balance": {
                "amount": m.balance.abs().money(),
                "kind": if m.balance.is_negative() { "refund" } else { "due" },
            },
        });
    }
    if let Some(note) = &c.scenario.note {
        payload["scenario_note"] = Value::String(note.clone());
    }
    // Provenance of the pulled figures (which provider, what date), so the UI can
    // show how stale the estimate's inputs are.
    if let Some(pulled) = &c.scenario.pulled {
        if let Ok(v) = serde_json::to_value(pulled) {
            payload["pulled"] = v;
        }
    }
    // The hand ledger beside it, verbatim (typed, like `pulled`).
    if let Some(sources) = &c.scenario.sources {
        if let Ok(v) = serde_json::to_value(sources) {
            payload["sources"] = v;
        }
    }
    // And the trail of EVERY input figure, by path: `sourced` (the hand
    // ledger), `pulled` (a machine stamp) or `none` — read from the raw
    // scenario in this command layer, never by the engine (`provenance`).
    payload["provenance"] = Value::Object(provenance::provenance_map(c.raw, c.projections));
    payload
}

pub(super) fn dto(e: &Estimate, year: u16, scenario_path: &str) -> Value {
    let c = &e.capital;
    let p = &e.passive;
    let it = &e.deduction.itemized;
    let sh = &e.safe_harbor;
    // 1040 line 4a (null when every distribution is fully taxable with no
    // Form 8606, or there is none) and line 4b.
    let ira_4a = e.ira_distributions().map(|a| a.money());
    let ira_4b = e.ira_taxable().money();
    // Form 8606 per spouse (`taxpayer`, `spouse`), null without IRA basis,
    // conversions or distributions.
    let ira_8606 = (!e.ira_8606.is_empty()).then(|| {
        e.ira_8606
            .iter()
            .map(|f| (f.owner.as_str().to_string(), f.json()))
            .collect::<serde_json::Map<String, Value>>()
    });

    // The object below is at `json!`'s recursion limit; later blocks are
    // set on it afterwards.
    let mut dto = json!({
        "tax_year": year,
        "as_of": e.as_of,
        "filing_status": e.filing_status.as_str(),
        "filing_status_label": e.filing_status.label(),
        "scenario_path": scenario_path,
        "income": {
            "wages": e.wages.money(),
            // Form 2441 line 26 → 1040 line 1e: benefits over what is
            // excludable, in gross income beside the box-1 wages.
            "taxable_dependent_care_benefits": e.taxable_care_benefits().money(),
            // 1040 line 1z: box-1 wages plus line 1e.
            "total_wages": e.total_wages.money(),
            "interest": e.interest.money(),
            // 1040 line 2a: reported, in no taxable figure.
            "tax_exempt_interest": e.tax_exempt_interest.money(),
            "ordinary_dividends": e.ordinary_dividends.money(),
            "qualified_dividends": e.qualified_dividends.money(),
            "schedule_e_net": e.schedule_e_net.money(),
            "rental": e
                .schedule_e
                .iter()
                .enumerate()
                .map(|(i, w)| rental_value(w, e.depreciation.worksheet(i)))
                .collect::<Vec<Value>>(),
            "capital": {
                "short_term_gains": c.short_term_gains.money(),
                "long_term_gains": c.long_term_gains.money(),
                // Schedule D line 13, inside `long_term_net`.
                "capital_gain_distributions": c.capital_gain_distributions.money(),
                "carryforward_applied": c.carryforward_applied.money(),
                "short_term_carryforward_applied": c.short_term_carryforward_applied.money(),
                "long_term_carryforward_applied": c.long_term_carryforward_applied.money(),
                "short_term_net": c.short_term_net.money(),
                "long_term_net": c.long_term_net.money(),
                "net_total": c.net_total.money(),
                "ordinary_component": c.ordinary_component.money(),
                "preferential_component": c.preferential_component.money(),
                "loss_cap": c.loss_cap.money(),
                "deductible_loss": c.deductible_loss.money(),
                "carryforward_to_next_year": c.carryforward_to_next_year.money(),
                "short_term_carryforward_to_next_year": c
                    .short_term_carryforward_to_next_year
                    .money(),
                "long_term_carryforward_to_next_year": c
                    .long_term_carryforward_to_next_year
                    .money(),
            },
            "passive": {
                "rental_net": p.rental_net.money(),
                "prior_suspended": p.prior_suspended.money(),
                "special_allowance": p.special_allowance.money(),
                "allowance_magi": p.allowance_magi.money(),
                "allowed": p.allowed.money(),
                "suspended_carryforward": p.suspended_carryforward.money(),
                "non_passive": p.non_passive,
                "disposed": p.disposed,
                "released": p.released.money(),
                "sale": e.rental_sale.as_ref().map(sale_outcome),
            },
            "section_1231_loss": e.section_1231_loss.money(),
            "section_1231": section_1231(&e.section_1231),
            "ira_distributions": ira_4a,
            "ira_taxable": ira_4b,
            "gross": e.gross_income.money(),
            "agi": e.agi.money(),
        },
        "adjustments": {
            "hsa": e.adjustments.hsa.json(),
            "ira": e.adjustments.ira.as_ref().map(|i| i.json()),
            "student_loan_interest": {
                "paid": e.adjustments.student_loan_interest.paid.money(),
                "capped": e.adjustments.student_loan_interest.capped.money(),
                "magi": e.adjustments.student_loan_interest.magi.money(),
                "phaseout_start": e.adjustments.student_loan_interest.phaseout_start.money(),
                "phaseout_end": e.adjustments.student_loan_interest.phaseout_end.money(),
                "deductible": e.adjustments.student_loan_interest.deductible.money(),
                "barred_mfs": e.adjustments.student_loan_interest.barred_mfs,
            },
            "total": e.adjustments.total.money(),
            "self_employment_tax": e.adjustments.self_employment_tax.money(),
        },
        "deduction": {
            "standard": e.deduction.standard.money(),
            "itemized": {
                "medical_paid": it.medical_paid.money(),
                "medical_floor": it.medical_floor.money(),
                "medical_deductible": it.medical_deductible.money(),
                "salt_paid": it.salt_paid.money(),
                "salt_cap": it.salt_cap.money(),
                "salt_deductible": it.salt_deductible.money(),
                "mortgage_interest": it.mortgage_interest.money(),
                "charitable_paid": it.charitable_paid.money(),
                "charitable_floor": it.charitable_floor.money(),
                "charitable_deductible": it.charitable_deductible.money(),
                "total": it.total.money(),
            },
            "chosen": e.deduction.chosen.as_str(),
            "amount": e.deduction.amount.money(),
        },
        "taxable_income": {
            "total": e.tax.taxable_income.money(),
            "ordinary": e.tax.ordinary_income.money(),
            "preferential": e.tax.preferential_income.money(),
        },
        "tax": {
            "ordinary": e.tax.ordinary_tax.money(),
            "ordinary_bands": ordinary_bands(e),
            "marginal_ordinary_rate": e.tax.marginal_ordinary_rate.map(|r| json!(percent(r))).unwrap_or(Value::Null),
            "marginal_ordinary_rate_decimal": e.tax.marginal_ordinary_rate.map(|r| json!(r.to_string())).unwrap_or(Value::Null),
            "unrecaptured_1250": e.tax.unrecaptured_1250.money(),
            "unrecaptured_1250_at_ordinary": e.tax.unrecaptured_1250_at_ordinary.money(),
            "unrecaptured_1250_at_25": e.tax.unrecaptured_1250_at_25.money(),
            "unrecaptured_1250_tax": e.tax.unrecaptured_1250_tax.money(),
            "preferential": e.tax.preferential_tax.money(),
            "preferential_bands": e.tax.preferential_bands.iter().map(|b| json!({
                "rate": percent(b.rate),
                "rate_decimal": b.rate.to_string(),
                "income": b.income.money(),
                "tax": b.tax.money(),
            })).collect::<Vec<_>>(),
            "stacked": e.tax.stacked_tax.money(),
            "all_ordinary": e.tax.all_ordinary_tax.money(),
            "worksheet_cap_applied": e.tax.worksheet_cap_applied,
            "before_credits": e.tax.before_credits.money(),
        },
        "amt": {
            "amti": e.amt.amti.money(),
            "addback": e.amt.addback.money(),
            "exemption": e.amt.exemption.money(),
            "base": e.amt.base.money(),
            "tentative": e.amt.tentative.money(),
            "amount": e.amt.amt.money(),
        },
        "credits": {
            "child_tax_credit": {
                "children": e.ctc.children,
                "claimed": e.ctc.claimed.money(),
                "phaseout_reduction": e.ctc.phaseout_reduction.money(),
                "after_phaseout": e.ctc.after_phaseout.money(),
                "tax_limit": e.ctc.tax_limit.money(),
                "allowed": e.ctc.allowed.money(),
                "limited_by_tax": e.ctc.limited_by_tax,
                "additional": actc(&e.ctc.additional),
            },
            "dependent_care": e.dependent_care.as_ref().map(dependent_care),
            "education": e.education.as_ref().map(education),
            // Schedule 3 line 8 → 1040 line 20, and 1040 line 29.
            "other_nonrefundable": e.other_nonrefundable_credits().money(),
            "refundable_aotc": e.refundable_aotc().money(),
        },
        "total_tax": e.total_tax.money(),
        "surtaxes": {
            "additional_medicare": {
                "rate": percent(e.additional_medicare.rate),
                "rate_decimal": e.additional_medicare.rate.to_string(),
                "threshold": e.additional_medicare.threshold.money(),
                "wages_over_threshold": e.additional_medicare.wages_over_threshold.money(),
                "liability": e.additional_medicare.liability.money(),
                "withheld": e.additional_medicare.withheld.money(),
            },
            "niit": {
                "rate": percent(e.niit.rate),
                "rate_decimal": e.niit.rate.to_string(),
                "threshold": e.niit.threshold.money(),
                "net_investment_income": e.niit.net_investment_income.money(),
                "magi_over_threshold": e.niit.magi_over_threshold.money(),
                "base": e.niit.base.money(),
                "liability": e.niit.liability.money(),
            },
        },
        "total_liability": e.total_liability.money(),
        // The liability measured against its income bases (null when the base
        // is not positive); the marginal ordinary rate lives under `tax`.
        "effective_rate": {
            "on_agi": e.effective_rate_agi.map(|r| json!(percent(r))).unwrap_or(Value::Null),
            "on_agi_decimal": e.effective_rate_agi.map(|r| json!(r.to_string())).unwrap_or(Value::Null),
            "on_taxable": e.effective_rate_taxable.map(|r| json!(percent(r))).unwrap_or(Value::Null),
            "on_taxable_decimal": e.effective_rate_taxable.map(|r| json!(r.to_string())).unwrap_or(Value::Null),
        },
        "payments": {
            "federal_withholding_ytd": e.payments.federal_withholding_ytd.money(),
            "planned_additional_withholding": e.payments.planned_additional_withholding.money(),
            "withholding_total": e.payments.withholding_total.money(),
            "additional_medicare_withheld": e.payments.additional_medicare_withheld.money(),
            "withholding_credit": e.payments.withholding_credit.money(),
            "estimated_payments_total": e.payments.estimated_payments_total.money(),
            "total": e.payments.total.money(),
            "refundable_credits": e.payments.refundable_credits.money(),
            "total_with_refundable_credits": e.payments.total_with_refundable_credits.money(),
            // The structured rest-of-year plan behind the planned figure, when
            // the scenario supplied one — the regular/extra split for surfaces
            // (serialized by the type's own `json()`, shared with the checkup).
            "withholding_plan": e.payments.withholding_plan.as_ref().map(PlannedWithholding::json),
        },
        "balance": {
            "kind": e.balance_kind(),
            "amount": e.balance.abs().money(),
            "signed": e.balance.money(),
        },
        "safe_harbor": {
            "targets": sh.targets.iter().map(|t| json!({
                "id": t.id,
                "label": t.label,
                "amount": t.amount.money(),
                "available": t.available,
            })).collect::<Vec<_>>(),
            "binding": { "id": sh.binding_id, "label": sh.binding_label },
            "required": sh.required.money(),
            "projected_payments": sh.projected_payments.money(),
            "shortfall": sh.shortfall.money(),
            "de_minimis_threshold": sh.de_minimis_threshold.money(),
            "de_minimis_applies": sh.de_minimis_applies,
            "status": sh.status,
            "prior_year_multiplier": sh.prior_year_multiplier.map(|m| m.to_string()),
            "schedule": sh.schedule.iter().map(installment).collect::<Vec<_>>(),
            "schedule_total": sh.schedule_total.money(),
            // The verdict explained in engine-owned prose parts — surfaces
            // render these verbatim (the engine owns tax prose, not the UI).
            "explain": {
                "rule": {
                    "id": sh.explain.rule_id,
                    "text": sh.explain.rule,
                    "multiplier": sh.explain.multiplier.to_string(),
                    "prior_year_tax": sh.explain.prior_year_tax.map(|a| a.money()),
                    "prior_year_agi": sh.explain.prior_year_agi.map(|a| a.money()),
                },
                "floor": sh.explain.floor.money(),
                "projected_withholding": {
                    "ytd": sh.explain.projected_withholding.ytd.money(),
                    "remaining_regular": sh.explain.projected_withholding.remaining_regular.money(),
                    "remaining_extra": sh.explain.projected_withholding.remaining_extra.money(),
                    "planned_lump": sh.explain.projected_withholding.planned_lump.money(),
                    "additional_medicare":
                        sh.explain.projected_withholding.additional_medicare.money(),
                    "total": sh.explain.projected_withholding.total.money(),
                },
                "shortfall_after_withholding": sh.explain.shortfall_after_withholding.money(),
                "per_check_equivalent": sh.explain.per_check_equivalent.map(|a| a.money()),
                "withholding_timing_note": sh.explain.withholding_timing_note,
            },
            // Form 2210 Schedule AI beside the regular installments, and the
            // § 6654 penalty under each (engine-computed; `null` never on a
            // top-level estimate).
            "annualized": e.annualized.as_ref().map(annualized_value),
        },
    });
    // Set beside the literal (whose depth is at `json!`'s recursion limit):
    // Form 6251 line 2g (1099-DIV box 13, 1099-INT box 9); Schedule 3 line 1;
    // backup withholding, 1099 box 4, and a retirement distribution's
    // withholding, 1099-R box 4 (both 1040 line 25b), inside
    // `withholding_credit` and the projected withholding.
    dto["amt"]["private_activity_bond_interest"] =
        json!(e.amt.private_activity_bond_interest.money());
    dto["credits"]["foreign_tax"] = foreign_tax(&e.foreign_tax);
    dto["payments"]["backup_withholding"] = json!(e.payments.backup_withholding.money());
    dto["payments"]["retirement_withholding"] = json!(e.payments.retirement_withholding.money());
    dto["safe_harbor"]["explain"]["projected_withholding"]["backup"] =
        json!(sh.explain.projected_withholding.backup.money());
    dto["safe_harbor"]["explain"]["projected_withholding"]["retirement"] =
        json!(sh.explain.projected_withholding.retirement.money());
    dto["ira_8606"] = json!(ira_8606);
    // Schedule 1 line 3 and 1040 line 8: every business's line 31. Each
    // Schedule C behind it is a top-level `business[]` entry with the rules
    // it applied (money-toolbelt/tax-engine#24).
    dto["income"]["schedule_c_net"] = json!(e.schedule_c.net.money());
    let eq = &e.schedule_c.equipment;
    dto["business"] = json!(e
        .schedule_c
        .businesses
        .iter()
        .map(|b| business_value(b, eq, &e.schedule_c, &e.schedule_se, &e.qbi))
        .collect::<Vec<Value>>());
    // Schedule SE per person and Form 8959 Part II: in `total_tax`, with
    // half the tax in `adjustments.self_employment_tax`.
    let se = &e.schedule_se;
    dto["schedule_se"] = json!({
        "people": se.people.iter().map(|p| json!({
            "owner": p.owner.as_str(),
            "net_profit": p.net_profit.money(),
            "net_earnings": p.net_earnings.money(),
            "self_employment_income": p.self_employment_income.money(),
            "social_security_wages": p.social_security_wages.money(),
            "social_security_wages_assumed": p.wages_assumed,
            "wage_base_left": p.wage_base_left.money(),
            "social_security_tax": p.social_security_tax.money(),
            "medicare_tax": p.medicare_tax.money(),
            "tax": p.tax.money(),
            "deduction": p.deduction.money(),
        })).collect::<Vec<Value>>(),
        "tax": se.tax.money(),
        "deduction": se.deduction.money(),
        "additional_medicare": {
            "self_employment_income": se.additional_medicare.self_employment_income.money(),
            "threshold_left": se.additional_medicare.threshold_left.money(),
            "over_threshold": se.additional_medicare.over_threshold.money(),
            "tax": se.additional_medicare.tax.money(),
        },
    });
    // § 199A: 1040 line 13, off taxable income.
    let q = &e.qbi;
    dto["qbi"] = json!({
        "taxable_income": q.taxable_income.money(),
        "threshold": q.threshold.money(),
        "phase_in_range": q.phase_in_range.money(),
        "over_threshold": q.over_threshold.money(),
        "net_capital_gain": q.net_capital_gain.money(),
        "businesses": q.businesses.iter().map(|b| json!({
            "index": b.index,
            "sstb": b.sstb,
            "applicable_share": percent(b.applicable_share),
            "qbi": b.qbi.money(),
            "w2_wages": b.w2_wages.money(),
            "ubia": b.ubia.money(),
            "netted_qbi": b.netted_qbi.money(),
            "wage_limit": b.wage_limit.map(|w| w.money()),
            "component": b.component.money(),
            "deduction": b.deduction.money(),
        })).collect::<Vec<Value>>(),
        "combined": q.combined.money(),
        "income_cap": q.income_cap.money(),
        "minimum_applied": q.minimum_applied,
        "deduction": q.deduction.money(),
        "loss_carryforward": q.loss_carryforward.money(),
    });
    // Form 4562 across every business: the § 179 limits and the
    // mid-quarter test (each business's own assets ride in its entry).
    dto["form_4562"] = json!({
        "section_179": eq.section_179.as_ref().map(|s| json!({
            "limit": s.limit.money(),
            "phaseout_threshold": s.phaseout_threshold.money(),
            "suv_limit": s.suv_limit.money(),
            "eligible_cost": s.eligible_cost.money(),
            "dollar_limit": s.dollar_limit.money(),
            "elected": s.elected.money(),
            "business_income_limit": s.business_income_limit.money(),
            "allowed": s.allowed.money(),
            "carryover": s.carryover.money(),
            "rule": "sec179",
        })),
        "mid_quarter": eq.mid_quarter.as_ref().map(|m| json!({
            "fourth_quarter_basis": m.fourth_quarter_basis.money(),
            "total_basis": m.total_basis.money(),
            "applies": m.applies,
            "rule": "macrs.mid_quarter",
        })),
    });
    dto
}

/// One business's Schedule C as DTO (money-toolbelt/tax-engine#24): its
/// facts and status, line 7, the Part II lines, line 31, the § 195 pool,
/// each ledger cost with the treatment the engine gave it, each equipment
/// item, and the rules applied with the figure each produced.
fn business_value(
    b: &BusinessResult,
    eq: &Equipment,
    c: &ScheduleC,
    se: &ScheduleSe,
    qbi: &QbiDeduction,
) -> Value {
    let q = qbi.businesses.iter().find(|q| q.index == b.index);
    // The business's share of its owner's Schedule SE, by its share of the
    // owner's profits; `None` (null) when the owner owes none to share.
    let profits: Amount = c
        .businesses
        .iter()
        .filter(|x| x.owner == b.owner && x.net_profit.is_positive())
        .map(|x| x.net_profit)
        .sum();
    let se_share = se.business_share(b.owner, b.net_profit, profits);
    let assets: Vec<&AssetYear> = eq
        .assets
        .iter()
        .filter(|a| a.asset.business == b.index)
        .collect();
    json!({
        "id": b.id,
        "name": b.name,
        "entity": b.entity.as_str(),
        "owner": b.owner.as_str(),
        "begin_date": b.began,
        "status": if b.begun { "begun" } else { "not_begun" },
        "gross_receipts": b.gross_receipts.money(),
        "returns_allowances": b.returns_allowances.money(),
        "other_income": b.other_income.money(),
        "gross_income": b.gross_income.money(),
        "lines": b.lines.iter().map(|(line, amount)| json!({
            "line": line,
            "amount": amount.money(),
        })).collect::<Vec<Value>>(),
        "expenses": b.total_expenses.money(),
        "net_profit": b.net_profit.money(),
        "capital_costs": b.capital_costs.money(),
        "startup": b.startup.as_ref().map(startup_value),
        "costs": b.costs.iter().map(cost_value).collect::<Vec<Value>>(),
        "assets": assets.iter().map(|a| asset_value(a)).collect::<Vec<Value>>(),
        // Zero, not null, when its owner owes none: both are computed.
        "se_tax": se_share.map_or(Amount::ZERO, |(t, _)| t).money(),
        "se_tax_deduction": se_share.map_or(Amount::ZERO, |(_, d)| d).money(),
        "qbi_deduction": q.map_or(Amount::ZERO, |q| q.deduction).money(),
        "rules": business_rules(b, &assets, se_share, se, q, qbi),
    })
}

/// The rules one business applied, in catalog order, each with the figure
/// it produced (`amount`, null when the rule sets no figure of its own) and
/// the scenario paths behind it (`figures`).
fn business_rules(
    b: &BusinessResult,
    assets: &[&AssetYear],
    se_share: Option<(Amount, Amount)>,
    se: &ScheduleSe,
    q: Option<&QbiBusiness>,
    qbi: &QbiDeduction,
) -> Value {
    let i = b.index;
    let cost_path = |j: usize| format!("businesses.{i}.costs.{j}.amount");
    let mut acc: Vec<(&'static str, Option<Amount>, Vec<String>)> = Vec::new();
    let mut add = |id: &'static str, amount: Option<Amount>, figures: Vec<String>| match acc
        .iter_mut()
        .find(|(have, _, _)| *have == id)
    {
        Some((_, have, paths)) => {
            *have = match (*have, amount) {
                (Some(x), Some(y)) => Some(x + y),
                (x, y) => x.or(y),
            };
            for f in figures {
                if !paths.contains(&f) {
                    paths.push(f);
                }
            }
        }
        None => acc.push((id, amount, figures)),
    };
    let receipts = [
        ("gross_receipts", b.gross_receipts),
        ("returns_allowances", b.returns_allowances),
        ("other_income", b.other_income),
    ]
    .iter()
    .filter(|(_, v)| !v.is_zero())
    .map(|(k, _)| format!("businesses.{i}.{k}"))
    .collect();
    add("schedule_c", Some(b.net_profit), receipts);
    if b.entity == EntityForm::SingleMemberLlc {
        add("schedule_c.entity", None, Vec::new());
    }
    if b.net_profit.is_negative() {
        add("schedule_c.loss", Some(b.net_profit), Vec::new());
    }
    if let Some(s) = &b.startup {
        let pool: Vec<String> = b
            .costs
            .iter()
            .filter(|c| c.treatment == Treatment::StartUp)
            .map(|c| cost_path(c.index))
            .collect();
        // Begun: this year's deduction. Not begun: the pool carried to the
        // year the business begins.
        let amount = if b.begun { s.deduction } else { s.remaining };
        add(s.rule, Some(amount), pool);
    }
    for c in &b.costs {
        let produced = (c.treatment == Treatment::Expense).then_some(c.deductible);
        if c.treatment != Treatment::StartUp {
            add(c.rule, produced, vec![cost_path(c.index)]);
        }
        if c.business_share.millionths() < 1_000_000 {
            add("schedule_c.business_use", None, vec![cost_path(c.index)]);
        }
    }
    for a in assets {
        let rows: Vec<String> = a.asset.rows.iter().map(|&j| cost_path(j)).collect();
        for &rule in &a.rules {
            let amount = match rule {
                "sec179" => Some(a.section_179_allowed),
                "bonus" => Some(a.bonus),
                "macrs.gds" | "listed.ads" => Some(a.depreciation),
                _ => None,
            };
            add(rule, amount, rows.clone());
        }
    }
    if let Some((tax, deduction)) = se_share.filter(|(t, _)| t.is_positive()) {
        let net = vec![format!("businesses.{i}")];
        add("se_tax", Some(tax), net.clone());
        add("se_tax.deduction", Some(deduction), net.clone());
        let person = se.people.iter().find(|p| p.owner == b.owner);
        if person.is_some_and(|p| p.self_employment_income > p.wage_base_left) {
            add("se_tax.wage_base", None, net.clone());
        }
        if se.additional_medicare.tax.is_positive() {
            add("se_tax.additional_medicare", None, net);
        }
    }
    if let Some(q) = q {
        let net = vec![format!("businesses.{i}")];
        if q.deduction.is_positive() || q.qbi.is_positive() {
            add("qbi", Some(q.deduction), net.clone());
        }
        if q.wage_limit
            .is_some_and(|w| w < Rate::from_millionths(200_000).apply(q.netted_qbi))
        {
            add("qbi.wage_limit", None, net.clone());
        }
        if q.sstb {
            add("qbi.sstb", None, net.clone());
        }
        if q.qbi.is_negative() || qbi.loss_carryforward.is_positive() {
            add("qbi.loss", None, net.clone());
        }
        if qbi.minimum_applied && q.deduction.is_positive() {
            add("qbi.minimum", None, net);
        }
    }
    let order = |id: &str| rules::all().iter().position(|r| r.id == id);
    acc.sort_by_key(|(id, _, _)| order(id));
    json!(acc
        .into_iter()
        .filter_map(|(id, amount, figures)| {
            let r = rules::get(id)?;
            let mut v = rule_value(r);
            v["amount"] = json!(amount.map(|a| a.money()));
            v["figures"] = json!(figures);
            Some(v)
        })
        .collect::<Vec<Value>>())
}

/// One asset's Form 4562 figures for the year, with the rules behind them.
fn asset_value(a: &AssetYear) -> Value {
    json!({
        "item": a.asset.item,
        "description": a.asset.description,
        "rows": a.asset.rows,
        "cost": a.asset.cost.money(),
        "business_use": percent(a.asset.business_share),
        "business_cost": a.asset.business_cost.money(),
        "class": a.asset.class.as_str(),
        "listed": a.asset.listed,
        "method": a.method.as_str(),
        "convention": a.convention.map(|c| c.as_str()),
        "placed_in_service": a.placed_in_service,
        "recovery_year": a.recovery_year,
        "section_179_elected": a.section_179_elected.money(),
        "section_179_allowed": a.section_179_allowed.money(),
        "bonus_rate": percent(a.bonus_rate),
        "bonus": a.bonus.money(),
        "depreciable_basis": a.depreciable_basis.money(),
        "percent": a.percent.map(|p| format!("{}.{:02}%", p / 100, p % 100)),
        "depreciation": a.depreciation.money(),
        "deduction": a.deduction.money(),
        "rules": a.rules,
    })
}

/// The § 195 pool: what it holds, this year's deduction, and what carries
/// forward (all of it while the business has not begun).
fn startup_value(s: &StartupCosts) -> Value {
    json!({
        "pool": s.pool.money(),
        "began_month": s.began_month,
        "first_year_allowed": s.first_year_allowed.money(),
        "first_year_deduction": s.first_year_deduction.money(),
        "amortizable": s.amortizable.money(),
        "months_this_year": s.months_this_year,
        "amortization": s.amortization.money(),
        "deduction": s.deduction.money(),
        "carried_forward": s.remaining.money(),
        "rule": s.rule,
    })
}

fn cost_value(c: &CostTreatment) -> Value {
    json!({
        "index": c.index,
        "date": c.date,
        "category": c.category.as_str(),
        "description": c.description,
        "amount": c.amount.money(),
        "business_use": percent(c.business_share),
        "business_amount": c.business_amount.money(),
        "treatment": c.treatment.as_str(),
        "deductible": c.deductible.money(),
        "line": c.line,
        "rule": c.rule,
    })
}

/// One rule's guidance as DTO: the catalog entry, each citation with its
/// link.
pub(crate) fn rule_value(r: &Rule) -> Value {
    json!({
        "id": r.id,
        "topic": r.topic,
        "title": r.title,
        "explanation": r.explanation,
        "citation": r.citation,
        "params": r.params,
    })
}

/// The Schedule AI block of the DTO: the four columns (named by the form's
/// lines), how each income figure was dated, and the penalty under both
/// methods.
pub(super) fn annualized_value(a: &Annualized) -> Value {
    let penalty = |p: &Penalty| {
        json!({
            "total": p.total.money(),
            "rows": p.rows.iter().map(|r| json!({
                "due": r.due,
                "required": r.required.money(),
                "credited": r.credited.money(),
                "underpayment": r.underpayment.money(),
                "penalty": r.penalty.money(),
            })).collect::<Vec<_>>(),
        })
    };
    json!({
        "columns": a.columns.iter().map(|c| json!({
            "period_end": c.period_end,
            "months": c.months,
            "factor": c.factor.to_string(),
            "applicable_pct": c.applicable_pct.to_string(),
            "annualized_agi": c.annualized_agi.money(),
            "annualized_taxable_income": c.annualized_taxable_income.money(),
            "annualized_tax": c.annualized_tax.money(),
            "cumulative_target": c.cumulative_target.money(),
            "prior_required": c.prior_required.money(),
            "annualized_installment": c.annualized_installment.money(),
            "regular_installment": c.regular_installment.money(),
            "carried_reduction": c.carried_reduction.money(),
            "regular_with_recapture": c.regular_with_recapture.money(),
            "required": c.required.money(),
            "projected": c.projected,
        })).collect::<Vec<_>>(),
        "figures": a.figures.iter().map(|f| json!({
            "field": f.field,
            "basis": f.basis.as_str(),
            "source": f.source,
            "through": f.through,
            "undated": f.undated.money(),
        })).collect::<Vec<_>>(),
        "penalty": {
            "regular": penalty(&a.regular),
            "annualized": penalty(&a.annualized),
            "savings": a.savings.money(),
            "lowers_penalty": a.lowers_penalty,
            "through": a.penalty_through,
            "waived": a.waived,
        },
        "explain": a.explain,
    })
}

pub(super) fn installment(i: &Installment) -> Value {
    json!({
        "due": i.due,
        "cumulative_required": i.cumulative_required.money(),
        "cumulative_credited": i.cumulative_credited.money(),
        "status": i.status,
        "pay": i.pay.money(),
    })
}

/// The structured rental sale's outcome as DTO.
pub(super) fn sale_outcome(s: &SaleOutcome) -> Value {
    json!({
        "amount_realized": s.amount_realized.money(),
        "gain_basis": s.gain_basis.money(),
        "loss_basis": s.loss_basis.money(),
        "fmv_used": s.fmv_used,
        "zone": s.zone.as_str(),
        "gain": s.gain.money(),
        "loss_1231": s.loss_1231.money(),
        "disallowed_loss_267": s.disallowed_loss_267.money(),
        "unrecaptured_1250": s.unrecaptured_1250.money(),
        "included": s.included,
        "releases_passive_losses": s.releases_passive_losses,
        "depreciation": s.depreciation.as_ref().map(|d| json!({
            "close_date": d.close_date,
            "full_year": d.full_year.money(),
            "half_months": d.half_months,
            "prorated": d.prorated.money(),
        })),
        "closing": s.closing.as_ref().map(closing_settlement),
    })
}

/// The closing statement's prorations settled, as DTO.
pub(super) fn closing_settlement(c: &crate::estimate::closing::Settlement) -> Value {
    let credit = |c: &crate::estimate::closing::Credit| {
        json!({
            "amount": c.amount.money(),
            "origin": c.origin.as_str(),
            "basis": c.basis,
        })
    };
    json!({
        "contract": c.contract.money(),
        "property_tax_credit_to_seller": credit(&c.property_tax_credit_to_seller),
        "property_tax_credit_to_buyer": credit(&c.property_tax_credit_to_buyer),
        "rent_credit_to_buyer": credit(&c.rent_credit_to_buyer),
        "deposits_transferred": credit(&c.deposits_transferred),
        "buyer_share_seller_paid": c.buyer_share_seller_paid.money(),
        "seller_share_buyer_pays": c.seller_share_buyer_pays.money(),
        "amount_realized_adjustment": c.amount_realized_adjustment.money(),
        "amount_realized": c.amount_realized().money(),
        "amount_realized_basis": c.amount_realized_basis,
        "cash_adjustment": c.cash_adjustment.money(),
        "notes": c.notes,
    })
}

/// Form 4797 Part I as DTO: the netting, the § 1231(c) lookback by loss
/// year, and the ledger the next year opens with.
pub(super) fn section_1231(s: &Section1231) -> Value {
    json!({
        "sale_gain": s.sale_gain.money(),
        "sale_loss": s.sale_loss.money(),
        "other": s.other.money(),
        "net": s.net.money(),
        "lookback_total": s.lookback_total().money(),
        "lookback": s.lookback.iter().map(|l| json!({
            "year": l.year,
            "available": l.available.money(),
            "recaptured": l.recaptured.money(),
        })).collect::<Vec<_>>(),
        "recaptured": s.recaptured.money(),
        "long_term": s.long_term.money(),
        "ordinary": s.ordinary.money(),
        "unrecaptured_1250": s.unrecaptured_1250.money(),
        "losses_to_next_year": s.next_year_ledger()
            .into_iter()
            .map(|(year, amount)| (year, json!(amount.money())))
            .collect::<serde_json::Map<_, _>>(),
    })
}

/// Schedule 3 line 1: `path` is `none`, `direct` (the § 904(j) election, no
/// Form 1116) or `form_1116` (over the limit: no credit taken); `note` is
/// the engine's sentence, null without foreign tax.
fn foreign_tax(f: &crate::estimate::foreign_tax::ForeignTaxCredit) -> Value {
    json!({
        "paid": f.paid.money(),
        "limit": f.limit.money(),
        "path": f.path.as_str(),
        "credit": f.credit.money(),
        "not_credited": f.not_credited.money(),
        "note": f.sentence(),
    })
}

/// Form 2441 line by line; `benefits` (Part III) is null unless benefits
/// were received.
fn dependent_care(d: &DependentCare) -> Value {
    json!({
        "qualifying_persons": d.qualifying_persons,
        "qualifying_persons_assumed": d.qualifying_persons_assumed,
        "expenses_paid": d.expenses_paid.money(),
        "dollar_limit": d.dollar_limit.money(),
        "benefits": d.benefits.as_ref().map(|b| json!({
            "received": b.received.money(),
            "grace_used": b.grace_used.money(),
            "forfeited": b.forfeited.money(),
            "net": b.net.money(),
            "expenses": b.expenses.money(),
            "limited_to_expenses": b.limited_to_expenses.money(),
            "earned_income": b.earned_income.money(),
            "spouse_earned_income": b.spouse_earned_income.money(),
            "limited_to_earned_income": b.limited_to_earned_income.money(),
            "exclusion_limit": b.exclusion_limit.money(),
            "excluded": b.excluded.money(),
            "taxable": b.taxable.money(),
        })),
        "limit_after_benefits": d.limit_after_benefits.map(Amount::money),
        "expenses_after_benefits": d.expenses_after_benefits.map(Amount::money),
        "expense_limit": d.expense_limit.money(),
        "earned_income": d.earned_income.money(),
        "spouse_earned_income": d.spouse_earned_income.money(),
        "spouse_earned_income_given": d.spouse_earned_income_given,
        "eligible_expenses": d.eligible_expenses.money(),
        "agi": d.agi.money(),
        "rate": percent(d.rate),
        "rate_decimal": d.rate.to_string(),
        "tentative": d.tentative.money(),
        "tax_limit": d.tax_limit.money(),
        "credit": d.credit.money(),
        "barred_mfs": d.barred_mfs,
    })
}

/// Form 8863 line by line, with each student's Part III.
fn education(e: &Education) -> Value {
    json!({
        "students": e.students.iter().map(|s| json!({
            "label": s.label,
            "credit": s.credit.as_str(),
            "qualified_expenses": s.qualified_expenses.money(),
            "tax_free_assistance": s.tax_free_assistance.money(),
            "adjusted_expenses": s.adjusted_expenses.money(),
            "aotc": s.aotc.money(),
        })).collect::<Vec<_>>(),
        "implied_student": e.implied_student,
        "magi": e.magi.money(),
        "phaseout_start": e.phaseout_start.money(),
        "phaseout_end": e.phaseout_end.money(),
        "phaseout_fraction": e.phaseout_fraction.to_string(),
        "aotc_tentative": e.aotc_tentative.money(),
        "aotc_after_phaseout": e.aotc_after_phaseout.money(),
        "aotc_refundable": e.aotc_refundable.money(),
        "aotc_nonrefundable": e.aotc_nonrefundable.money(),
        "llc_expenses": e.llc_expenses.money(),
        "llc_capped": e.llc_capped.money(),
        "llc_tentative": e.llc_tentative.money(),
        "llc_after_phaseout": e.llc_after_phaseout.money(),
        "tax_limit": e.tax_limit.money(),
        "nonrefundable": e.nonrefundable.money(),
        "barred_mfs": e.barred_mfs,
    })
}

/// Schedule 8812 Part II — the refundable Additional Child Tax Credit, line
/// by line (`social_security` is null unless Part II-B was reached).
fn actc(a: &Actc) -> Value {
    json!({
        "unused": a.unused.money(),
        "refundable_cap": a.refundable_cap.money(),
        "capped": a.capped.money(),
        "earned_income": a.earned_income.money(),
        "earned_income_over_threshold": a.earned_income_over_threshold.money(),
        "earned_income_limit": a.earned_income_limit.money(),
        "social_security": a.social_security.as_ref().map(|ss| json!({
            "social_security_tax": ss.social_security_tax.money(),
            "medicare_tax": ss.medicare_tax.money(),
            "additional_medicare_withheld": ss.additional_medicare_withheld.money(),
            "total": ss.total.money(),
            "earned_income_credit": ss.earned_income_credit.money(),
            "net": ss.net.money(),
        })),
        "refundable_limit": a.refundable_limit.money(),
        "amount": a.amount.money(),
        "limited_by": a.limited_by.as_str(),
    })
}

/// The ordinary bracket ladder of one return — each bracket's range, the
/// income slice landing in it, and the tax on that slice (the rows sum to the
/// ordinary tax). One projection for the plain estimate and `--split`.
pub(super) fn ordinary_bands(e: &Estimate) -> Vec<Value> {
    e.tax
        .ordinary_bands
        .iter()
        .map(|b| {
            json!({
                "rate": percent(b.rate),
                "rate_decimal": b.rate.to_string(),
                "from": b.from.money(),
                "up_to": b.up_to.map(|a| json!(a.money())).unwrap_or(Value::Null),
                "income": b.income.money(),
                "tax": b.tax.money(),
            })
        })
        .collect()
}
