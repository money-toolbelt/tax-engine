//! The key figures and per-provider views a snapshot shows.

use super::*;

/// Project one stored snapshot into the per-provider display row `tax positions`
/// emits: identity + the figures a human reads off, plus the accrued-interest
/// paydown call-out for a debt. `as_of` is the date the figures are as of
/// ([`data_as_of`]: an offline feed's stored import is as old as the feed
/// says); `captured_on` is the pull's date.
pub(super) fn provider_view(snap: &Value) -> Option<Value> {
    let provider = snap.get("provider").and_then(Value::as_str)?;
    let kind = snap.get("kind").and_then(Value::as_str).unwrap_or("");
    let captured_on = snap.get("as_of").and_then(Value::as_str).unwrap_or("");
    let sources = snap.get("sources");
    let mut row = json!({
        "provider": provider,
        "kind": kind,
        "as_of": data_as_of(snap),
        "captured_on": captured_on,
    });
    // Dispatch on the parsed kind — a new provider kind is a new arm here, not
    // new control flow in `tax pull`.
    let figures = match PositionKind::from_str(kind) {
        Some(PositionKind::Debt) => debt_view(sources),
        Some(PositionKind::Asset) => asset_view(sources),
        None => return Some(row),
    };
    if let (Some(obj), Value::Object(figs)) = (row.as_object_mut(), figures) {
        obj.extend(figs);
        // A debt whose registry entry names a treatment shows it here, so the
        // Accounts view can show it alongside the balance; `read_positions_in`
        // then puts `treatment_for`'s answer in its place, which reads the
        // household's entities (a servicer naming a rental property makes a
        // rental mortgage).
        if let Some(t) = source_for(provider).and_then(|s| s.interest_treatment) {
            obj.insert(
                "interest_treatment".into(),
                Value::String(t.as_str().to_string()),
            );
        }
    }
    Some(row)
}

/// The balance-weighted blend of a `loan-list/v1` book's rates. Aggregation
/// ONLY — rendering belongs to `amount::percent` (one formatting home).
/// Weighting uses integer cents × rate-millionths (exact; an unweighted mean
/// would let a $100 loan skew a $30k book). `None` when no row carries both
/// a rate and a positive balance.
pub(super) struct BlendedRate {
    pub(super) blended: Rate,
    pub(super) low: Rate,
    pub(super) high: Rate,
    /// True when any loan was EXCLUDED from the weighting — a positive
    /// balance without a parseable rate, or a rated loan without a usable
    /// balance (missing, unreadable or negative). A paid-off loan (a zero
    /// balance) has nothing to weight and leaves nothing out. The blend then
    /// describes only the fully-specified slice and every surface must say
    /// so.
    pub(super) partial: bool,
}

pub(super) fn blended_loan_rate(sources: Option<&Value>) -> Option<BlendedRate> {
    let items = sources
        .and_then(|s| s.get("loan-list/v1"))
        .and_then(|d| d.get("items"))
        .and_then(Value::as_array)?;
    let mut weighted: i128 = 0; // Σ rate_millionths × balance_cents
    let mut rated_cents: i128 = 0;
    let mut unrated_cents: i128 = 0;
    let mut low: Option<Rate> = None;
    let mut high: Option<Rate> = None;
    for item in items {
        let balance = item
            .pointer("/principal_balance/amount")
            .and_then(Value::as_str)
            .and_then(|a| Amount::parse(a).ok());
        let rate = item
            .get("interest_rate")
            .and_then(Value::as_str)
            .and_then(|r| Rate::from_percent_str(r).ok());
        match (rate, balance.filter(|b| !b.is_zero())) {
            // Paid off: nothing to weight, and nothing left out.
            (_, None) if balance.is_some() => {}
            (Some(rate), Some(balance)) if balance.is_positive() => {
                weighted += rate.millionths() as i128 * balance.cents() as i128;
                rated_cents += balance.cents() as i128;
                low = Some(low.map_or(rate, |l: Rate| if rate < l { rate } else { l }));
                high = Some(high.map_or(rate, |h: Rate| if rate > h { rate } else { h }));
            }
            (None, Some(balance)) if balance.is_positive() => {
                unrated_cents += balance.cents() as i128
            }
            // A rated loan with no usable balance is excluded from the
            // weighting too — the blend is partial in that direction as well.
            (Some(_), _) => unrated_cents += 1,
            (None, _) => {}
        }
    }
    if rated_cents <= 0 {
        return None;
    }
    // Half away from zero, the house rounding convention (Rate::apply /
    // ::ratio) — balances and rates are non-negative here.
    let blended = Rate::from_millionths(((weighted + rated_cents / 2) / rated_cents) as i64);
    Some(BlendedRate {
        blended,
        low: low?,
        high: high?,
        partial: unrated_cents > 0,
    })
}

/// The display figures for a debt position, read from its `loan-summary/v1`
/// source. Money objects are carried **verbatim** (`{amount,currency}`); absent
/// fields are omitted, not nulled. `paydown_candidate` flags a positive accrued
/// (unpaid) interest balance — the figure worth a targeted payment before it
/// capitalizes, which during a $0-payment IDR window is the only balance moving.
pub(super) fn debt_view(sources: Option<&Value>) -> Value {
    let summary = sources.and_then(|s| s.get("loan-summary/v1"));
    let mut m = Map::new();
    let get = |k: &str| summary.and_then(|s| s.get(k)).cloned();

    if let Some(v) = get("loan_count") {
        m.insert("loan_count".into(), v);
    }
    for k in ["principal_balance", "accrued_interest", "payoff_amount"] {
        if let Some(v) = get(k) {
            m.insert(k.into(), v);
        }
    }
    for k in ["interest_rate", "repayment_plan"] {
        if let Some(v) = get(k) {
            m.insert(k.into(), v);
        }
    }
    // A multi-loan servicer (Nelnet) publishes NO summary-level rate — the
    // per-loan rates live in `loan-list/v1`. Surface the honest aggregate
    // (never overwriting a summary-stated rate): the balance-weighted blend,
    // the low/high per-loan rates as their OWN fields (a consumer must never
    // split a display composite), and a partial flag when any
    // positive-balance loan carried no rate (the blend then describes only
    // the rated slice). These rates once sat captured but invisible for two
    // weeks: the capture held them and this projection dropped them.
    if !m.contains_key("interest_rate") {
        if let Some(blend) = blended_loan_rate(sources) {
            m.insert(
                "interest_rate".into(),
                Value::String(percent(blend.blended)),
            );
            if blend.low != blend.high {
                m.insert(
                    "interest_rate_low".into(),
                    Value::String(percent(blend.low)),
                );
                m.insert(
                    "interest_rate_high".into(),
                    Value::String(percent(blend.high)),
                );
            }
            if blend.partial {
                m.insert("interest_rate_partial".into(), Value::Bool(true));
            }
        }
    }
    // Mortgage-shape fields (PennyMac's loan-summary/v1): the escrow reserve
    // (property tax + insurance held by the servicer), the monthly principal +
    // interest, the amount due, and the maturity date. A student-loan summary
    // omits these; a mortgage omits the accrued/payoff/plan above — each provider
    // fills its own subset of the shared `loan-summary/v1` shape.
    for k in ["amount_due", "escrow_balance", "monthly_principal_interest"] {
        if let Some(v) = get(k) {
            m.insert(k.into(), v);
        }
    }
    if let Some(v) = get("maturity_date") {
        m.insert("maturity_date".into(), v);
    }
    // Next payment, grouped (amount + due date), when the servicer states it.
    let mut np = Map::new();
    if let Some(v) = get("next_payment_amount") {
        np.insert("amount".into(), v);
    }
    if let Some(v) = get("next_payment_due_date") {
        np.insert("due_date".into(), v);
    }
    if !np.is_empty() {
        m.insert("next_payment".into(), Value::Object(np));
    }
    // A positive accrued (unpaid) interest balance → a targeted-paydown candidate.
    // A servicer that publishes no accrued figure (a mortgage) reads as `false`:
    // faithful to the documented meaning, and correct here — a mortgage has no
    // separately accruing unpaid-interest balance to target the way an IDR student
    // loan does. If a future source needs "no figure" vs "nothing accrued", make
    // this an `Option<bool>`.
    m.insert(
        "paydown_candidate".into(),
        Value::Bool(is_positive_money(
            summary.and_then(|s| s.get("accrued_interest")),
        )),
    );
    Value::Object(m)
}

/// The display figures for an asset position, read from its `net-worth/v1`
/// source. Money verbatim; absent fields omitted.
///
/// `assets` is the gross balance **held** — the asset-side counterpart to a
/// debt's principal, and what the "Total assets" column sums. `net-worth/v1`'s
/// `total` is **net worth** (net of the provider's *own* internal borrowing, e.g.
/// M1 Borrow/margin), surfaced separately as `net_worth` so the held balance and
/// the net figure are never conflated — subtracting external debt from a number
/// already net of internal debt would mix bases.
/// The per-symbol holdings figures of a snapshot's `position-list/v1`
/// source, projected into a view map — the ONE projection `asset_view` (the
/// Accounts row) and `key_figures` (the pull row) both call, so the two
/// surfaces cannot disagree. Contributes: `holdings_count` always (when the
/// source exists), `holdings_value` as the sum of the VALUED rows only when
/// that sum is honest (every row valued, or at least one valued row —
/// a book of only unvalued rows shows a count, never a misleading $0.00),
/// and `holdings_value_partial: true` whenever any row carried no value.
pub(super) fn holdings_figures(sources: Option<&Value>, m: &mut Map<String, Value>) {
    let Some(items) = sources
        .and_then(|s| s.get("position-list/v1"))
        .and_then(|d| d.get("items"))
        .and_then(Value::as_array)
    else {
        return;
    };
    m.insert("holdings_count".into(), Value::from(items.len()));
    let mut valued = Amount::ZERO;
    let mut all_valued = true;
    for item in items {
        match item
            .pointer("/market_value/amount")
            .and_then(Value::as_str)
            .and_then(|a| Amount::parse_valuation(a).ok())
        {
            Some(v) => valued += v,
            None => all_valued = false,
        }
    }
    if items.is_empty() || valued.is_positive() || all_valued {
        m.insert("holdings_value".into(), json!(valued.money()));
    }
    if !all_valued {
        m.insert("holdings_value_partial".into(), Value::Bool(true));
    }
}

/// The account-level figures of a snapshot's `brokerage-account-list/v1`
/// source (Schwab's `accounts list`: per account `equity` + `cash`) — a
/// pure projection; each caller decides which to insert and with what
/// precedence (`asset_view` and `key_figures` both read it, so the two
/// surfaces cannot disagree).
///
/// **The no-double-count rule.** An account's `equity` already includes its
/// securities at market AND its cash, so when a snapshot carries both this
/// feed and a `position-list/v1`, `assets` is Σ equity and the per-symbol
/// `holdings_value` stays informational (the Accounts view's "Total assets"
/// takes `assets` first and falls back to `holdings_value` only when
/// `assets` is absent). Summing the two would count every holding twice.
pub(super) struct AccountFigures {
    /// Per-account rows in the shared `{ type?, total: equity, cash? }`
    /// shape a `net-worth/v1` provider's accounts take.
    pub(super) rows: Vec<Value>,
    /// Σ cash across the accounts that state it — the idle-brokerage-cash
    /// figure the money optimizer wants to see.
    pub(super) cash: Option<Amount>,
    /// Σ equity — `Some` only when EVERY account row carries `equity`: a
    /// partial sum would understate the total while looking complete.
    pub(super) assets: Option<Amount>,
}

/// Whether a brokerage account-list row is a § 529 account: a
/// 529 registration on a row not flagged retirement. Such an account's
/// balance is education savings — in the money picture, never retirement
/// money and never spendable cash (its brokerage source is `NoCash`).
pub(super) fn is_education_account(item: &Value) -> bool {
    item.get("registration").and_then(Value::as_str) == Some(crate::stamps::EDUCATION_529)
        && item.get("is_retirement").and_then(Value::as_bool) != Some(true)
}

pub(super) fn account_figures(sources: Option<&Value>) -> Option<AccountFigures> {
    let items = sources
        .and_then(|s| s.get("brokerage-account-list/v1"))
        .and_then(|d| d.get("items"))
        .and_then(Value::as_array)?;
    let money = |node: Option<&Value>| {
        node.and_then(|v| v.get("amount"))
            .and_then(Value::as_str)
            .and_then(|a| Amount::parse_valuation(a).ok())
    };
    let mut equity = Amount::ZERO;
    let mut all_equity = !items.is_empty();
    let mut cash: Option<Amount> = None;
    let mut rows: Vec<Value> = Vec::new();
    for item in items {
        let mut row = Map::new();
        if let Some(t) = item.get("type") {
            row.insert("type".into(), t.clone());
        }
        if is_education_account(item) {
            row.insert("savings".into(), json!(EDUCATION_SAVINGS));
        }
        match money(item.get("equity")) {
            Some(e) => {
                equity += e;
                row.insert("total".into(), json!(e.money()));
            }
            None => all_equity = false,
        }
        if let Some(c) = money(item.get("cash")) {
            cash = Some(cash.unwrap_or(Amount::ZERO) + c);
            row.insert("cash".into(), json!(c.money()));
        }
        rows.push(Value::Object(row));
    }
    Some(AccountFigures {
        rows,
        cash,
        assets: all_equity.then_some(equity),
    })
}

/// The `savings` tag of an account row whose balance is education savings
/// (a § 529 account, [`is_education_account`]).
pub const EDUCATION_SAVINGS: &str = "education";

/// Insert an account feed's headline figures (`cash`, `assets`) into a view
/// map, each only where the map does not already state it — a
/// `net-worth/v1` figure is authoritative, whatever order the sources were
/// projected in.
pub(super) fn insert_account_headline(figs: &AccountFigures, m: &mut Map<String, Value>) {
    if let Some(cash) = figs.cash {
        m.entry("cash").or_insert_with(|| json!(cash.money()));
    }
    if let Some(assets) = figs.assets {
        m.entry("assets").or_insert_with(|| json!(assets.money()));
    }
}

pub(super) fn asset_view(sources: Option<&Value>) -> Value {
    let nw = sources.and_then(|s| s.get("net-worth/v1"));
    let mut m = Map::new();
    holdings_figures(sources, &mut m);
    if let Some(v) = nw.and_then(|s| s.get("assets")).cloned() {
        m.insert("assets".into(), v);
    }
    if let Some(v) = nw.and_then(|s| s.get("total")).cloned() {
        m.insert("net_worth".into(), v);
    }
    if let Some(v) = nw.and_then(|s| s.get("asset_ratio")).cloned() {
        m.insert("asset_ratio".into(), v);
    }
    // Per-account balances, kept whenever a balance is present (the type is
    // omitted if the provider doesn't name the account, per this view's rule).
    if let Some(accounts) = nw.and_then(|s| s.get("accounts")).and_then(Value::as_array) {
        let rows: Vec<Value> = accounts
            .iter()
            .filter_map(|a| {
                let total = a.get("total")?;
                let mut row = Map::new();
                if let Some(t) = a.get("type") {
                    row.insert("type".into(), t.clone());
                }
                // An account of its own (m1f's split Invest line) carries
                // its name, which tells two accounts of one type apart.
                if let Some(n) = a.get("name") {
                    row.insert("name".into(), n.clone());
                }
                row.insert("total".into(), total.clone());
                Some(Value::Object(row))
            })
            .collect();
        if !rows.is_empty() {
            m.insert("accounts".into(), Value::Array(rows));
        }
    }
    // The brokerage account feed (schw): rows, cash, and `assets` from
    // Σ equity — each only where the net-worth source above did not state
    // it (the no-double-count rule on [`AccountFigures`]).
    if let Some(figs) = account_figures(sources) {
        if !figs.rows.is_empty() {
            m.entry("accounts")
                .or_insert_with(|| Value::Array(figs.rows.clone()));
        }
        insert_account_headline(&figs, &mut m);
    }
    Value::Object(m)
}

/// An asset snapshot's per-account rows, `{ account_number?, name?, type?,
/// total }` — the accounts the Accounts view lists ([`asset_view`]: the
/// `net-worth/v1` accounts, else the brokerage account feed's, its `equity`
/// as the `total`), with the account number the view leaves out, so an
/// owner's designation can name one account among several of a type. A
/// row with no number but an `account_id` (m1f's per-account rows) carries
/// the id as its number. `None` when the snapshot is not an asset or lists
/// no accounts.
pub fn account_rows(snap: &Value) -> Option<Vec<Value>> {
    if snap.get("kind").and_then(Value::as_str) != Some(PositionKind::Asset.as_str()) {
        return None;
    }
    let sources = snap.get("sources");
    let pick = |item: &Value, total_key: &str| {
        let mut row = Map::new();
        if let Some(v) = item
            .get("account_number")
            .or_else(|| item.get("account_id"))
        {
            row.insert("account_number".into(), v.clone());
        }
        for k in ["name", "type"] {
            if let Some(v) = item.get(k) {
                row.insert(k.into(), v.clone());
            }
        }
        if is_education_account(item) {
            row.insert("savings".into(), json!(EDUCATION_SAVINGS));
        }
        if let Some(t) = item.get(total_key) {
            row.insert("total".into(), t.clone());
        }
        Value::Object(row)
    };
    let list = |schema: &str, key: &str| {
        sources
            .and_then(|s| s.get(schema))
            .and_then(|d| d.get(key))
            .and_then(Value::as_array)
            .filter(|rows| !rows.is_empty())
    };
    if let Some(rows) = list("net-worth/v1", "accounts") {
        return Some(rows.iter().map(|r| pick(r, "total")).collect());
    }
    list("brokerage-account-list/v1", "items")
        .map(|items| items.iter().map(|r| pick(r, "equity")).collect())
}

/// How far from zero an unmatched investment remainder may be and still
/// prove that the accounts its provider could not price hold nothing
/// ([`UnpricedBound::proof_of_empty`]). M1's Invest total and each account's
/// value are separate figures, each rounded to the cent, so a remainder of
/// a few cents can be rounding rather than money; and an account read as
/// $0.00 that holds at most $1.00 moves no figure past the whole-dollar
/// rounding a return is filed in. Farther from zero, the remainder may be a
/// real balance.
pub const UNPRICED_TOLERANCE: Amount = Amount::from_cents(100);

/// What a capture's net worth says of the accounts it lists with no
/// balance, the ones its provider could not price: no account's value is
/// negative, so together they hold at most the part of the investment total
/// that the priced accounts do not account for.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UnpricedBound {
    /// The investment total less every account the net worth priced.
    pub remainder: Amount,
    /// The ids of the accounts the net worth priced: the remainder holds
    /// none of them.
    pub(super) priced: BTreeSet<String>,
}

impl UnpricedBound {
    /// The remainder that proves an account its feed gives no readable
    /// `balance` empty, so it reads as $0.00: the net worth did not price
    /// the account (by its id), so its value is inside the remainder, and
    /// the remainder is within [`UNPRICED_TOLERANCE`] of zero. `None` for an
    /// account with a balance (nothing to prove), and for one the remainder
    /// does not prove empty: a remainder below minus the tolerance bounds
    /// nothing either, since the provider's figures then disagree by more
    /// than rounding, and an account with no id cannot be told from a priced
    /// one.
    pub fn proof_of_empty(&self, balance: Option<Amount>, account: Option<&str>) -> Option<Amount> {
        let proved = balance.is_none()
            && self.remainder.abs() <= UNPRICED_TOLERANCE
            && account.is_some_and(|id| !self.priced.contains(id.trim()));
        proved.then_some(self.remainder)
    }
}

/// m1-cli's `net-worth/v1` split by account (m1-cli `commands::networth`):
/// M1's Invest total is replaced by one row per investment account (with an
/// `account_id`), an account M1 cannot price (`hasValue: false`) is listed
/// without a `total`, and whatever the priced accounts do not sum to is one
/// `Invest` row with no account (m1-cli names it "Invest (not matched to an
/// account)"). Every account the rows do not price, listed or left out, is
/// inside that row. `None` for a lumped net worth (no row is an account),
/// and without exactly one remainder row with a readable total: m1-cli
/// writes none when the accounts match M1's total to the cent, and a
/// missing row is not read as zero.
pub fn m1f_unpriced_bound(snap: &Value) -> Option<UnpricedBound> {
    let rows = snap
        .pointer("/sources/net-worth~1v1/accounts")?
        .as_array()?;
    fn id(r: &Value) -> Option<&str> {
        r.get("account_id")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
    }
    if !rows.iter().any(|r| id(r).is_some()) {
        return None;
    }
    let rest: Vec<&Value> = rows
        .iter()
        .filter(|r| id(r).is_none() && r.get("type").and_then(Value::as_str) == Some("Invest"))
        .collect();
    let [rest] = rest.as_slice() else {
        return None;
    };
    let remainder = rest
        .pointer("/total/amount")
        .and_then(Value::as_str)
        .and_then(|a| Amount::parse_valuation(a).ok())?;
    let priced = rows
        .iter()
        .filter(|r| r.get("total").is_some())
        .filter_map(id)
        .map(str::to_string)
        .collect();
    Some(UnpricedBound { remainder, priced })
}

/// The capture's [`UnpricedBound`], when its provider's feeds carry one
/// ([`PositionSource::unpriced`]).
pub fn unpriced_bound(snap: &Value) -> Option<UnpricedBound> {
    let provider = snap.get("provider").and_then(Value::as_str)?;
    (source_for(provider)?.unpriced?)(snap)
}

/// The headline key figures for the `tax-pull/v1` `positions[]` row: a debt's
/// paydown triple (principal, accrued, payoff), or an asset's held balance —
/// `assets`, falling back to net worth only when the provider doesn't split
/// assets out. Carried verbatim from the provider summary.
#[cfg(test)]
pub(super) fn key_figures(snap: &Value) -> Value {
    let sources = snap.get("sources");
    let mut m = Map::new();
    match PositionKind::from_str(snap.get("kind").and_then(Value::as_str).unwrap_or("")) {
        Some(PositionKind::Debt) => {
            let summary = sources.and_then(|s| s.get("loan-summary/v1"));
            for k in ["principal_balance", "accrued_interest", "payoff_amount"] {
                if let Some(v) = summary.and_then(|s| s.get(k)) {
                    m.insert(k.to_string(), v.clone());
                }
            }
        }
        Some(PositionKind::Asset) => {
            let nw = sources.and_then(|s| s.get("net-worth/v1"));
            if let Some(v) = nw
                .and_then(|s| s.get("assets"))
                .or_else(|| nw.and_then(|s| s.get("total")))
            {
                m.insert("assets".to_string(), v.clone());
            }
            // A per-symbol-only provider (schw/alp) has no net-worth source;
            // its pull row shows the SAME holdings figures the Accounts view
            // shows — one projection, one helper, no drift — and the SAME
            // account-feed figures (`assets` = Σ equity, `cash`).
            holdings_figures(sources, &mut m);
            // The pull row is a headline, not the account table.
            if let Some(figs) = account_figures(sources) {
                insert_account_headline(&figs, &mut m);
            }
        }
        None => {}
    }
    Value::Object(m)
}

/// Is a `Money` node a strictly-positive amount? String-decimal is parsed
/// exactly (never through a float); a missing or unparseable amount is `false`.
pub(super) fn is_positive_money(node: Option<&Value>) -> bool {
    node.and_then(|n| n.get("amount"))
        .and_then(Value::as_str)
        .and_then(|s| Amount::parse(s).ok())
        .map(Amount::is_positive)
        .unwrap_or(false)
}

#[cfg(test)]
mod tests;
