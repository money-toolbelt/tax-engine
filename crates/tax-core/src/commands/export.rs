//! The realized-gains blocks of the estimate DTO (`wash_sales`,
//! `section_1256`), shared with the Form 8949 export, which is not ported
//! yet.

use serde_json::{json, Value};

use crate::estimate::realized::{RealizedYtd, WashSales, WashTotals};

/// The engine's § 1091 totals as a DTO `wash_sales` block. The one
/// rendering, shared by `tax export 8949` and `tax estimate` (`realized`).
pub(crate) fn wash_json(wash: &WashSales) -> Value {
    let mut v = totals_json(&wash.totals());
    v["identity"] = json!(wash.identity.label());
    v["chained_disallowed"] = json!(wash.chained_disallowed.money());
    v["carried_in"] = json!(wash.carried_in.money());
    v["carried_into_open_basis"] = json!(wash.carried_into_open_basis.money());
    v["broad"] = totals_json(&wash.broad);
    v["same_purchase"] = wash
        .same_purchase
        .iter()
        .map(|s| {
            json!({
                "book": s.book,
                "symbol": s.symbol,
                "acquired": s.acquired,
                "sold": s.sold,
            })
        })
        .collect();
    v
}

/// The engine's § 1256 contracts as a DTO `section_1256` block: each
/// instrument, the net of the year's closes and its 60/40 split (Form 6781
/// lines 7–9), the closes whose lot predates the year, and the lots still
/// open, which are not marked to market (`mark_to_market_modeled`). The one
/// rendering, shared by `tax export 8949` and `tax estimate` (`realized`).
pub(crate) fn section_1256_json(r: &RealizedYtd) -> Value {
    let s = &r.section_1256;
    json!({
        "instruments": s.instruments.iter().map(|i| json!({
            "provider": crate::accounts::split(&i.provider).0,
            "book": i.provider,
            "label": r.label(&i.provider),
            "root": i.root,
            "kind": i.kind.label(),
            "trade_rows": i.trade_rows,
            "non_trade_rows": i.non_trade_rows,
            "closed_slices": i.pairs,
            "net": i.pl.money(),
        })).collect::<Vec<_>>(),
        "trade_rows": s.trade_rows,
        "non_trade_rows": s.non_trade_rows,
        "closed_slices": s.pairs,
        "net": s.matched_pl.money(),
        "long_term": s.long_term.money(),
        "short_term": s.short_term.money(),
        "carried_slices": s.carried_pairs,
        "carried_net": s.carried_pl.money(),
        "open_lots": s.open_lots,
        "open_basis": s.open_basis.money(),
        "mark_to_market_modeled": false,
    })
}

fn totals_json(t: &WashTotals) -> Value {
    json!({
        "disallowed_total": t.disallowed_total.money(),
        "deferred_into_open_basis": t.deferred_into_open_basis.money(),
        "deferred_into_next_year": t.deferred_into_next_year.money(),
        "disallowed_by_retirement": t.disallowed_by_retirement.money(),
        "pairs_affected": t.pairs_affected,
    })
}
