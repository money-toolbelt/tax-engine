//! The withholding plan's **source check**: which numbers the rest-of-year
//! withholding projection runs on, and where each one came from.
//!
//! The estimate projects `federal_withholding_ytd + remaining_checks ×
//! (per_check_regular + per_check_extra)`. The YTD is refreshed by `tax pull`
//! from the newest paystub; a plan field typed by hand is not. A
//! `remaining_checks` recorded in September still says 7 after an October
//! stub whose YTD already holds two of those checks, and the projection
//! counts them twice. So before any estimate surface runs, the plan is
//! anchored to the paystub the YTD came from:
//!
//! - **The anchor.** `federal_withholding_ytd` must carry a `pulled` stamp,
//!   and the stamping provider's paystub history (`crate::paystubs`) must
//!   hold a stub whose `ytd.federal_income_tax` IS the figure — the newest
//!   such stub. Without one (a hand YTD, no history, a YTD no stored stub
//!   shows) the plan is used as written and the report says why.
//! - **The stub's plan** is [`derive::stub_plan`], the derivation `tax pull`'s
//!   plan fill writes with: the checks left after the stub's pay date by its
//!   pay calendar, `per_check_extra` from the W-4's Step 4(c) line, and
//!   `per_check_regular` as the check's federal line less that extra (with
//!   the 401(k)-limit step-up).
//! - **Each field, separately.** A stub figure fills a field the plan leaves
//!   out and agrees with an equal one. A plan figure that disagrees wins only
//!   when its `sources` ledger entry was recorded **after** the stub's pay
//!   date — a decision the paycheck cannot show yet (a W-4 raise on file, a
//!   last day of work). Otherwise the plan is stale: the stub's figure is
//!   used and a `withholding_plan_stale` warning names both values.
//!
//! The stored scenario is never rewritten here; every estimate surface runs
//! on the checked copy `commands::estimate_scenario::load` returns, and the
//! `withholding_plan_source` report says where each number came from.

use crate::dates::{self, Civil};

use serde_json::{json, Value};

use super::derive::{self, PlanStep, ReadYear, StubPlan};
use crate::estimate::amount::Amount;
use crate::estimate::params::Params;
use crate::estimate::scenario::{Scenario, WithholdingPlan};
#[cfg(test)]
use crate::output;
use crate::paystubs;
use crate::provenance::{self, Trail};
use crate::store::Store;

/// The warning a stale plan field raises.
pub(crate) const STALE: &str = "withholding_plan_stale";

/// The command that hands the plan to the pull's withholding fill.
const REFRESH: &str = "tax pull --only withholding --refresh-plan --force";

const YTD: &str = "federal_withholding_ytd";
const REMAINING: &str = "withholding_plan.remaining_checks";
const REGULAR: &str = "withholding_plan.per_check_regular";
const EXTRA: &str = "withholding_plan.per_check_extra";

/// The `withholding_plan_source` report: where each number of the plan the
/// estimate runs on came from (`null` without a plan), and the
/// `withholding_plan_stale` warnings.
#[derive(Debug, Clone, Default)]
pub(crate) struct PlanSource(Value);

/// The report's status when the store did not answer the paystub read.
const UNREADABLE: &str = "unreadable";

impl PlanSource {
    /// The report block, as the DTOs carry it.
    pub(crate) fn report(&self) -> &Value {
        &self.0
    }

    /// Why the check did not run, when the store did not answer the paystub
    /// read: an estimate on a plan the check would have replaced (the
    /// predecessor's snapshot recorder, not ported, took this status).
    #[cfg(test)]
    pub(crate) fn failed_read(&self) -> Option<String> {
        (self.0["status"] == UNREADABLE).then(|| output::scalar(&self.0["note"]))
    }

    /// The stale-plan warnings, for a DTO's `warnings[]`.
    pub(crate) fn warnings(&self) -> Vec<Value> {
        self.0["warnings"].as_array().cloned().unwrap_or_default()
    }
}

/// Check the scenario's plan against the paystub its YTD came from, and put
/// the numbers that win into `scenario` — the copy the estimate runs on.
/// The report is `null` when the scenario carries no top-level plan. Never
/// fails: a paystub history that does not read leaves the plan as written
/// and the report says why. `commands::estimate_scenario` is the one caller:
/// every estimate surface loads its scenario there.
pub(crate) fn reconcile(
    store: &Store,
    year: u16,
    scenario: &mut Scenario,
    raw: &Value,
) -> PlanSource {
    let Some(plan) = scenario.figures.withholding_plan.clone() else {
        return PlanSource(Value::Null);
    };
    let params = Params::load(year).ok();
    let read = ReadYear::new(year, params.as_ref());
    let anchor = find_anchor(store, year, raw, scenario.figures.federal_withholding_ytd);
    let (effective, report) = check(&plan, raw, &anchor, read);
    scenario.figures.withholding_plan = Some(effective);
    PlanSource(report)
}

/// The paystub the YTD figure came from, or why there is none.
enum Anchor {
    Stub {
        provider: String,
        /// The YTD stamp's date — when the pull read the stub.
        pulled_on: String,
        /// Where the history lives, for the report.
        path: String,
        dto: Value,
        /// Every stored stub's pay date — what settles the pay cycle.
        pay_dates: Vec<Civil>,
    },
    Unanchored {
        status: &'static str,
        reason: String,
    },
}

fn find_anchor(store: &Store, year: u16, raw: &Value, ytd: Amount) -> Anchor {
    let (provider, pulled_on) = match provenance::trail(raw, YTD) {
        Trail::Pulled {
            provider, as_of, ..
        } => (provider, as_of),
        _ => {
            return Anchor::Unanchored {
                status: "ytd_not_pulled",
                reason: "federal_withholding_ytd is not pulled from a paystub, so no stub dates \
                         it — the plan is used as written"
                    .into(),
            }
        }
    };
    let path = store
        .backend()
        .display_path(&paystubs::rel(year, &provider));
    let history = match paystubs::read(store, year, &provider) {
        Ok(paystubs::History::Held(history)) => history,
        Ok(paystubs::History::Torn) => {
            return Anchor::Unanchored {
                status: "no_paystub_history",
                reason: format!(
                    "the paystub history at {path} is torn (the next `tax pull` rewrites it) — \
                     the plan is used as written"
                ),
            }
        }
        Ok(paystubs::History::OtherLogin { why, .. }) => {
            return Anchor::Unanchored {
                status: "no_paystub_history",
                reason: format!("{why}; the plan is used as written"),
            }
        }
        Ok(paystubs::History::Nothing) => {
            return Anchor::Unanchored {
                status: "no_paystub_history",
                reason: format!(
                    "there is no paystub history for `{provider}` at {path} (`tax pull` writes \
                     it) — the plan is used as written"
                ),
            }
        }
        Err(e) => {
            return Anchor::Unanchored {
                status: UNREADABLE,
                reason: format!(
                    "the paystub history at {path} did not read ({e}) — the plan is used as \
                     written"
                ),
            };
        }
    };
    anchor_in(&history, ytd, provider, pulled_on, path)
}

/// The newest stored stub whose year-to-date federal income tax IS `ytd`.
fn anchor_in(
    history: &Value,
    ytd: Amount,
    provider: String,
    pulled_on: String,
    path: String,
) -> Anchor {
    match paystubs::stubs(history)
        .into_iter()
        .rev()
        .find(|s| derive::paycheck_ytd_federal(s) == Some(ytd))
    {
        Some(stub) => Anchor::Stub {
            provider,
            pulled_on,
            path,
            dto: stub.clone(),
            pay_dates: paystubs::pay_dates(history),
        },
        None => Anchor::Unanchored {
            status: "ytd_not_on_a_paystub",
            reason: format!(
                "no paystub in {path} shows federal_withholding_ytd ({}) as its year to date, \
                 so no stub dates it — the plan is used as written",
                ytd.money()
            ),
        },
    }
}

/// One plan field's value: the check count or a per-check amount.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Figure {
    Count(u16),
    Money(Amount),
}

impl Figure {
    fn json(self) -> Value {
        match self {
            Figure::Count(n) => json!(n),
            Figure::Money(a) => json!(a.money()),
        }
    }

    fn shown(self) -> String {
        match self {
            Figure::Count(n) => n.to_string(),
            Figure::Money(a) => a.to_string(),
        }
    }

    /// The figure as `tax note figure --value` takes it.
    fn amount(self) -> Amount {
        match self {
            Figure::Count(n) => Amount::from_cents(i64::from(n) * 100),
            Figure::Money(a) => a,
        }
    }
}

/// What the stub says one field is (and how), or why it says nothing: a
/// stable `reason` code and the prose.
type Derived = Result<(Figure, String), (&'static str, String)>;

/// The stub's three figures, each with its basis in words.
fn stub_figures(stub: &StubPlan) -> [Derived; 3] {
    let date = stub.pay_date.map(dates::fmt_iso).unwrap_or_default();
    let remaining = match &stub.remaining_checks {
        Ok(left) => Ok((
            Figure::Count(left.count),
            format!(
                "{} pay dates after {date} through December 31 ({})",
                left.count, left.cycle
            ),
        )),
        Err(why) => Err((why.code(), why.to_string())),
    };
    let regular = match &stub.regular {
        Ok(regular) => {
            let extra = if regular.extra_from_w4 {
                "its W-4 Step 4(c) extra"
            } else {
                "the plan's per_check_extra (the stub carries no Step 4(c) line)"
            };
            let mut basis = format!(
                "the check's federal income tax {} less {extra} {}",
                regular.feed.check_total, regular.extra
            );
            if regular.feed.floored {
                basis.push_str(", floored at $0.00");
            }
            if matches!(regular.step, PlanStep::Stepped { .. }) {
                basis.push_str(
                    ", blended with the step-up once the 401(k) deferral reaches its annual \
                     limit",
                );
            }
            Ok((Figure::Money(regular.per_check()), basis))
        }
        Err(why) => Err((why.code(), why.to_string())),
    };
    let extra = match stub.w4_extra {
        Some(a) => Ok((
            Figure::Money(a),
            "the W-4 Step 4(c) extra on the stub".to_string(),
        )),
        None => Err((
            "no_w4_extra",
            "the paystub carries no W-4 Step 4(c) line".into(),
        )),
    };
    [remaining, regular, extra]
}

/// The plan the estimate runs on and the report.
fn check(
    plan: &WithholdingPlan,
    raw: &Value,
    anchor: &Anchor,
    read: ReadYear,
) -> (WithholdingPlan, Value) {
    let stored = [
        Figure::Count(plan.remaining_checks),
        Figure::Money(plan.per_check_regular),
        Figure::Money(plan.per_check_extra),
    ];
    let (derived, stub_view, stub_date, provider, status, note) = match anchor {
        Anchor::Stub {
            provider,
            pulled_on,
            path,
            dto,
            pay_dates,
        } => {
            let read = ReadYear { pay_dates, ..read };
            let stub = derive::stub_plan(dto, read, plan.per_check_extra);
            let view = json!({
                "provider": provider,
                "pay_date": stub.pay_date.map(dates::fmt_iso),
                "pay_frequency": stub.freq_raw,
                "ytd_federal_income_tax": derive::paycheck_ytd_federal(dto).map(Amount::money),
                "ytd_pulled_on": pulled_on,
                "path": path,
            });
            let date = stub.pay_date;
            (
                stub_figures(&stub),
                view,
                date,
                provider.as_str(),
                "checked",
                Value::Null,
            )
        }
        Anchor::Unanchored { status, reason } => (
            [
                Err((*status, reason.clone())),
                Err((*status, reason.clone())),
                Err((*status, reason.clone())),
            ],
            Value::Null,
            None,
            "",
            *status,
            json!(reason),
        ),
    };

    let mut fields = serde_json::Map::new();
    let mut warnings = Vec::new();
    let mut used = stored;
    for (i, path) in [REMAINING, REGULAR, EXTRA].into_iter().enumerate() {
        let outcome = decide(path, stored[i], raw, &derived[i], stub_date, provider);
        used[i] = outcome.used;
        let name = path.rsplit('.').next().expect("dotted path");
        fields.insert(name.to_string(), outcome.json);
        warnings.extend(outcome.warning);
    }
    let [Figure::Count(remaining_checks), Figure::Money(per_check_regular), Figure::Money(per_check_extra)] =
        used
    else {
        unreachable!("each field keeps its own kind");
    };
    let effective = WithholdingPlan {
        remaining_checks,
        per_check_regular,
        per_check_extra,
    };
    let report = json!({
        "status": status,
        "note": note,
        "stub": stub_view,
        "fields": fields,
        "warnings": warnings,
    });
    (effective, report)
}

struct Outcome {
    used: Figure,
    json: Value,
    warning: Option<Value>,
}

/// Decide one field — see the module doc for the rule.
fn decide(
    path: &str,
    plan: Figure,
    raw: &Value,
    derived: &Derived,
    stub_date: Option<Civil>,
    provider: &str,
) -> Outcome {
    let present = provenance::get(raw, path).is_some();
    let trail = provenance::trail(raw, path);
    let plan_from = present.then(|| trail_words(&trail));
    // A stub that states nothing for the field (an ambiguous cycle among
    // them) never calls the plan stale: the plan's figure stands.
    let reason = derived.as_ref().err().map(|(code, _)| *code);
    let (used, origin, status, basis) = match derived {
        Err((_, why)) => (plan, "plan", "not_derived", why.clone()),
        Ok((d, basis)) if !present => (*d, "paystub", "filled", basis.clone()),
        Ok((d, basis)) if *d == plan => (*d, "paystub", "agrees", basis.clone()),
        Ok((d, basis)) => match (&trail, stub_date) {
            (Trail::Sourced(entry), Some(stub)) if recorded_after(&entry.recorded_on, stub) => (
                plan,
                "plan",
                "plan_newer",
                format!(
                    "recorded {}, after the stub's pay date {} — a plan figure newer than \
                     the paystub wins (the stub alone says {}: {basis})",
                    entry.recorded_on,
                    dates::fmt_iso(stub),
                    d.shown()
                ),
            ),
            _ => (*d, "paystub", "stale", basis.clone()),
        },
    };
    let derived_value = derived.as_ref().ok().map(|(d, _)| *d);
    let warning = (status == "stale").then(|| {
        let d = derived_value.expect("a stale field has a stub figure");
        json!({
            "code": STALE,
            "path": path,
            "plan": plan.json(),
            "derived": d.json(),
            "stub_pay_date": stub_date.map(dates::fmt_iso),
            // The settling commands: hand the plan to the pull, or record
            // the plan's figure again (after the stub, so it wins).
            "commands": [
                REFRESH,
                provenance::fix_invocation(path, plan.amount()),
            ],
            "message": stale_message(
                path,
                plan,
                d,
                &basis,
                plan_from.as_deref().unwrap_or_default(),
                stub_date,
                provider,
            ),
        })
    });
    Outcome {
        used,
        json: json!({
            "value": used.json(),
            "origin": origin,
            "status": status,
            "derived": derived_value.map(Figure::json),
            "plan": present.then(|| plan.json()),
            "plan_trail": present.then(|| provenance::trail_value(&trail)),
            "plan_from": plan_from,
            "basis": basis,
            // Why the stub states nothing for the field (`not_derived`): a
            // stable code beside `basis` — the anchor's status, or the
            // stub's own (`ambiguous_cycle`, `no_w4_extra`, …).
            "reason": reason,
        }),
        warning,
    }
}

/// Was a ledger entry recorded after the stub's pay date? An unreadable
/// date cannot show it was.
fn recorded_after(recorded_on: &str, stub: Civil) -> bool {
    dates::parse_iso(recorded_on).is_ok_and(|d| d > stub)
}

/// A plan figure's trail in words.
fn trail_words(trail: &Trail) -> String {
    match trail {
        Trail::Sourced(e) => format!(
            "recorded by hand on {} from {}:{}",
            e.recorded_on,
            e.source.kind.as_str(),
            e.source.reference
        ),
        Trail::Pulled {
            provider, as_of, ..
        } => format!("pulled from {provider} on {as_of}"),
        Trail::Stale { entry, .. } => format!(
            "edited by hand without a trail (its ledger entry, recorded on {}, says {})",
            entry.recorded_on, entry.value
        ),
        Trail::None => "with no recorded source".into(),
    }
}

fn stale_message(
    path: &str,
    plan: Figure,
    derived: Figure,
    basis: &str,
    plan_from: &str,
    stub_date: Option<Civil>,
    provider: &str,
) -> String {
    let date = stub_date.map(dates::fmt_iso).unwrap_or_default();
    let fix = if path == EXTRA {
        format!(
            "If {} is a W-4 change on file that payroll has not applied yet, re-record it with \
             `tax note figure {path}` — a figure recorded after the stub wins until a later \
             paystub disagrees; otherwise `{REFRESH}` hands the plan to the pull, which keeps \
             it current from each new paystub",
            plan.shown()
        )
    } else {
        format!(
            "`{REFRESH}` hands the plan to the pull, which keeps it current from each new \
             paystub; or re-record it with `tax note figure {path}` if {} is meant",
            plan.shown()
        )
    };
    format!(
        "the withholding plan is stale: {path} is {}, {plan_from}, but the {provider} \
         paystub paid {date}, the one federal_withholding_ytd was pulled from, says {}: \
         {basis}. The projection uses {}, because a plan figure wins only when recorded \
         after the stub's pay date. {fix}.",
        plan.shown(),
        derived.shown(),
        derived.shown()
    )
}

#[cfg(test)]
mod tests;
