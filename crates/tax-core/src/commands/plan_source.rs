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
mod tests {
    use super::*;

    fn amt(s: &str) -> Amount {
        Amount::parse(s).unwrap()
    }

    /// A history on a mount that came back and is not UTF-8 is torn, as the
    /// same bytes on a remote are: the store answered.
    #[test]
    fn a_paystub_history_that_is_not_utf8_is_not_a_failed_read() {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::new(crate::drive::Backend::Mount(dir.path().to_path_buf()));
        let path = dir.path().join(paystubs::rel(2026, "insp"));
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, [0xff, 0xfe, 0x00]).unwrap();
        let raw = json!({
            "federal_withholding_ytd": "100.00",
            "pulled": { "federal_withholding_ytd": { "provider": "insp", "as_of": "2026-10-07" } },
        });
        let anchor = find_anchor(&store, 2026, &raw, Amount::parse("100.00").unwrap());
        let Anchor::Unanchored { status, .. } = anchor else {
            panic!("no stub to anchor on");
        };
        assert_eq!(status, "no_paystub_history");
    }

    /// Only the paystub read that failed counts as one: a history that is
    /// not there, or that holds no stub for the figure, is the store's content.
    #[test]
    fn only_a_paystub_history_that_did_not_read_is_a_failed_read() {
        let report =
            |status: &str| PlanSource(json!({ "status": status, "note": "why" })).failed_read();
        assert_eq!(report(UNREADABLE).as_deref(), Some("why"));
        for status in [
            "checked",
            "ytd_not_pulled",
            "no_paystub_history",
            "ytd_not_on_a_paystub",
        ] {
            assert_eq!(report(status), None, "{status}");
        }
        assert_eq!(PlanSource(Value::Null).failed_read(), None);
    }

    /// One bad history costs only itself, as on a remote: the provider beside
    /// it still anchors on its stub.
    #[test]
    fn a_paystub_history_that_is_not_utf8_leaves_the_one_beside_it_readable() {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::new(crate::drive::Backend::Mount(dir.path().to_path_buf()));
        let write = |provider: &str, bytes: &[u8]| {
            let path = dir.path().join(paystubs::rel(2026, provider));
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, bytes).unwrap();
        };
        write("bad", &[0xff, 0xfe, 0x00]);
        write(
            "insp",
            json!({ "schema": paystubs::PAYSTUBS_SCHEMA, "provider": "insp", "year": 2026,
                    "as_of": "2026-10-07", "stubs": [october_stub()] })
            .to_string()
            .as_bytes(),
        );
        let raw = json!({
            "federal_withholding_ytd": "10401.28",
            "pulled": { "federal_withholding_ytd": { "provider": "insp", "as_of": "2026-10-07" } },
        });
        let anchor = find_anchor(&store, 2026, &raw, amt("10401.28"));
        assert!(matches!(anchor, Anchor::Stub { .. }));
    }

    /// The synthetic semimonthly stub (tests/fixtures/README.md) moved to
    /// Oct 5: a $650.08 federal line with a $50 W-4 Step 4(c) extra, its YTD
    /// federal $10,401.28.
    fn october_stub() -> Value {
        let mut dto: Value =
            serde_json::from_str(include_str!("../../tests/fixtures/paycheck/stub-2026.json"))
                .unwrap();
        dto["pay_date"] = json!("2026-10-05");
        dto
    }

    fn history(stubs: &[Value]) -> Value {
        json!({ "schema": paystubs::PAYSTUBS_SCHEMA, "provider": "insp", "year": 2026,
                "as_of": "2026-10-07", "stubs": stubs })
    }

    fn anchored(ytd: &str, stubs: &[Value]) -> Anchor {
        anchor_in(
            &history(stubs),
            amt(ytd),
            "insp".into(),
            "2026-10-07".into(),
            "paystubs/2026/insp.json".into(),
        )
    }

    /// A scenario carrying a hand plan (7 checks × 1,100 + 50) recorded on
    /// `recorded_on`, with the YTD pulled from insp.
    fn scenario(recorded_on: &str) -> Value {
        let entry = |value: &str| {
            json!({ "value": value, "source": { "kind": "owner", "ref": "stated" },
                    "rationale": "the plan as of then", "recorded_on": recorded_on })
        };
        json!({
            "schema": "estimate-scenario/v1",
            "filing_status": "mfj",
            "federal_withholding_ytd": "10401.28",
            "withholding_plan": { "remaining_checks": 7, "per_check_regular": "1100.00",
                                  "per_check_extra": "50" },
            "pulled": { "federal_withholding_ytd": { "provider": "insp", "as_of": "2026-10-07" } },
            "sources": {
                "withholding_plan.remaining_checks": entry("7"),
                "withholding_plan.per_check_regular": entry("1100.00"),
                "withholding_plan.per_check_extra": entry("50"),
            }
        })
    }

    fn plan_of(raw: &Value) -> WithholdingPlan {
        let s: Scenario = serde_json::from_value(raw.clone()).unwrap();
        s.figures.withholding_plan.unwrap()
    }

    fn run(raw: &Value, anchor: &Anchor) -> (WithholdingPlan, Value) {
        let params = Params::load(2026).unwrap();
        let read = ReadYear::new(2026, Some(&params));
        check(&plan_of(raw), raw, anchor, read)
    }

    #[test]
    fn a_stale_hand_plan_older_than_the_stub_is_warned_and_replaced() {
        let raw = scenario("2026-09-05");
        let (plan, report) = run(&raw, &anchored("10401.28", &[october_stub()]));
        // The Oct 5 stub leaves 5 checks (Oct 20 … Dec 20), not the 7 the
        // September plan still says; regular = 650.08 − the W-4's 50.
        assert_eq!(plan.remaining_checks, 5);
        assert_eq!(plan.per_check_regular, amt("600.08"));
        assert_eq!(plan.per_check_extra, amt("50"));
        assert_eq!(report["status"], "checked");
        assert_eq!(report["stub"]["pay_date"], "2026-10-05");
        let checks = &report["fields"]["remaining_checks"];
        assert_eq!(checks["status"], "stale");
        assert_eq!(checks["origin"], "paystub");
        assert_eq!(checks["plan"], 7);
        assert_eq!(checks["derived"], 5);
        assert_eq!(report["fields"]["per_check_extra"]["status"], "agrees");
        let warnings = report["warnings"].as_array().unwrap();
        assert_eq!(warnings.len(), 2, "{warnings:?}");
        let w = &warnings[0];
        assert_eq!(w["code"], STALE);
        assert_eq!(w["path"], REMAINING);
        assert_eq!(w["commands"][0], REFRESH);
        assert!(w["commands"][1]
            .as_str()
            .unwrap()
            .starts_with("tax note figure withholding_plan.remaining_checks --value 7.00"));
        let msg = w["message"].as_str().unwrap();
        for part in [
            "is 7",
            "recorded by hand on 2026-09-05",
            "says 5",
            "2026-10-05",
        ] {
            assert!(msg.contains(part), "{part}: {msg}");
        }
        assert_eq!(warnings[1]["path"], REGULAR);
    }

    #[test]
    fn a_hand_plan_newer_than_the_stub_is_kept() {
        // Recorded Oct 10, after the Oct 5 pay date: the owner knows
        // something the paycheck cannot show yet (a raise of the extra on
        // file). Regular still comes from the stub — it agrees on nothing
        // here, but the hand figure is the newer word.
        let mut raw = scenario("2026-10-10");
        raw["withholding_plan"]["per_check_extra"] = json!("400");
        raw["sources"]["withholding_plan.per_check_extra"]["value"] = json!("400");
        let (plan, report) = run(&raw, &anchored("10401.28", &[october_stub()]));
        assert_eq!(plan.remaining_checks, 7);
        assert_eq!(plan.per_check_regular, amt("1100.00"));
        assert_eq!(plan.per_check_extra, amt("400"));
        for name in ["remaining_checks", "per_check_regular", "per_check_extra"] {
            let f = &report["fields"][name];
            assert_eq!(f["status"], "plan_newer", "{name}: {f}");
            assert_eq!(f["origin"], "plan");
        }
        assert_eq!(
            report["fields"]["per_check_extra"]["derived"]["amount"],
            "50.00"
        );
        assert!(report["warnings"].as_array().unwrap().is_empty());
        // A record ON the pay date is not newer than the stub.
        let raw = scenario("2026-10-05");
        let (plan, _) = run(&raw, &anchored("10401.28", &[october_stub()]));
        assert_eq!(plan.remaining_checks, 5);
    }

    #[test]
    fn untrailed_or_pulled_disagreeing_figures_are_stale_and_absent_ones_fill() {
        // No ledger at all: nothing shows the plan is newer than the stub.
        let mut raw = scenario("2026-09-05");
        raw.as_object_mut().unwrap().remove("sources");
        let (plan, report) = run(&raw, &anchored("10401.28", &[october_stub()]));
        assert_eq!(plan.remaining_checks, 5);
        assert_eq!(
            report["fields"]["remaining_checks"]["plan_from"],
            "with no recorded source"
        );
        // A plan carrying only the dial: the stub fills the rest, silently.
        let mut raw = scenario("2026-09-05");
        raw["withholding_plan"] = json!({ "per_check_extra": "50" });
        raw.as_object_mut().unwrap().remove("sources");
        let (plan, report) = run(&raw, &anchored("10401.28", &[october_stub()]));
        assert_eq!(plan.remaining_checks, 5);
        assert_eq!(plan.per_check_regular, amt("600.08"));
        assert_eq!(report["fields"]["remaining_checks"]["status"], "filled");
        assert!(report["fields"]["remaining_checks"]["plan"].is_null());
        assert!(report["warnings"].as_array().unwrap().is_empty());
    }

    #[test]
    fn the_anchor_is_the_stub_whose_ytd_the_figure_is() {
        // The history holds a newer stub, but the YTD figure is the Oct 5
        // one's: the plan counts from Oct 5, not from the newer check.
        let mut newer = october_stub();
        newer["pay_date"] = json!("2026-10-20");
        newer["ytd"]["federal_income_tax"]["amount"] = json!("11051.36");
        let raw = scenario("2026-09-05");
        let (plan, report) = run(
            &raw,
            &anchored("10401.28", &[october_stub(), newer.clone()]),
        );
        assert_eq!(report["stub"]["pay_date"], "2026-10-05");
        assert_eq!(plan.remaining_checks, 5);
        // A YTD no stored stub shows: the plan stands as written.
        let (plan, report) = run(&raw, &anchored("9999.99", &[october_stub(), newer]));
        assert_eq!(report["status"], "ytd_not_on_a_paystub");
        assert_eq!(plan.remaining_checks, 7);
        assert_eq!(
            report["fields"]["remaining_checks"]["status"],
            "not_derived"
        );
        // The field's reason code is the anchor's status.
        assert_eq!(
            report["fields"]["remaining_checks"]["reason"],
            "ytd_not_on_a_paystub"
        );
        assert!(report["warnings"].as_array().unwrap().is_empty());
    }

    /// A lone stub on the 15th fits the 1st/15th cycle (4 checks left) and
    /// the 15th/last-day cycle (5): it calls no hand count stale. The hand
    /// 4 stands until a second stored stub settles the cycle — an Oct 1 stub
    /// agrees with it, a Sep 30 stub does not.
    #[test]
    fn an_ambiguous_one_stub_cycle_never_calls_the_plan_stale() {
        let mut stub = october_stub();
        stub["pay_date"] = json!("2026-10-15");
        let mut raw = scenario("2026-09-05");
        raw["withholding_plan"]["remaining_checks"] = json!(4);
        raw["sources"]["withholding_plan.remaining_checks"]["value"] = json!("4");

        let (plan, report) = run(&raw, &anchored("10401.28", &[stub.clone()]));
        assert_eq!(plan.remaining_checks, 4);
        let checks = &report["fields"]["remaining_checks"];
        assert_eq!(checks["status"], "not_derived");
        assert_eq!(checks["origin"], "plan");
        assert_eq!(checks["reason"], "ambiguous_cycle");
        assert!(
            checks["basis"]
                .as_str()
                .unwrap()
                .contains("the next paystub settles it"),
            "{checks}"
        );
        assert!(!report["warnings"]
            .as_array()
            .unwrap()
            .iter()
            .any(|w| w["path"] == REMAINING));

        // An Oct 1 stub stored: the 1st/15th cycle — the hand 4 agrees.
        let mut first = october_stub();
        first["pay_date"] = json!("2026-10-01");
        first["ytd"]["federal_income_tax"]["amount"] = json!("9751.20");
        let (plan, report) = run(&raw, &anchored("10401.28", &[first, stub.clone()]));
        assert_eq!(plan.remaining_checks, 4);
        assert_eq!(report["fields"]["remaining_checks"]["status"], "agrees");
        assert!(report["fields"]["remaining_checks"]["reason"].is_null());

        // A Sep 30 stub stored: the 15th/last-day cycle — 5, the 4 is stale.
        let mut last = october_stub();
        last["pay_date"] = json!("2026-09-30");
        last["ytd"]["federal_income_tax"]["amount"] = json!("9751.20");
        let (plan, report) = run(&raw, &anchored("10401.28", &[last, stub]));
        assert_eq!(plan.remaining_checks, 5);
        assert_eq!(report["fields"]["remaining_checks"]["status"], "stale");
    }

    /// The front-loaded 401(k) stub on the 15th with no other stored stub:
    /// the regular figure would be a step blend over a count the stub cannot
    /// state, so a hand per_check_regular (here the blend over 8 checks)
    /// stands — not stale — beside the hand count.
    #[test]
    fn an_ambiguous_count_leaves_a_hand_stepped_regular_standing() {
        let mut stub: Value = serde_json::from_str(include_str!(
            "../../tests/fixtures/paycheck/front-loaded-401k.json"
        ))
        .unwrap();
        stub["pay_date"] = json!("2026-08-15");
        let mut raw = scenario("2026-07-01");
        raw["federal_withholding_ytd"] = json!("24000.00");
        raw["withholding_plan"] = json!({ "remaining_checks": 8, "per_check_regular": "1575.00", "per_check_extra": "0" });
        raw["sources"]["withholding_plan.remaining_checks"]["value"] = json!("8");
        raw["sources"]["withholding_plan.per_check_regular"]["value"] = json!("1575.00");
        raw["sources"]["withholding_plan.per_check_extra"]["value"] = json!("0");
        let (plan, report) = run(&raw, &anchored("24000.00", &[stub]));
        assert_eq!(plan.remaining_checks, 8);
        assert_eq!(plan.per_check_regular, amt("1575.00"));
        for name in ["remaining_checks", "per_check_regular"] {
            let f = &report["fields"][name];
            assert_eq!(f["status"], "not_derived", "{name}: {f}");
            assert_eq!(f["reason"], "ambiguous_cycle", "{name}: {f}");
        }
        assert!(
            report["warnings"].as_array().unwrap().is_empty(),
            "{report}"
        );
    }

    #[test]
    fn a_stub_without_a_w4_extra_keeps_the_plans_extra() {
        let mut stub = october_stub();
        stub.as_object_mut().unwrap().remove("w4");
        let mut raw = scenario("2026-09-05");
        raw["withholding_plan"]["per_check_extra"] = json!("400");
        raw["sources"]["withholding_plan.per_check_extra"]["value"] = json!("400");
        let (plan, report) = run(&raw, &anchored("10401.28", &[stub]));
        // Regular is the federal line less the plan's own extra.
        assert_eq!(plan.per_check_extra, amt("400"));
        assert_eq!(plan.per_check_regular, amt("250.08"));
        assert_eq!(report["fields"]["per_check_extra"]["status"], "not_derived");
        assert_eq!(
            report["fields"]["per_check_extra"]["basis"],
            "the paystub carries no W-4 Step 4(c) line"
        );
    }
}
