//! `tax estimate --json`, as a function: read the year's scenario and the
//! captures beside it from the data root, run the engine, and build the
//! `tax-estimate/v1` DTO the predecessor CLI printed. Ported from the
//! predecessor's `commands/estimate.rs` default mode, with its `--split`
//! mode as [`split`]; the other modes (`--history`, `--changes`, `--why`,
//! `--income`, `--compare`, `--sale-compare`) and the snapshot record are
//! not ported yet.
//!
//! Every input is the data root and two arguments: the tax year and the
//! date the estimate is evaluated as of. The predecessor's "today" (the
//! `TAX_TODAY` clock seam) is that same `as_of` here.

use serde_json::{json, Value};

use super::estimate_dto::{core_payload, ordinary_bands, Core};
use crate::error::CliError;
use crate::estimate::amount::{percent, Amount, Rate};
use crate::estimate::params::Params;
use crate::estimate::retirement;
use crate::estimate::scenario::Scenario;
use crate::estimate::split::LadderTop;
use crate::estimate::{compute_as, Estimate, SplitAnalysis};
use crate::facts;
use crate::store::Store;

/// The schema tag of the DTO [`estimate`] returns.
pub const SCHEMA: &str = "tax-estimate/v1";

/// The schema tag of the DTO [`split`] returns.
pub const SPLIT_SCHEMA: &str = "tax-filing-status/v1";

/// The year's estimate DTO, as `tax estimate --json --year <year> --as-of
/// <as_of>` printed it (with `schema` first). `as_of` must be an ISO date.
pub fn estimate(store: &Store, year: u16, as_of: &str) -> Result<Value, CliError> {
    let as_of = super::as_of_arg(Some(as_of))?;
    let as_of = as_of.as_str();
    let params = Params::load(year)?;
    // Notes of earlier reads through this store are not this estimate's.
    store.take_notes();
    super::estimate_scenario::prefetch(store, year);
    // Every analysis below runs on the PROJECTED copy: the stored rental
    // worksheet (the year-to-date actuals) plus the rest of the year
    // (`commands::rental_projection`). The withholding plan is the checked
    // one (`commands::estimate_scenario`).
    let (projected, base) = super::rental_projection::load(store, year, as_of, true)?;
    let super::estimate_scenario::EstimateScenario {
        raw: raw_scenario,
        shown: scenario_path,
        plan_source,
        projections,
        ..
    } = base;
    let super::rental_projection::Projected {
        scenario,
        report: rental_projection,
        rental_patch,
        ..
    } = projected;

    // The standard analysis bundle. The year's captured trades, with the
    // adjacent years' captures as their lot history, ride in so the bundle
    // can compute the realized-gains analysis; a missing capture is an empty
    // slice.
    let captured_trades = crate::trades::read_with_history(store, year)?;
    let crate::estimate::Analyses {
        estimate,
        next_dollar: nd,
        bunching: b,
        retirement: rh,
        ma: ma_est,
        realized,
        ..
    } = crate::estimate::analyses(&params, &scenario, as_of, year, &captured_trades, None);

    // The core estimate (what a snapshot records) before the side analyses
    // below join it.
    let mut payload = core_payload(&Core {
        estimate: &estimate,
        ma: ma_est.as_ref(),
        year,
        scenario_path: &scenario_path,
        rental_patch: &rental_patch,
        rental_projection,
        plan_source: &plan_source,
        scenario: &scenario,
        raw: &raw_scenario,
        projections: &projections,
    });

    // Bunching: when the standard deduction wins, would concentrating two years
    // of charitable giving into one make itemizing pay? (valued at the marginal
    // ordinary rate inside the bundle).
    payload["deduction"]["bunching"] = json!({
        "headroom": b.headroom.money(),
        "bunchable_charitable": b.bunchable_charitable.money(),
        "bunched_itemized": b.bunched_itemized.money(),
        "suggested": b.suggested,
        "two_year_saving": b.two_year_saving.money(),
    });

    // Next-dollar rates by income character — the asset-location numbers
    // (what another dollar of interest vs LT gain vs muni interest costs),
    // finite-differenced through the whole engine. Informational.
    payload["next_dollar"] = json!({
        "probe": nd.probe.money(),
        "method": nd.method,
        "rates": nd
            .rates
            .iter()
            .map(|r| {
                json!({
                    "character": r.character,
                    "label": r.label,
                    "note": r.note.as_deref(),
                    "rate": percent(r.rate),
                    "rate_decimal": r.rate.to_string(),
                    "tax_on_probe": r.tax_on_probe.money(),
                })
            })
            .collect::<Vec<_>>(),
    });

    // Tax-advantaged contribution headroom (401(k)/HSA room left, valued at the
    // marginal rate) — informational, does not change the tax above.
    payload["retirement"] = json!({
        "total_remaining": rh.total_remaining.money(),
        "total_tax_saving": rh.total_tax_saving.money(),
        "accounts": rh
            .accounts
            .iter()
            .map(|a| {
                json!({
                    "account": a.account.as_str(),
                    "limit": a.limit.money(),
                    "contributed": a.contributed.money(),
                    "remaining": a.remaining.money(),
                    "deductible_remaining": a.deductible_remaining.money(),
                    "tax_saving_if_maxed": a.tax_saving_if_maxed.money(),
                    "note": a.note,
                })
            })
            .collect::<Vec<_>>(),
    });
    // Saved gains repriced from the stored trades, checked; `Ok(None)` when
    // nothing is trade-stamped.
    let replay = crate::estimate::reprice_from_trades(
        &params,
        &scenario,
        &estimate,
        &captured_trades,
        realized.as_ref(),
    );
    // Realized gains from captured trades, from the bundle: present only when
    // a trades capture exists for the year. Figures only — the analysis's own
    // warnings join the top-level `warnings[]` below, the same split the MA
    // layer uses. This block is a CROSS-CHECK of the scenario's
    // `short_term_gains` (which the tax math above reads); it does not feed
    // the totals directly.
    if let Some(r) = &realized {
        payload["realized"] = json!({
            "short_term": r.short_term.money(),
            "long_term": r.long_term.money(),
            "trades": r.trades,
            "matched_pairs": r.matched_pairs,
            "unmatched_closes": r.unmatched_closes,
            "excluded_cash_flow": r.excluded_cash_flow.money(),
            "open_cost_basis": r.open_cost_basis.money(),
            "unresolved_options": r.unresolved_options.money(),
            "unresolved_option_lots": r.unresolved_option_lots,
            "wash_sales": super::export::wash_json(&r.wash_sales),
            "section_1256": super::export::section_1256_json(r),
            "skipped_invalid": r.skipped_invalid,
            "sign_violations": r.sign_violations,
            "providers": r.providers,
            "books": r.providers.iter().map(|b| json!({
                "book": b,
                "label": r.label(b),
            })).collect::<Vec<_>>(),
            "open_lots": r.open_lots.len(),
            "phantom_lots": phantom_lots_json(r),
            "transfers": r.transfers.iter().chain(&r.unmatched_incoming).map(|t| json!({
                "symbol": t.symbol,
                "quantity": crate::estimate::realized::fmt_qty(t.quantity),
                "from": t.from,
                "from_label": t.from.as_deref().map(|b| r.label(b)),
                "sent": t.sent,
                "to": t.to,
                "to_label": t.to.as_deref().map(|b| r.label(b)),
                "received": t.received,
                "found": t.found.label(),
                "basis": t.basis.money(),
                "lots": t.lots,
                "uncovered": crate::estimate::realized::fmt_qty(t.uncovered),
            })).collect::<Vec<_>>(),
            "transfer_fees": r.transfer_fees.iter().map(|f| json!({
                "provider": f.provider,
                "label": r.label(&f.provider),
                "date": f.date,
                "amount": f.amount.money(),
            })).collect::<Vec<_>>(),
            "sheltered_rows": r.sheltered_rows,
            "unstamped_rows": r.unstamped_rows,
            "history": r.history.iter().map(|h| json!({
                "provider": crate::accounts::split(&h.provider).0,
                "book": h.provider,
                "label": r.label(&h.provider),
                "from_year": h.from_year,
                "missing_year": h.gap.map(|g| g.year),
                "missing_unreadable": h.gap.map(|g| g.cause == crate::estimate::realized::GapCause::Unreadable),
                "prior_lots_closed": h.prior_lots_closed,
                "unmatched_closes": h.unmatched_closes,
                "next_year_openings": h.later_openings,
                "next_year": h.next_year.map(|n| n.label()),
                "holdings_as_of": h.holdings_as_of,
                "phantom_symbols": h.phantom.symbols,
                "phantom_quantity": crate::estimate::realized::fmt_qty(h.phantom.quantity),
                "phantom_basis": h.phantom.basis.money(),
                "feed_gaps": h.feed_gaps.iter().map(|g| json!({
                    "year": g.year,
                    "feeds": g.feeds,
                })).collect::<Vec<_>>(),
                "unverified_symbols": h.unverified.as_ref().map(|u| u.symbols),
                "unverified_reasons": h.unverified.as_ref().map(|u| {
                    u.reasons.iter().map(|r| r.label()).collect::<Vec<_>>()
                }),
            })).collect::<Vec<_>>(),
        });
        // Beside `sheltered_rows`: the 529 education accounts' rows, left out
        // of the figure and the wash pass alike (outside the block's macro,
        // which is at serde_json's recursion limit).
        payload["realized"]["education_rows"] = json!(r.education_rows);
        // Beside each history entry's `missing_unreadable`: the gap year's
        // capture was taken on or before its year's last day
        // (`GapCause::TakenEarly`).
        if let Some(entries) = payload["realized"]["history"].as_array_mut() {
            for (entry, h) in entries.iter_mut().zip(&r.history) {
                entry["missing_stale"] = json!(h
                    .gap
                    .map(|g| g.cause == crate::estimate::realized::GapCause::TakenEarly));
            }
        }
        payload["realized"]["splits"] = json!(splits_json(r));
        if let Ok(Some(repriced)) = &replay {
            payload["realized"]["recalculation"] = json!({
                "federal_tax": repriced.total_liability.money(),
                "balance_signed": repriced.balance.money(),
                "balance_change": (repriced.balance - estimate.balance).money(),
            });
        }
        // Added in tax-engine, beside the predecessor's fields: the figure by
        // the month of each sale and by book and symbol.
        payload["realized"]["by_month"] = json!(by_month_json(r, year));
        payload["realized"]["breakdown"] = json!(breakdown_json(r));
    }
    // Whether `--split` has a per-spouse `filing_split` to compare.
    payload["has_filing_split"] = json!(scenario.filing_split.is_some());

    // Added in tax-engine, beside the predecessor's totals: the wages and
    // withholding line by line, each employer named where a pull and the
    // registry say which. A registry that does not read names none.
    let entities = store.load_entities().unwrap_or_default();
    payload["income"]["wages_by_source"] = json!(super::wages_by_source::wages_by_source(
        &scenario,
        &payload["provenance"],
        &entities
    ));
    // Box 3 beside them, per earner: recorded or null, never guessed.
    payload["income"]["social_security_wages"] = json!(
        super::wages_by_source::social_security_wages(&scenario, &payload["provenance"])
    );

    // What the household facts store says the scenario should hold — read,
    // never applied: an implied figure carries the `tax note figure` command
    // that records it. A facts store that does not read is a note here, not
    // a failed estimate.
    payload["facts"] = facts_view(store, year, as_of, &scenario);
    // Warnings sit last in the DTO so the text renderer ends on them.
    payload["warnings"] = warnings(&estimate);
    if let (Err(reason), Some(arr)) = (replay, payload["warnings"].as_array_mut()) {
        arr.push(json!({"code":"trade_replay_unavailable", "message":format!("Cannot reprice saved gains from stored trades. {reason}")}));
    }
    // The headroom ran in the command (not the engine), so the engine's
    // `note_pending` can't reach it — surface the pending-param warning here when
    // the pending 401(k) limit actually moved a published figure (a 401(k) account
    // was emitted), keeping the DTO's provenance contract uniform.
    if rh
        .accounts
        .iter()
        .any(|a| a.account == retirement::Account::Traditional401k)
    {
        if let Some((code, message)) = params
            .elective_deferral_401k
            .pending_warning("elective_deferral_401k")
        {
            if let Some(arr) = payload["warnings"].as_array_mut() {
                arr.push(json!({ "code": code, "message": message }));
            }
        }
    }
    // The MA layer's own warnings (v0 scope, excluded rental loss), plus — same
    // provenance contract as above — the surtax threshold's pending citation,
    // surfaced only when the threshold actually bound a published number.
    if let Some(m) = &ma_est {
        if let Some(arr) = payload["warnings"].as_array_mut() {
            for w in &m.warnings {
                arr.push(json!({ "code": w.code, "message": w.message }));
            }
            if m.surtax_applies {
                if let Some((code, message)) = params
                    .ma
                    .value
                    .surtax_threshold
                    .pending_warning("ma_surtax_threshold")
                {
                    arr.push(json!({ "code": code, "message": message }));
                }
            }
        }
    }
    // The realized analysis's own warnings (wash sales not modeled, unmatched
    // closes excluded, scope, scenario divergence) — same contract as the MA
    // layer: the engine names them, the command only surfaces them.
    if let Some(r) = &realized {
        if let Some(arr) = payload["warnings"].as_array_mut() {
            for w in &r.warnings {
                arr.push(json!({ "code": w.code, "message": w.message }));
            }
        }
    }
    // A file by year that a closed entity's login keeps: the open one's share is in no
    // figure. A registry that does not read is its own check's (`tax doctor`).
    let missing = store.load_entities().and_then(|entities| {
        if let Some(arr) = payload["warnings"].as_array_mut() {
            arr.extend(investment_coverage(&entities));
        }
        crate::capture_store::missing(store, &entities, Some(year), as_of)
    });
    let missing = match missing {
        Ok(missing) => crate::capture_store::missing_warning(year, &missing),
        Err(e) => Some(json!({
            "code": "captures_not_checked",
            "message": format!("whether a capture is another login's could not be told: {e}"),
        })),
    };
    if let (Some(w), Some(arr)) = (missing, payload["warnings"].as_array_mut()) {
        arr.push(w);
    }
    // A plan field the paystub replaced (`withholding_plan_stale`).
    if let Some(arr) = payload["warnings"].as_array_mut() {
        arr.extend(plan_source.warnings());
    }
    // A conversion or distribution against basis is taxed pro rata against
    // line 6, so a captured account of unknown type could be a traditional
    // IRA the line is missing (`ira_account_type_unknown`). The captures are
    // read in the command layer, and only for such a person.
    let sharing: Vec<retirement::IraOwner> = estimate
        .ira_8606
        .iter()
        .filter(|f| f.shares_basis)
        .map(|f| f.owner)
        .collect();
    let ira_checks = super::ira_fill::estimate_warning(store, &raw_scenario, year, as_of, &sharing);
    if let Some(arr) = payload["warnings"].as_array_mut() {
        arr.extend(ira_checks);
    }
    // The year's income captures, read once and only for the two checks
    // that need them: tax-exempt interest whose private-activity share the
    // fund catalog does not hold (only for a figure the pull owns), named in
    // the AMT block with the AMT at its upper bound; and the realized gains'
    // sales of shares a return of capital was paid on.
    let wants_private_activity = estimate.tax_exempt_interest.is_positive()
        && !figure_owned(&raw_scenario, PRIVATE_ACTIVITY_FIELD);
    // A failed or torn read is named by both checks: the AMT check in
    // `amt_private_activity_not_checked`, the realized gains in
    // `realized_return_of_capital`.
    let income = if wants_private_activity || realized.is_some() {
        match crate::income::read_captures(store, year) {
            Ok((stored, torn)) => IncomeCaptures {
                stored,
                torn,
                error: None,
            },
            Err(e) => IncomeCaptures {
                error: Some(e.to_string()),
                ..IncomeCaptures::default()
            },
        }
    } else {
        IncomeCaptures::default()
    };
    if wants_private_activity {
        let mut unread: Vec<String> = income.error.iter().cloned().collect();
        unread.extend(income.torn.iter().map(|t| match &t.other_login {
            // Left out on purpose, with its own reason and remedy.
            Some((_, why)) => why.clone(),
            None => format!(
                "`{}` does not read (it does not parse, or it is under another version of its \
                 schema): take it again with `tax pull --year {year} --only income --provider {} \
                 --force`",
                crate::income::rel(year, &t.provider),
                t.provider
            ),
        }));
        match private_activity_unknown(&income.stored, &params, &scenario, &estimate, as_of) {
            Ok(Some((block, warning))) => {
                payload["amt"]["private_activity_unknown"] = block;
                if let Some(arr) = payload["warnings"].as_array_mut() {
                    arr.push(warning);
                }
            }
            Ok(None) => {}
            Err(problems) => unread.extend(problems),
        }
        // The browser has only `warnings[]`: a capture the check could not
        // read is named there, never read as no private-activity interest.
        if !unread.is_empty() {
            if let Some(arr) = payload["warnings"].as_array_mut() {
                arr.push(json!({
                    "code": "amt_private_activity_not_checked",
                    "message": format!(
                        "the year's tax-exempt interest could not all be checked for a \
                         private-activity share (an AMT preference, § 57(a)(5)): {}. Record the \
                         1099-DIV box 13 figure by hand (`tax note figure {PRIVATE_ACTIVITY_FIELD}`) \
                         if there is one",
                        unread.join("; ")
                    ),
                }));
            }
        }
    }
    if let Some(r) = &realized {
        if let Some((block, warning)) = realized_return_of_capital(store, year, &income, r) {
            payload["realized"]["return_of_capital"] = block;
            if let (Some(warning), Some(arr)) = (warning, payload["warnings"].as_array_mut()) {
                arr.push(warning);
            }
        }
    }
    let not_ported = not_ported_warning(&payload["rental_projection"]);
    if let Some(arr) = payload["warnings"].as_array_mut() {
        arr.extend(not_ported);
        left_out_warnings(store, arr);
    }

    Ok(with_schema(SCHEMA, payload))
}

/// The `rental_projection_not_ported` warning, when the rental projection
/// reports `not_ported`: the totals then run on the worksheet as entered,
/// where the predecessor projected the rest of the year, so the figure
/// differs from the predecessor's and `warnings` says so.
fn not_ported_warning(report: &Value) -> Option<Value> {
    (report["status"] == super::rental_projection::NOT_PORTED).then(|| {
        json!({
            "code": "rental_projection_not_ported",
            "message": report["notes"][0].as_str().unwrap_or("the rental projection is not ported"),
        })
    })
}

/// What the readers left out and why ([`Store::take_notes`]), as
/// `capture_left_out` warnings: the predecessor printed these to stderr,
/// and the portal has none. A note another warning already carries word for
/// word (an unread capture of another login's) is not repeated.
fn left_out_warnings(store: &Store, warnings: &mut Vec<Value>) {
    for note in store.take_notes() {
        let said = warnings.iter().any(|w| {
            w["message"]
                .as_str()
                .is_some_and(|m| m.contains(note.as_str()))
        });
        if !said {
            warnings.push(json!({ "code": "capture_left_out", "message": note }));
        }
    }
}

/// The filing-status comparison, as `tax estimate --json --split --year
/// <year> --as-of <as_of>` printed it: one joint return over the summed
/// figures against two separate returns, one per spouse of the scenario's
/// `filing_split`.
pub fn split(store: &Store, year: u16, as_of: &str) -> Result<Value, CliError> {
    let as_of = super::as_of_arg(Some(as_of))?;
    let as_of = as_of.as_str();
    let params = Params::load(year)?;
    // Notes from before this computation are not its own.
    store.take_notes();
    let (projected, _base) = super::rental_projection::load(store, year, as_of, true)?;
    let analysis = SplitAnalysis::of(&params, &projected.scenario, as_of)?;
    let mut payload = dto_split(&analysis, year, as_of);
    if let Some(caveats) = payload["caveats"].as_array_mut() {
        caveats.extend(not_ported_warning(&projected.report));
        // A capture a reader left out is named here, as the estimate names
        // it in `warnings`: the browser has no stderr.
        left_out_warnings(store, caveats);
    }
    payload["rental_projection"] = projected.report;
    Ok(with_schema(SPLIT_SCHEMA, payload))
}

/// `payload` with `"schema"` as its first key, as the predecessor's output
/// envelope printed it.
fn with_schema(schema: &str, payload: Value) -> Value {
    let mut out = serde_json::Map::new();
    out.insert("schema".into(), json!(schema));
    if let Value::Object(map) = payload {
        out.extend(map);
    }
    Value::Object(out)
}

/// The AMT preference figure the income fill prices from the fund catalog.
const PRIVATE_ACTIVITY_FIELD: &str = "private_activity_bond_interest";

/// Does a figure the owner stands behind hold `field` — a recorded source
/// (`tax note figure`), or a value at the top level or in a spouse block
/// that no pull stamp claims? A pull-owned or absent figure is not.
fn figure_owned(raw: &Value, field: &str) -> bool {
    if raw.pointer(&format!("/sources/{field}")).is_some() {
        return true;
    }
    let stamped = |key: &str| raw.get("pulled").and_then(|p| p.get(key)).is_some();
    let top = raw.get(field).is_some() && !stamped(field);
    // The scenario's spouse blocks (`FilingSplit`).
    let spouse = ["spouse_a", "spouse_b"].into_iter().any(|side| {
        raw.pointer(&format!("/filing_split/{side}/{field}"))
            .is_some()
            && !stamped(&format!("filing_split.{side}.{field}"))
    });
    top || spouse
}

/// The AMT block's `private_activity_unknown` and its warning: the year's
/// tax-exempt interest the income captures show paid by a fund whose
/// private-activity share the fund catalog does not hold, or by no symbol
/// (§ 57(a)(5); `estimate::private_activity`), each named, with the AMT
/// recomputed counting all of it as preference — the most it could be.
/// `Ok(None)` when there is none; `Err` with the problems when the captures
/// do not add up, which the caller names. The caller asks only for a return with tax-exempt interest
/// whose `private_activity_bond_interest` no owner's figure holds (the filed
/// 1099-DIV's box 13 beats the catalog).
fn private_activity_unknown(
    stored: &[Value],
    params: &Params,
    scenario: &Scenario,
    estimate: &Estimate,
    as_of: &str,
) -> Result<Option<(Value, Value)>, Vec<String>> {
    const FIELD: &str = PRIVATE_ACTIVITY_FIELD;
    let snapshots: Vec<&Value> = stored.iter().collect();
    if snapshots.is_empty() {
        return Ok(None);
    }
    let (summed, _) = crate::income::analyze(&snapshots)?;
    let private_activity = crate::income::private_activity_of(&summed);
    let unknown = private_activity.unknown();
    if !unknown.is_positive() {
        return Ok(None);
    }
    let mut figures = scenario.effective_figures().into_owned();
    figures.private_activity_bond_interest += unknown;
    let bound = compute_as(params, &figures, estimate.filing_status, as_of);
    let named = private_activity.unknown_named();
    let consequence = if bound.amt.amt == estimate.amt.amt {
        format!(
            "counting all of it as preference leaves the AMT at {}",
            estimate.amt.amt.money()
        )
    } else {
        format!(
            "counting all of it as preference, the AMT would be {} instead of {}",
            bound.amt.amt.money(),
            estimate.amt.amt.money()
        )
    };
    let message = format!(
        "{} of tax-exempt interest has no published private-activity share in the fund \
         catalog: {}. The share is unknown, not zero, and the AMT counts none of it \
         (§ 57(a)(5)); {consequence}. The 1099-DIV's box 13 (1099-INT box 9) states the \
         private activity part: `tax note figure {FIELD}` records it",
        unknown.money(),
        named.join(", ")
    );
    // The block's own dollars are the part of unknown share, not the year's
    // `tax_exempt_interest`; its prose is the warning's alone.
    let block = json!({
        "unknown_amount": unknown.money(),
        "named": named,
        "funds": crate::estimate::private_activity::value(&private_activity)["funds"],
        "amt_if_all_preference": bound.amt.amt.money(),
    });
    let warning = json!({ "code": "amt_private_activity_unknown", "message": message });
    Ok(Some((block, warning)))
}

/// The year's income captures, read once for the checks that need them:
/// the readable ones, the providers whose capture is torn, and the read's
/// error when the year could not be listed.
#[derive(Default)]
struct IncomeCaptures {
    stored: Vec<Value>,
    torn: Vec<crate::capture_store::Unread>,
    error: Option<String>,
}

/// The realized block's `return_of_capital` and its
/// `realized_return_of_capital` warning: the taxpayers' return of capital for
/// the year (`estimate::return_of_capital`), the year's sales of shares held
/// when one was paid (whose trade-price basis it does not lower), and the
/// broker's basis checked in the positions captures that bracket each
/// payment. An income capture that does not read is named in `unread` and
/// the warning, since a return of capital it holds goes unchecked. `None`
/// when the captures read and hold no return of capital; the warning is
/// `None` when nothing needs naming.
fn realized_return_of_capital(
    store: &Store,
    year: u16,
    income: &IncomeCaptures,
    realized: &crate::estimate::realized::RealizedYtd,
) -> Option<(Value, Option<Value>)> {
    use crate::estimate::return_of_capital::{self as roc, Outcome};
    let read = match &income.error {
        Some(e) => Err(e.as_str()),
        None => Ok((income.stored.as_slice(), income.torn.as_slice())),
    };
    let (_, rows, mut unread) = crate::income::return_of_capital_read(
        year,
        read,
        false,
        "a return of capital there is not checked against the realized sales",
    );
    let (payments, no_symbol) = roc::payments(&rows);
    if payments.is_empty() && no_symbol.is_empty() && unread.is_empty() {
        return None;
    }
    let sold = roc::sold_across(&payments, &realized.pairs);
    let mut sentences: Vec<String> = unread.iter().map(|u| capitalized(&u.sentence)).collect();
    sentences.extend(roc::sold_note(&sold));
    let read = crate::positions::return_of_capital_checks(store, year, &payments);
    sentences.extend(read.unread.iter().map(|u| capitalized(&u.sentence)));
    unread.extend(read.unread);
    let checks = read.checks;
    let unmoved: Vec<String> = checks
        .iter()
        .filter(|c| matches!(c.outcome, Outcome::NotMoved { .. }))
        .map(|c| format!("{} at {}", c.payment.symbol, c.payment.provider))
        .collect();
    if !unmoved.is_empty() {
        sentences.push(format!(
            "The broker's basis did not fall after the return of capital on {}: a sale of \
             those shares would report the same understated gain on its 1099-B \
             (`tax holdings` names each lot)",
            unmoved.join(", ")
        ));
    }
    let mut block = roc::value(&checks, &no_symbol, &unread);
    block["sold"] = roc::sold_value(&sold);
    let warning = (!sentences.is_empty())
        .then(|| json!({ "code": "realized_return_of_capital", "message": sentences.join(". ") }));
    Some((block, warning))
}

/// `s` with its first letter upper-cased, to open a warning's sentence.
fn capitalized(s: &str) -> String {
    let mut chars = s.chars();
    chars.next().map_or_else(String::new, |first| {
        first.to_uppercase().chain(chars).collect()
    })
}

/// The estimate's `facts` block: the implications of the household facts
/// that concern the scenario (implied figures, fields to check), whether
/// satisfied or not, and the count that needs action.
fn facts_view(store: &Store, year: u16, as_of: &str, scenario: &Scenario) -> Value {
    facts::for_year(store, year, as_of, Some(scenario)).block(|i| i.concerns_scenario())
}

/// `realized.by_month`: every month of the year, January first, as
/// decimal strings ([`crate::estimate::realized::by_month`]).
fn by_month_json(r: &crate::estimate::realized::RealizedYtd, year: u16) -> Vec<Value> {
    crate::estimate::realized::by_month(r, year)
        .into_iter()
        .map(|m| {
            json!({
                "month": m.month,
                "short_term": m.short_term.money().amount,
                "long_term": m.long_term.money().amount,
                "wash_disallowed": m.wash_disallowed.money().amount,
            })
        })
        .collect()
}

/// `realized.breakdown`: each book's sales and each symbol's in it
/// ([`crate::estimate::realized::breakdown`]), as decimal strings.
fn breakdown_json(r: &crate::estimate::realized::RealizedYtd) -> Vec<Value> {
    use crate::estimate::realized::{ByTerm, Sales};
    let sales = |s: &Sales| {
        json!({
            "proceeds": s.proceeds.money().amount,
            "cost_basis": s.cost_basis.money().amount,
            "gain": s.gain.money().amount,
            "wash_disallowed": s.wash_disallowed.money().amount,
            "loss_deferred": s.loss_deferred.money().amount,
        })
    };
    // `head`'s keys first, then the three parts.
    let by_term = |mut head: Value, t: &ByTerm| {
        let parts = json!({
            "short_term": sales(&t.short_term),
            "long_term": sales(&t.long_term),
            "section_1256": t.section_1256.as_ref().map(|s| {
                let mut v = sales(&s.sales);
                v["short_term_gain"] = json!(s.short_term_gain.money().amount);
                v["long_term_gain"] = json!(s.long_term_gain.money().amount);
                v
            }),
        });
        if let (Some(head), Value::Object(parts)) = (head.as_object_mut(), parts) {
            head.extend(parts);
        }
        head
    };
    crate::estimate::realized::breakdown(r)
        .iter()
        .map(|b| {
            let mut v = by_term(
                json!({ "book": b.book, "label": r.label(&b.book) }),
                &b.totals,
            );
            v["symbols"] = json!(b
                .symbols
                .iter()
                .map(|s| by_term(json!({ "symbol": s.symbol }), &s.sales))
                .collect::<Vec<_>>());
            v
        })
        .collect()
}

/// `realized.splits`: each split the books' rows carried, as the engine
/// applied it (the predecessor's docs/estimation.md, "Splits").
fn splits_json(r: &crate::estimate::realized::RealizedYtd) -> Vec<Value> {
    use crate::estimate::realized::fmt_qty;
    r.splits
        .iter()
        .map(|s| {
            json!({
                "book": s.book,
                "label": r.label(&s.book),
                "date": s.date,
                "symbol": s.symbol,
                "from_symbol": s.from_symbol,
                "ratio": s.ratio.map(|q| json!({ "new": q.new, "old": q.old })),
                "ratio_derived": s.derived,
                "held_before": fmt_qty(s.held_before),
                "removed": s.removed.map(fmt_qty),
                "fraction_sold": fmt_qty(s.fraction),
                "cash_in_lieu": s.cash_in_lieu.money(),
                "options": s.options.iter().map(|o| json!({
                    "from": o.from,
                    "to": o.to,
                    "ratio": { "new": o.ratio.new, "old": o.ratio.old },
                })).collect::<Vec<_>>(),
                "problems": s.problems,
            })
        })
        .collect()
}

/// The carried lots gone by the year start (`realized.phantom_lots`): the
/// count and totals, each class (with whether it leaves a question the
/// captures cannot answer, `asks`, and its text-view `summary`), the lots
/// grouped by symbol (largest
/// basis first) and every lot with its book. A long lot's basis is its
/// cost, a short's its proceeds (negative); the totals keep them apart.
fn phantom_lots_json(r: &crate::estimate::realized::RealizedYtd) -> Value {
    use crate::estimate::realized::{fmt_qty, phantom_classes, phantom_groups, PhantomSum};
    let sum_json = |s: &PhantomSum| {
        json!({
            "lots": s.lots,
            "symbols": s.symbols,
            "quantity": fmt_qty(s.quantity),
            "long_basis": s.long_basis.money(),
            "short_basis": s.short_basis.money(),
        })
    };
    let all = PhantomSum::of(&r.phantom_lots);
    let mut v = json!({
        "count": all.lots,
        "asking": r.phantom_lots.iter().filter(|l| l.class.asks()).count(),
        "symbols": all.symbols,
        "quantity": fmt_qty(all.quantity),
        "long_basis": all.long_basis.money(),
        "short_basis": all.short_basis.money(),
    });
    v["classes"] = phantom_classes(&r.phantom_lots)
        .iter()
        .map(|(class, s)| {
            let mut c = sum_json(s);
            c["class"] = json!(class.label());
            c["asks"] = json!(class.asks());
            c["summary"] = json!(class.summary());
            c
        })
        .collect();
    v["by_symbol"] = phantom_groups(&r.phantom_lots)
        .iter()
        .map(|g| {
            json!({
                "symbol": g.symbol,
                "short": g.short,
                "class": g.class.label(),
                "lots": g.lots,
                "quantity": fmt_qty(g.quantity),
                "basis": g.basis.money(),
                "opened_from": g.opened_from,
                "opened_to": g.opened_to,
                "expires": g.expires,
                "books": g.books.iter().map(|b| json!({
                    "book": b,
                    "label": r.label(b),
                })).collect::<Vec<_>>(),
            })
        })
        .collect();
    v["lots"] = r
        .phantom_lots
        .iter()
        .map(|l| {
            json!({
                "provider": crate::accounts::split(&l.provider).0,
                "book": l.provider,
                "label": r.label(&l.provider),
                "symbol": l.symbol,
                "short": l.short,
                "opened": l.opened,
                "quantity": fmt_qty(l.quantity),
                "basis": l.basis.money(),
                "expires": l.expires,
                "class": l.class.label(),
                "feed_gap_years": l.feed_gap_years,
            })
        })
        .collect();
    v
}

/// A balance feed alone says nothing about realized gains. Unlinked figures
/// are household totals and cannot prove coverage of a particular broker.
fn investment_coverage(entities: &[crate::store::Entity]) -> Vec<Value> {
    let mut warnings = Vec::new();
    for entity in entities {
        let Some(cli) = entity.source_cli.as_deref() else {
            continue;
        };
        if entity.lifecycle() == crate::store::EntityStatus::Closed {
            continue;
        }
        let expects = |form: &str| {
            entity.expected_forms.iter().any(|f| {
                f.eq_ignore_ascii_case(form)
                    || (entity.kind == "brokerage" && f.eq_ignore_ascii_case("1099"))
            })
        };
        let mut missing = Vec::new();
        let missing_sales = expects("1099-B") && crate::trades::source_for(cli).is_none();
        if missing_sales {
            missing.push("realized gains and losses after wash sales");
        }
        let income = crate::income::source_for(cli);
        if expects("1099-DIV") && !income.is_some_and(|source| source.dividends) {
            missing.push("dividends");
        }
        if expects("1099-INT") && !income.is_some_and(|source| source.interest) {
            missing.push("interest");
        }
        if !missing.is_empty() {
            let harvest = if missing_sales {
                " Harvest activity amounts alone do not establish losses."
            } else {
                ""
            };
            warnings.push(json!({
                "code": "investment_capture_gap",
                "provider": cli,
                "missing": missing,
                "message": format!("{} ({cli}) has no automatic capture for {}. Compare tax reports with any amounts already included in the scenario.{harvest}", entity.name, missing.join(", ")),
            }));
        }
    }
    warnings
}

fn warnings(e: &Estimate) -> Value {
    Value::Array(
        e.warnings
            .iter()
            .map(|w| json!({ "code": w.code, "message": w.message }))
            .collect(),
    )
}

/// One return's headline figures for the filing-status comparison, carrying
/// that return's own engine `warnings[]` — the split DTO renders the engine's
/// advisories per return rather than substituting a reduced set (a spouse's
/// `student_loan_interest_barred`, a pending-parameter note, the Additional-
/// Medicare-not-withheld or Schedule-E caveats are all per-return).
fn split_return(e: &Estimate, top: Option<&LadderTop>) -> Value {
    // Every rate rides as the display percent plus its decimal twin, the
    // same pair as `ordinary_bands[].rate` / `rate_decimal`.
    let rate = |r: Option<Rate>| r.map(|r| json!(percent(r))).unwrap_or(Value::Null);
    let decimal = |r: Option<Rate>| r.map(|r| json!(r.to_string())).unwrap_or(Value::Null);
    let money = |a: Option<Amount>| a.map(|a| json!(a.money())).unwrap_or(Value::Null);
    json!({
        "filing_status": e.filing_status.as_str(),
        "agi": e.agi.money(),
        "deduction": {
            "chosen": e.deduction.chosen.as_str(),
            "amount": e.deduction.amount.money(),
        },
        "taxable_income": e.tax.taxable_income.money(),
        // The return's own ordinary ladder (same shape as the plain
        // estimate's `tax.ordinary_bands`) and where it stops, so the three
        // ladders can be read side by side. `tops_out` is null when the
        // return has no ordinary taxable income.
        "ordinary_income": e.tax.ordinary_income.money(),
        "ordinary_tax": e.tax.ordinary_tax.money(),
        "ordinary_bands": ordinary_bands(e),
        "marginal_ordinary_rate": rate(e.tax.marginal_ordinary_rate),
        "marginal_ordinary_rate_decimal": decimal(e.tax.marginal_ordinary_rate),
        "tops_out": top.map(|t| json!({
            "rate": percent(t.rate),
            "rate_decimal": t.rate.to_string(),
            "ordinary_income": t.ordinary_income.money(),
            "bracket_from": t.bracket_from.money(),
            "bracket_up_to": money(t.bracket_up_to),
            "room_in_bracket": money(t.room_in_bracket),
            "next_rate": rate(t.next_rate),
            "next_rate_decimal": decimal(t.next_rate),
        })).unwrap_or(Value::Null),
        "tax_before_credits": e.tax.before_credits.money(),
        "dependent_care_credit": e.care_credit().money(),
        "education_credits": e.education_credit().money(),
        "ctc_allowed": e.ctc.allowed.money(),
        "actc": e.ctc.additional.amount.money(),
        "refundable_aotc": e.refundable_aotc().money(),
        "additional_medicare": e.additional_medicare.liability.money(),
        "niit": e.niit.liability.money(),
        "total_liability": e.total_liability.money(),
        "warnings": warnings(e),
    })
}

/// `tax-filing-status/v1` — one joint return vs two separate ones, projected
/// from a [`SplitAnalysis`]. The decision figure is `total_liability` (the tax
/// owed); the 1040-ES schedule and safe-harbor plan are deliberately not part of
/// this comparison. The three returns, verdict, divergences and caveats are all
/// the analysis's; this only renders them.
fn dto_split(a: &SplitAnalysis, year: u16, as_of: &str) -> Value {
    let caveats: Vec<Value> = a
        .caveats
        .iter()
        .map(|c| {
            let mut obj = json!({ "code": c.code, "message": c.message });
            // The divergence caveat carries a machine-readable figure list so a
            // `--json` consumer can branch without parsing the sentence.
            if !c.figures.is_empty() {
                obj["figures"] = c.figures.iter().map(|d| d.as_str()).collect();
            }
            obj
        })
        .collect();

    let mut payload = json!({
        "tax_year": year,
        "as_of": as_of,
        "mfj": split_return(&a.mfj, a.tops[0].as_ref()),
        "mfs": {
            "spouse_a": split_return(&a.mfs_a, a.tops[1].as_ref()),
            "spouse_b": split_return(&a.mfs_b, a.tops[2].as_ref()),
            "combined_total_liability": a.comparison.mfs_combined.money(),
        },
        "mfs_minus_mfj": a.comparison.delta.money(),
        "cheaper": a.comparison.cheaper.as_str(),
        "savings": a.comparison.delta.abs().money(),
        "caveats": caveats,
    });
    // The disagreeing joint figures, as a typed top-level list (omitted when the
    // two representations agree or the top-level figures were never supplied).
    if !a.divergences.is_empty() {
        payload["divergences"] = a.divergences.iter().map(|d| d.as_str()).collect();
    }
    payload
}

#[cfg(test)]
mod tests;
