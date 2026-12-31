//! The LIFT layer: each provider's row dialect decoded into the engine's
//! typed [`Trade`]s. Kept apart from the capture/store machinery in
//! [`super`] deliberately — how spans are fetched and how a provider's JSON
//! is decoded change for different reasons, and every addition (the rhd
//! option-events feed, m1f lots) lands here as a reader, not there as
//! control flow. A reader rides ON its registry row ([`super::TradeCommand::lift`]);
//! [`legacy_lift`] keeps DE-registered providers' stored history readable by
//! provider-qualified pairs, never by ambiguous family schema names.

use serde_json::Value;

use crate::contract::{contract_key, normalize_occ_symbol};
use crate::estimate::amount::Amount;
use crate::estimate::realized::{
    self, CashSigning, Delivery, Effect, LegEstimateCause, Trade, SHARES_PER_CONTRACT,
};

/// The provider-QUALIFIED reader pairs ever shipped — the fallback for a
/// capture whose provider has since left the registry, so stored history
/// stays readable without reintroducing the schema-name ambiguity (a bare
/// `transaction-list/v1` from some OTHER de-registered provider is
/// unreadable-loud, never guessed).
pub(super) fn legacy_lift(provider: &str, schema: &str) -> Option<fn(&Value) -> Lifted> {
    match (provider, schema) {
        ("schw" | "etrd" | "fid" | "vgd" | "lnc", "brokerage-transaction-list/v1") => {
            Some(lift_brokerage_row)
        }
        ("rhd", "transaction-list/v1") => Some(lift_rhd_equity_row),
        ("rhd", "option-order-list/v1") => Some(lift_rhd_option_row),
        ("rhd", "option-event-list/v1") => Some(lift_rhd_option_event_row),
        // Same family schema tag as rhd's, DIFFERENT row shape (verbatim
        // Alpaca activities) — the (provider, schema) key exists for exactly
        // this collision.
        ("alp", "transaction-list/v1") => Some(lift_alp_activity_row),
        ("rhd", super::RHD_ACATS_SCHEMA) => Some(lift_rhd_acats_row),
        ("rhd", super::RHD_SPLITS_SCHEMA) => Some(lift_rhd_split_row),
        _ => None,
    }
}

pub enum Lifted {
    Trade(Trade),
    NonTrade,
    Malformed,
    /// A row whose state says it never executed (cancelled / resting) —
    /// legitimately empty of realized data (the rhd consumer contract).
    Unexecuted,
    /// A row with NO state: unknown, never silently treated as unexecuted.
    UnknownState,
    /// An executed row, whole but for its symbol, with its signed cash: the
    /// pairing cannot tell which position it trades, so it is left out of
    /// the figure and named with its cash.
    Unidentified(Amount),
    /// A fee charged for moving the account out (an outgoing ACATS fee):
    /// no trade, no basis, named by the engine.
    TransferFee {
        date: String,
        /// Positive.
        amount: Amount,
        reference: Option<String>,
    },
    /// An option exercise or assignment's option leg, from a feed that
    /// posts the shares it moved as a separate trade row of the same day
    /// (the brokerage profile): the reader joins the two into one event
    /// ([`super::join_option_events`]).
    OptionEvent(Trade),
    /// The share leg of an exercise or assignment, a trade row the reader
    /// joins to the option leg of the same day; read as a plain trade when
    /// no option leg is found.
    ShareLeg(Trade),
    /// A multi-leg option order lifted leg by leg: one trade per leg on its
    /// own contract, closing legs first.
    Legs {
        trades: Vec<Trade>,
        /// Set when the legs' own fills could not price them and the net
        /// premium was apportioned by rule (an estimate the engine names);
        /// `None` when each leg's own fills priced it.
        estimated: Option<LegEstimate>,
    },
}

impl Lifted {
    /// The row's trades dated in `year`, for a feed that answers every year
    /// at once ([`super::TradeCommand::whole_history`]); `None` when none
    /// is. A row that lifted to no trade stays as it is, to be counted.
    pub(super) fn dated_in(self, year: u64) -> Option<Lifted> {
        let prefix = format!("{year}-");
        let dated = |t: &Trade| t.date.starts_with(&prefix);
        match self {
            Lifted::Trade(t) | Lifted::OptionEvent(t) | Lifted::ShareLeg(t) if !dated(&t) => None,
            Lifted::Legs { trades, estimated } => {
                let trades: Vec<Trade> = trades.into_iter().filter(dated).collect();
                (!trades.is_empty()).then_some(Lifted::Legs { trades, estimated })
            }
            other => Some(other),
        }
    }
}

/// A multi-leg order apportioned by rule: its net premium, and why its
/// fills could not price the legs.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LegEstimate {
    pub premium: Amount,
    pub cause: LegEstimateCause,
}

/// The rhd options adapter's sentence for the estimate warning: its
/// apportioning rule ([`apportion_by_rule`]) and the remedy. Owned here,
/// beside the rule, so the engine's wording never restates adapter policy.
pub(super) const RHD_LEG_ESTIMATE_NOTE: &str = "the rule: a debit is paid by the bought \
     legs and a credit received by the sold legs, the opening ones among them when any \
     open, and every other leg trades at no premium, so a roll's old contract closes as \
     if it lapsed and the new one carries the net. Orders with no per-leg fills come from \
     a capture taken before the feed carried them: re-run `tax pull --only trades \
     --refresh-trades` with a current `rhd`. Fills that disagree with the premium are the \
     broker's to explain: reconcile those orders against its records";

/// The state gate shared by both rhd order feeds (docs/api.md
/// §3.4/§3.4.1): `filled` rows carry realized data; an ABSENT state is
/// unknown and must be named, never treated as unfilled. Any other state is
/// empty UNLESS the row executed part of itself before it stopped — a
/// `cancelled` order with a partial fill, or `partially_filled_rest_cancelled`
/// — which a provider's order history can hold in any year. Such a row
/// carries its executed quantity and executed figure, and those shares or
/// contracts traded: dropping it leaves a later sale (or an assignment's
/// delivery) with no lot.
enum StateGate {
    Executed,
    Unexecuted,
    Unknown,
}

/// The gate for one order row; `figure` is the feed's executed-cash field
/// (`executed_notional`, `processed_premium`).
fn rhd_state(row: &Value, figure: &str) -> StateGate {
    match row.get("state").and_then(Value::as_str) {
        Some("filled") => StateGate::Executed,
        Some(_) if partly_executed(row, figure) => StateGate::Executed,
        Some(_) => StateGate::Unexecuted,
        None => StateGate::Unknown,
    }
}

/// An executed quantity above zero (the DTO's `quantity` is the executed
/// one when the wire carries it) and the executed figure beside it.
fn partly_executed(row: &Value, figure: &str) -> bool {
    let executed = row
        .get("cumulative_quantity")
        .or_else(|| row.get("quantity"))
        .and_then(Value::as_str)
        .and_then(parse_rhd_qty)
        .is_some_and(|q| q > 0);
    executed && row.get(figure).is_some_and(|f| !f.is_null())
}

/// Robinhood quantities are 8-decimal strings (`"10.00000000"`, live-pinned
/// in its docs) while the engine's exact quantity is millionths: trailing
/// ZEROS beyond six decimals are precision padding and trim away; a non-zero
/// seventh/eighth digit would be a real sub-micro quantity the engine cannot
/// represent, so it fails the parse (→ Malformed, counted) rather than
/// rounding a position silently.
fn parse_rhd_qty(raw: &str) -> Option<i64> {
    let trimmed = trim_fraction(raw);
    realized::parse_qty(if trimmed.is_empty() { "0" } else { &trimmed })
}

/// The execution instant of a date field that carries a time of day and a
/// zone (`2026-03-09T14:00:00Z`), as the canonical UTC key that orders a
/// day's trades ([`crate::core::time::utc_instant`]); `None` for a bare
/// date or a time with no zone.
fn datetime_of(raw: Option<&str>) -> Option<crate::core::time::UtcInstant> {
    raw.and_then(crate::core::time::utc_instant)
}

/// A Money node's amount parsed exactly, `None` when absent/unparseable.
fn money_amount(node: Option<&Value>) -> Option<Amount> {
    node?
        .get("amount")
        .and_then(Value::as_str)
        .and_then(|a| Amount::parse(a).ok())
}

/// One rhd `transaction-list/v1` (equities) row → a typed [`Trade`].
///
/// The cash flow is DERIVED — `executed_notional` is an unsigned magnitude,
/// signed here by `side` (buy = cash out, sell = cash in) with `fees`
/// subtracted — and the derivation is validated the way schw's raw rows get
/// the sign check: a filled row missing side/notional/quantity, or carrying
/// a negative magnitude, is Malformed (excluded + counted + warned), never
/// guessed. Equity orders declare no open/close effect, so the engine infers
/// it from the running position ([`Effect::Infer`]).
pub(super) fn lift_rhd_equity_row(row: &Value) -> Lifted {
    match rhd_state(row, "executed_notional") {
        StateGate::Executed => {}
        StateGate::Unexecuted => return Lifted::Unexecuted,
        StateGate::Unknown => return Lifted::UnknownState,
    }
    let str_of = |k: &str| row.get(k).and_then(Value::as_str);
    let side_sign = match str_of("side") {
        Some("buy") => 1i64,
        Some("sell") => -1i64,
        _ => return Lifted::Malformed,
    };
    // Executed quantity, falling back to the ordered quantity.
    let Some(qty) = str_of("cumulative_quantity")
        .or_else(|| str_of("quantity"))
        .and_then(parse_rhd_qty)
    else {
        return Lifted::Malformed;
    };
    if qty <= 0 {
        return Lifted::Malformed;
    }
    let Some(notional) = money_amount(row.get("executed_notional")) else {
        return Lifted::Malformed;
    };
    let fees = money_amount(row.get("fees")).unwrap_or(Amount::ZERO);
    if notional.is_negative() || fees.is_negative() {
        return Lifted::Malformed; // magnitudes by contract; a sign here is a lie
    }
    let cash = if side_sign > 0 { -notional } else { notional } - fees;
    // Checked last, so only a row that is otherwise whole carries its cash
    // into the warning: the CLI leaves out a symbol it could not resolve.
    let Some(symbol) = str_of("symbol").filter(|s| !s.is_empty()) else {
        return Lifted::Unidentified(cash);
    };
    Lifted::Trade(Trade {
        date: str_of("date")
            .unwrap_or_default()
            .get(..10)
            .unwrap_or_default()
            .to_string(),
        time: datetime_of(str_of("date")),
        symbol: symbol.to_string(),
        quantity: side_sign * qty,
        net_amount: cash,
        effect: Effect::Infer,
        valid: true,
        expires: None,
        // Derived and validated above; the engine applies the derived-cash
        // rules (the raw convention can legitimately fail a tiny sell whose
        // fees exceed its proceeds).
        signing: CashSigning::DerivedAtLift,
        delivery: None,
        account: None,
        transfer: None,
        split: None,
        restated: None,
        lot: None,
    })
}

/// One rhd `option-order-list/v1` row → a typed [`Trade`], or one trade per
/// leg for a multi-leg order.
///
/// `processed_premium` arrives ALREADY SIGNED by cash flow (credit +,
/// debit −, the CLI's documented convention) and is cross-checked against
/// `direction` here — a disagreement is Malformed, never mis-signed.
/// Contracts pair by CONTRACT IDENTITY, not by underlying: every leg keys
/// as `chain expiry type strike`. A single-leg order's premium is its
/// leg's cash. A multi-leg order (a spread, or a roll that closes one
/// expiry and opens another) becomes one trade per leg, each opening or
/// closing its own contract's lots, so a leg later closed on its own, or a
/// roll's rolled-from contract, pairs like any single-leg order. Each leg's
/// cash comes from its own executions ([`priced_by_executions`]); a capture
/// without them apportions the net premium by rule ([`apportion_by_rule`])
/// and says so (`Lifted::Legs::estimated`).
pub(super) fn lift_rhd_option_row(row: &Value) -> Lifted {
    match rhd_state(row, "processed_premium") {
        StateGate::Executed => {}
        StateGate::Unexecuted => return Lifted::Unexecuted,
        StateGate::Unknown => return Lifted::UnknownState,
    }
    let str_of = |k: &str| row.get(k).and_then(Value::as_str);
    let Some(chain) = str_of("symbol") else {
        return Lifted::Malformed;
    };
    let Some(premium) = money_amount(row.get("processed_premium")) else {
        return Lifted::Malformed;
    };
    // The signing is checkable (the CLI carries direction alongside) — check
    // it, the options analog of the schw sign rule.
    match str_of("direction") {
        Some("debit") if premium.is_positive() => return Lifted::Malformed,
        Some("credit") if premium.is_negative() => return Lifted::Malformed,
        _ => {}
    }
    let Some(qty) = str_of("quantity").and_then(parse_rhd_qty) else {
        return Lifted::Malformed;
    };
    if qty <= 0 {
        return Lifted::Malformed;
    }
    let Some(raw_legs) = row
        .get("legs")
        .and_then(Value::as_array)
        .filter(|l| !l.is_empty())
    else {
        return Lifted::Malformed;
    };
    let mut legs: Vec<Leg> = Vec::with_capacity(raw_legs.len());
    for raw in raw_legs {
        match Leg::parse(chain, raw, qty) {
            Some(leg) => legs.push(leg),
            None => return Lifted::Malformed,
        }
    }
    let date = str_of("date")
        .unwrap_or_default()
        .get(..10)
        .unwrap_or_default()
        .to_string();
    let time = datetime_of(str_of("date"));
    let trade = |leg: &Leg, net_amount: Amount| Trade {
        date: date.clone(),
        time: time.clone(),
        symbol: leg.contract.clone(),
        quantity: leg.side * leg.contracts,
        net_amount,
        effect: leg.effect,
        valid: true,
        expires: leg.expires.clone(),
        // Provider-signed and direction-checked above, and a leg's share
        // (by its executions or the rule) runs with its side; the engine
        // applies the derived-cash rules (the raw convention would
        // false-positive credit opens).
        signing: CashSigning::DerivedAtLift,
        delivery: None,
        account: None,
        transfer: None,
        split: None,
        restated: None,
        lot: None,
    };
    if let [leg] = legs.as_slice() {
        return Lifted::Trade(trade(leg, premium));
    }
    let (cash, estimated) = match priced_by_executions(raw_legs, &legs, premium) {
        Ok(cash) => (cash, None),
        Err(cause) => match apportion_by_rule(&legs, premium) {
            Some(cash) => (cash, Some(LegEstimate { premium, cause })),
            None => return Lifted::Malformed,
        },
    };
    // Closing legs first: a roll closes the old contract, then opens the new.
    let mut trades: Vec<Trade> = legs
        .iter()
        .zip(cash)
        .map(|(leg, cash)| trade(leg, cash))
        .collect();
    trades.sort_by_key(|t| t.effect != Effect::Closing);
    Lifted::Legs { trades, estimated }
}

/// One leg of an rhd option order, parsed.
struct Leg {
    /// The contract identity (`chain expiry type strike`).
    contract: String,
    expires: Option<String>,
    /// +1 bought, −1 sold.
    side: i64,
    effect: Effect,
    /// Contracts in millionths: the order's executed quantity times the
    /// leg's ratio.
    contracts: i64,
}

impl Leg {
    fn parse(chain: &str, leg: &Value, order_qty: i64) -> Option<Leg> {
        let leg_str = |k: &str| leg.get(k).and_then(Value::as_str);
        let effect = match leg_str("position_effect")? {
            "open" => Effect::Opening,
            "close" => Effect::Closing,
            _ => return None,
        };
        let side = match leg_str("side")? {
            "buy" => 1,
            "sell" => -1,
            _ => return None,
        };
        let opt_type = leg_str("option_type").unwrap_or("?");
        let strike = leg
            .get("strike_price")
            .and_then(|m| m.get("amount"))
            .and_then(Value::as_str)
            .unwrap_or("?");
        let expiry = leg_str("expiration_date").unwrap_or("?");
        let ratio = leg
            .get("ratio_quantity")
            .and_then(Value::as_u64)
            .unwrap_or(1);
        let contracts = order_qty.checked_mul(i64::try_from(ratio).ok()?)?;
        Some(Leg {
            contract: contract_key(chain, expiry, opt_type, strike),
            expires: (expiry != "?").then(|| expiry.to_string()),
            side,
            effect,
            contracts,
        })
    }

    /// Whether `cash` runs against the leg's side: a bought leg cannot
    /// receive premium, nor a sold one pay it.
    fn against_side(&self, cash: Amount) -> bool {
        (self.side > 0 && cash.is_positive()) || (self.side < 0 && cash.is_negative())
    }
}

/// The most a multi-leg order's executions may differ from its
/// `processed_premium` and still price its legs: ten cents a contract,
/// above the per-contract regulatory fees a premium could carry. On the
/// live feed the two agree to the cent (robinhood-cli docs/api.md §3.4.1);
/// a larger gap means the executions do not describe the premium, and the
/// rule prices the legs instead.
const LEG_RESIDUAL_CENTS_PER_CONTRACT: i128 = 10;

/// Each leg's signed cash from its own `executions`: price per share ×
/// contracts × [`SHARES_PER_CONTRACT`], summed over the leg's fills (a
/// bought leg pays, a sold leg receives). The fills must cover the leg's
/// contracts exactly, and the legs must add up to `processed_premium`
/// within [`LEG_RESIDUAL_CENTS_PER_CONTRACT`]; the remainder (fees) goes to
/// the closing legs (every leg when none closes), by contracts, so the legs
/// sum to the premium to the cent. On failure, why — the caller then
/// apportions by rule and the engine names the cause.
fn priced_by_executions(
    raw_legs: &[Value],
    legs: &[Leg],
    premium: Amount,
) -> Result<Vec<Amount>, LegEstimateCause> {
    let mut cash = Vec::with_capacity(legs.len());
    for (raw, leg) in raw_legs.iter().zip(legs) {
        let fills = raw
            .get("executions")
            .and_then(Value::as_array)
            .filter(|f| !f.is_empty())
            .ok_or(LegEstimateCause::NoFills)?;
        let mut filled = 0i64;
        let mut value = Amount::ZERO;
        for fill in fills {
            let price = fill
                .get("price")
                .and_then(|p| p.get("amount"))
                .and_then(Value::as_str)
                .and_then(|p| Amount::parse_micro_dollars(&trim_fraction(p)).ok())
                .filter(|p| !p.is_negative());
            let contracts = fill
                .get("quantity")
                .and_then(Value::as_str)
                .and_then(parse_rhd_qty)
                .filter(|q| *q > 0);
            let (Some(price), Some(contracts)) = (price, contracts) else {
                return Err(LegEstimateCause::BadFill);
            };
            filled = filled
                .checked_add(contracts)
                .ok_or(LegEstimateCause::BadFill)?;
            value += contracts
                .checked_mul(SHARES_PER_CONTRACT)
                .and_then(|shares| Amount::from_micro_times_millionths(price, shares))
                .ok_or(LegEstimateCause::BadFill)?;
        }
        if filled != leg.contracts {
            return Err(LegEstimateCause::PartialFills);
        }
        cash.push(if leg.side > 0 { -value } else { value });
    }
    let residual = premium - cash.iter().copied().sum::<Amount>();
    let contracts: i128 = legs.iter().map(|l| i128::from(l.contracts)).sum();
    let tolerance = i64::try_from(contracts * LEG_RESIDUAL_CENTS_PER_CONTRACT / 1_000_000)
        .map_err(|_| LegEstimateCause::BadFill)?;
    if residual.abs() > Amount::from_cents(tolerance) {
        return Err(LegEstimateCause::OffPremium);
    }
    let closing = legs.iter().any(|l| l.effect == Effect::Closing);
    let takers: Vec<usize> = (0..legs.len())
        .filter(|&i| !closing || legs[i].effect == Effect::Closing)
        .collect();
    let weights: Vec<i64> = takers.iter().map(|&i| legs[i].contracts).collect();
    for (&i, part) in takers.iter().zip(realized::split_by(residual, &weights)) {
        cash[i] += part;
    }
    if legs.iter().zip(&cash).any(|(leg, c)| leg.against_side(*c)) {
        return Err(LegEstimateCause::AgainstSide);
    }
    Ok(cash)
}

/// The fallback when a multi-leg order's legs carry no usable executions
/// (a capture taken without `--executions`): the net premium is
/// apportioned so every leg's cash runs with its side and the legs sum to
/// the premium exactly. A debit is paid by the bought legs and a credit
/// received by the sold legs — the opening ones among them when any open
/// — by contracts; every other leg trades at no premium. So a roll's
/// closing leg closes at no cash, the reading the engine already gives a
/// contract that lapses (a full-premium gain or loss on the old contract),
/// and the new contract's basis carries the net. Cash is conserved: over
/// the legs' lives the order realizes exactly its premium, and only the
/// split between the old contract and the new one (so the year, and the
/// wash test, each lands in) is estimated. `None` when no leg can carry
/// the premium's direction.
fn apportion_by_rule(legs: &[Leg], premium: Amount) -> Option<Vec<Amount>> {
    let mut cash = vec![Amount::ZERO; legs.len()];
    if premium.is_zero() {
        return Some(cash);
    }
    let carries = |leg: &Leg| !leg.against_side(premium);
    let opening: Vec<usize> = (0..legs.len())
        .filter(|&i| carries(&legs[i]) && legs[i].effect == Effect::Opening)
        .collect();
    let carriers: Vec<usize> = if opening.is_empty() {
        (0..legs.len()).filter(|&i| carries(&legs[i])).collect()
    } else {
        opening
    };
    if carriers.is_empty() {
        return None;
    }
    let weights: Vec<i64> = carriers.iter().map(|&i| legs[i].contracts).collect();
    for (&i, part) in carriers.iter().zip(realized::split_by(premium, &weights)) {
        cash[i] = part;
    }
    Some(cash)
}

/// A decimal string without trailing zeros in its fraction (`"1.50000000"`
/// → `"1.5"`), so a provider price padded past six places still fits the
/// six-place parser.
fn trim_fraction(raw: &str) -> String {
    if raw.contains('.') {
        raw.trim_end_matches('0').trim_end_matches('.').to_string()
    } else {
        raw.to_string()
    }
}

/// One rhd `option-event-list/v1` row (an exercise, assignment or
/// expiration — robinhood-cli docs/api.md §3.10) → a typed [`Trade`] on the
/// option contract, keyed like the options orders (`chain expiry type
/// strike`) so it closes the lots they opened.
///
/// Pub 550 ("Options") decides the shape:
/// - **expiration**: the contract closes at no cash on the event date, so a
///   long lot realizes the premium paid as a loss and a short lot the
///   premium received as a gain. The row does not say which side lapsed, so
///   the quantity is unsigned and the engine closes whichever side is open
///   ([`Effect::Expiration`]).
/// - **exercise** (only a holder exercises) closes a long lot, and an
///   **assignment** (only a writer is assigned) a short one, with no gain or
///   loss on the option: the shares the event moved ride along as a
///   [`Delivery`] carrying the event's cash, and the engine folds the
///   closed lots' premium into it — the basis of shares received, the amount
///   realized on shares delivered.
/// - an exercise or assignment that moved **no shares** settled in cash (an
///   index option): the cash closes the option like a sale.
///
/// The event's cash (`cash_amount`) is the provider's net figure — an
/// assignment's is net of the share sale's fees — signed by cash flow and
/// cross-checked against the share side: shares received for cash in, or
/// delivered for cash out, is Malformed, never mis-signed. Only `confirmed`
/// rows are events that happened (every live row was); another state is
/// unexecuted and an absent one unknown, the rhd state rule.
pub(super) fn lift_rhd_option_event_row(row: &Value) -> Lifted {
    match row.get("state").and_then(Value::as_str) {
        Some("confirmed") => {}
        Some(_) => return Lifted::Unexecuted,
        None => return Lifted::UnknownState,
    }
    let str_of = |k: &str| row.get(k).and_then(Value::as_str);
    let strike = row
        .get("strike_price")
        .and_then(|m| m.get("amount"))
        .and_then(Value::as_str);
    let (Some(chain), Some(expiry), Some(opt_type), Some(strike), Some(date)) = (
        str_of("symbol"),
        str_of("expiration_date"),
        str_of("option_type"),
        strike,
        str_of("date").and_then(|d| d.get(..10)),
    ) else {
        return Lifted::Malformed;
    };
    let Some(contracts) = str_of("quantity").and_then(parse_rhd_qty) else {
        return Lifted::Malformed;
    };
    if contracts <= 0 {
        return Lifted::Malformed;
    }
    let contract = contract_key(chain, expiry, opt_type, strike);
    // An expiration moves no cash; every other event's cash is its
    // settlement, required — a missing figure is never read as zero.
    let cash = match (str_of("event_type"), money_amount(row.get("cash_amount"))) {
        (Some("expiration"), _) => Amount::ZERO,
        (_, Some(cash)) => cash,
        (_, None) => return Lifted::Malformed,
    };
    let trade = |quantity: i64, net_amount: Amount, effect: Effect, delivery| Trade {
        date: date.to_string(),
        symbol: contract.clone(),
        quantity,
        net_amount,
        effect,
        valid: true,
        expires: Some(expiry.to_string()),
        signing: CashSigning::DerivedAtLift,
        // The event row is dated, not timed.
        time: None,
        delivery,
        account: None,
        transfer: None,
        split: None,
        restated: None,
        lot: None,
    };
    // Closing a long is a sell (negative), closing a short a buy.
    let closing = match str_of("event_type") {
        Some("expiration") => {
            return Lifted::Trade(trade(contracts, Amount::ZERO, Effect::Expiration, None));
        }
        Some("exercise") => -contracts,
        Some("assignment") => contracts,
        _ => return Lifted::Malformed,
    };
    let deliveries = row
        .get("deliveries")
        .and_then(Value::as_array)
        .map(Vec::as_slice)
        .unwrap_or_default();
    let delivery = match deliveries {
        [] => None,
        [leg] => {
            let leg_str = |k: &str| leg.get(k).and_then(Value::as_str);
            let (Some(symbol), Some(shares)) = (
                leg_str("symbol"),
                leg_str("quantity").and_then(parse_rhd_qty),
            ) else {
                return Lifted::Malformed;
            };
            let quantity = match leg_str("side") {
                Some("buy") if shares > 0 && !cash.is_positive() => shares,
                Some("sell") if shares > 0 && !cash.is_negative() => -shares,
                _ => return Lifted::Malformed,
            };
            Some(Delivery {
                symbol: symbol.to_string(),
                quantity,
                net_amount: cash,
            })
        }
        // One event moving several share legs is a shape no live row had;
        // splitting its one cash figure between them would be a guess.
        _ => return Lifted::Malformed,
    };
    match delivery {
        Some(d) => Lifted::Trade(trade(closing, Amount::ZERO, Effect::Closing, Some(d))),
        // Cash-settled: a holder receives cash, a writer pays it.
        None => {
            let wrong_way =
                (closing < 0 && cash.is_negative()) || (closing > 0 && cash.is_positive());
            if wrong_way {
                return Lifted::Malformed;
            }
            Lifted::Trade(trade(closing, cash, Effect::Closing, None))
        }
    }
}

/// The instrument a NON-trade row names (a schw RECEIVE_AND_DELIVER expiry,
/// an alp OPEXP/OPASN/OPEXC activity), when it is a § 1256 contract — so a
/// § 1256 position that only ever expired or was assigned still reaches the
/// engine's detection. Every registered dialect carries the instrument in a
/// top-level `symbol`; an OCC-shaped one normalizes to the canonical
/// contract key, which is also what marks it an option.
pub(super) fn non_trade_section_1256(row: &Value) -> Option<realized::Instrument> {
    let raw = row.get("symbol").and_then(Value::as_str)?;
    let (symbol, expires) = normalize_occ_symbol(raw);
    let is_option = expires.is_some();
    realized::section_1256_kind(&symbol, is_option)?;
    Some(realized::Instrument { symbol, is_option })
}

/// One `brokerage-transaction-list/v1` row (the brokerage profile: schw,
/// etrd, fid) → a typed [`Trade`]. The fields the pairing needs (symbol,
/// quantity, net_amount, a recognized position_effect) are required;
/// `status` is optional (absent reads as valid — the engine skips and
/// counts any explicit non-VALID). The row's account is the reader's
/// (`provider_trades`), through the registry's account reading.
pub(super) fn lift_brokerage_row(row: &Value) -> Lifted {
    match row.get("type").and_then(Value::as_str) {
        Some("TRADE") => {}
        Some("RECEIVE_AND_DELIVER") => return lift_brokerage_delivery(row),
        _ => return Lifted::NonTrade,
    }
    let str_of = |k: &str| row.get(k).and_then(Value::as_str);
    let effect = match str_of("position_effect") {
        Some("OPENING") => Effect::Opening,
        Some("CLOSING") => Effect::Closing,
        _ => return Lifted::Malformed,
    };
    let (Some(symbol), Some(qty_raw)) = (str_of("symbol"), str_of("quantity")) else {
        return Lifted::Malformed;
    };
    let Some(quantity) = realized::parse_qty(qty_raw) else {
        return Lifted::Malformed;
    };
    let Some(net_amount) = row
        .pointer("/net_amount/amount")
        .and_then(Value::as_str)
        .and_then(|s| Amount::parse(s).ok())
    else {
        return Lifted::Malformed;
    };
    // OCC option symbols normalize to the cross-brokerage contract identity
    // (and carry their expiry into the unresolved-options rail); equities
    // pass through verbatim.
    let (symbol, expires) = normalize_occ_symbol(symbol);
    let trade = Trade {
        date: str_of("date").unwrap_or_default().to_string(),
        // Date-only: a day's rows keep the feed's order, and the engine
        // places a close after the same-day opening it closes.
        time: None,
        symbol,
        quantity,
        net_amount,
        effect,
        valid: str_of("status").map(|s| s == "VALID").unwrap_or(true),
        expires,
        // The profile publishes the signed figure raw (a buy's cash is
        // negative) — the engine's quantity-opposes-cash convention applies.
        signing: CashSigning::Raw,
        delivery: None,
        account: None,
        transfer: None,
        split: None,
        restated: None,
        lot: None,
    };
    // The shares an exercise or assignment moved (fid's `YOU SOLD ASSIGNED
    // CALLS …`): joined to the option leg by the reader.
    match str_of("option_event") {
        Some("assignment" | "exercise") => Lifted::ShareLeg(trade),
        _ => Lifted::Trade(trade),
    }
}

/// One `RECEIVE_AND_DELIVER` row of the brokerage profile: what the
/// realized replay reads of it (the predecessor's docs/integrations/cli-gaps.md, "Corporate
/// actions and option events"), by its `activity_type`.
///
/// - `expiration`: the contracts close at no cash, on whichever side the
///   book holds ([`Effect::Expiration`]).
/// - `assignment` / `exercise`: the option leg closes, the writer's
///   (assignment) or the holder's (exercise) side; the reader joins it to
///   the share leg of the same day.
/// - `split`: one leg of a split ([`Effect::Split`]): the old shares out
///   (negative), the new in (positive), with the action's id and ratio.
/// - `cash_in_lieu`: the cash for a split's fractional share.
///
/// Every other row (a transfer, a merger, a redemption) is no trade here.
fn lift_brokerage_delivery(row: &Value) -> Lifted {
    let str_of = |k: &str| row.get(k).and_then(Value::as_str);
    let date = str_of("date").unwrap_or_default().to_string();
    let base = |symbol: String, quantity: i64, net_amount: Amount, effect: Effect| Trade {
        date: date.clone(),
        time: None,
        expires: normalize_occ_symbol(&symbol).1,
        symbol: normalize_occ_symbol(&symbol).0,
        quantity,
        net_amount,
        effect,
        valid: str_of("status").map(|s| s == "VALID").unwrap_or(true),
        signing: CashSigning::DerivedAtLift,
        delivery: None,
        account: None,
        transfer: None,
        split: None,
        restated: None,
        lot: None,
    };
    let quantity = str_of("quantity").and_then(realized::parse_qty);
    let cash = row
        .pointer("/net_amount/amount")
        .and_then(Value::as_str)
        .and_then(|s| Amount::parse(s).ok());
    match str_of("activity_type") {
        Some("expiration") => {
            let (Some(symbol), Some(q)) = (str_of("symbol"), quantity.filter(|q| *q != 0)) else {
                return Lifted::Malformed;
            };
            // Unsigned: the open lots decide the side ([`Effect::Expiration`]).
            Lifted::Trade(base(
                symbol.to_string(),
                q.abs(),
                Amount::ZERO,
                Effect::Expiration,
            ))
        }
        Some(event @ ("assignment" | "exercise")) => {
            let (Some(symbol), Some(q)) = (str_of("symbol"), quantity.filter(|q| *q != 0)) else {
                return Lifted::Malformed;
            };
            // An assignment closes a written contract (contracts come back
            // in), an exercise a held one (they go out).
            let closing = if event == "assignment" {
                q.abs()
            } else {
                -q.abs()
            };
            // No amount is no cash; an amount that does not parse is a row
            // the lift cannot read, never a zero premium.
            let net = match (row.get("net_amount"), cash) {
                (None | Some(Value::Null), _) => Amount::ZERO,
                (Some(_), Some(c)) => c,
                (Some(_), None) => return Lifted::Malformed,
            };
            Lifted::OptionEvent(base(symbol.to_string(), closing, net, Effect::Closing))
        }
        Some(kind @ ("split" | "cash_in_lieu")) => {
            let cash_in_lieu = kind == "cash_in_lieu";
            let ratio = row.get("split_ratio").and_then(|r| {
                let part = |k: &str| {
                    r.get(k)
                        .and_then(Value::as_str)
                        .and_then(realized::parse_qty)
                };
                realized::Ratio::of(part("new")?, part("old")?)
            });
            let leg = realized::SplitLeg {
                action: str_of("corporate_action_id").map(str::to_string),
                ratio,
                cusip: str_of("cusip").map(str::to_string),
                cash_in_lieu,
            };
            let symbol = str_of("symbol").unwrap_or_default().to_string();
            let (quantity, net) = if cash_in_lieu {
                let Some(cash) = cash else {
                    return Lifted::Malformed;
                };
                (0, cash)
            } else {
                // A leg's `net_amount` is the broker's valuation of the
                // shares (fid), never cash moved.
                let Some(q) = quantity.filter(|q| *q != 0) else {
                    return Lifted::Malformed;
                };
                (q, Amount::ZERO)
            };
            let mut t = base(symbol, quantity, net, Effect::Split);
            t.split = Some(leg);
            Lifted::Trade(t)
        }
        // Not a split, cash in lieu or option event (or a row its CLI did
        // not class, which the reader names when it asked for deliveries).
        _ => Lifted::NonTrade,
    }
}

/// One alp `transaction-list/v1` row → a typed [`Trade`]. The rows are
/// VERBATIM Alpaca activities (docs/api.md in alpaca-cli): `FILL` rows are
/// executions (each partial fill is its own row with its own price/qty —
/// summing per-row is exact); every other `activity_type` (DIV, INT, CSD,
/// FEE, OPEXP, …) is non-trade HERE — the income capture owns the
/// DIV*/INT* slice.
///
/// The cash flow is DERIVED — Alpaca fills carry no notional and no
/// per-fill fees — as `price × qty × contract multiplier`, signed by side.
/// The multiplier is the load-bearing part: an OPTION fill's price is
/// per-SHARE while the position is in 100-share contracts, so bare
/// price × qty would understate its cash 100×, silently. Option symbols
/// are recognized by the same OCC tail the schw normalizer parses
/// (Alpaca's are the unpadded OCC form), which also gives the contract
/// its cross-brokerage identity and expiry. Overflow in the multiply
/// degrades to Malformed (counted), never wraps — the inputs are
/// untrusted magnitudes.
pub(super) fn lift_alp_fill_row(row: &Value) -> Lifted {
    if row.get("activity_type").and_then(Value::as_str) != Some("FILL") {
        return Lifted::NonTrade;
    }
    let str_of = |k: &str| row.get(k).and_then(Value::as_str);
    let (Some(symbol), Some(side), Some(qty_raw), Some(price_raw), Some(when)) = (
        str_of("symbol"),
        str_of("side"),
        str_of("qty"),
        str_of("price"),
        str_of("transaction_time"),
    ) else {
        return Lifted::Malformed;
    };
    let Some(qty_mag) = realized::parse_qty(qty_raw) else {
        return Lifted::Malformed;
    };
    // Alpaca publishes fill prices at sub-cent precision ("123.4567"): parse
    // to micro-dollars and round ONCE on the price × quantity product below.
    // A cents-only parse here silently dropped every such fill as malformed —
    // a missing BUY lot overstates the realized gain on its later sale.
    let Ok(price_micro) = Amount::parse_micro_dollars(price_raw) else {
        return Lifted::Malformed;
    };
    if qty_mag <= 0 || price_micro.is_negative() {
        // Activities publish magnitude + side; a signed or zero qty is a
        // shape this lift doesn't understand.
        return Lifted::Malformed;
    }
    // OCC-shaped symbols are options: canonical cross-brokerage identity,
    // an expiry for the unresolved rail, and the 100-share multiplier.
    let (symbol, expires) = normalize_occ_symbol(symbol);
    let multiplier: i64 = if expires.is_some() { 100 } else { 1 };
    let Some(magnitude) = qty_mag
        .checked_mul(multiplier)
        .and_then(|scaled| Amount::from_micro_times_millionths(price_micro, scaled))
    else {
        return Lifted::Malformed;
    };
    let (quantity, net_amount) = match side {
        "buy" => (qty_mag, -magnitude),
        "sell" | "sell_short" => (-qty_mag, magnitude),
        _ => return Lifted::Malformed,
    };
    Lifted::Trade(Trade {
        // transaction_time is an ISO datetime; the engine's date is day-only.
        date: when.get(..10).unwrap_or_default().to_string(),
        time: datetime_of(Some(when)),
        symbol,
        quantity,
        net_amount,
        effect: Effect::Infer,
        // An activity row exists only for an actual execution.
        valid: true,
        expires,
        signing: CashSigning::DerivedAtLift,
        delivery: None,
        account: None,
        transfer: None,
        split: None,
        restated: None,
        lot: None,
    })
}

/// One verbatim Alpaca activity row: a FILL is a trade
/// ([`lift_alp_fill_row`]); an `ACATS` row is shares moved in kind, a
/// transfer; a `FEE` row of sub-type `ACATSOUT` is the outgoing-transfer
/// fee. Every other activity (the `ACATC` cash leg, the regulatory fees)
/// is a non-trade row.
///
/// The ACATS share leg: `date`, `symbol`, a signed `qty`
/// (negative out), `net_amount` "0", and a `price` that is the transfer's
/// valuation, not anyone's basis, so it is never read.
pub(super) fn lift_alp_activity_row(row: &Value) -> Lifted {
    let str_of = |k: &str| row.get(k).and_then(Value::as_str);
    match str_of("activity_type") {
        Some("FILL") => lift_alp_fill_row(row),
        Some("ACATS") => {
            let (Some(symbol), Some(qty), Some(date)) = (
                str_of("symbol").filter(|s| !s.is_empty()),
                str_of("qty").and_then(realized::parse_qty),
                str_of("date").and_then(|d| d.get(..10)),
            ) else {
                return Lifted::Malformed;
            };
            if qty == 0 {
                return Lifted::Malformed;
            }
            let (symbol, expires) = normalize_occ_symbol(symbol);
            Lifted::Trade(transfer_trade(
                date,
                symbol,
                qty,
                expires,
                str_of("id").map(str::to_string),
            ))
        }
        Some("FEE") if str_of("activity_sub_type") == Some("ACATSOUT") => {
            let (Some(date), Some(net)) = (
                str_of("date").and_then(|d| d.get(..10)),
                str_of("net_amount").and_then(|n| Amount::parse_valuation(n).ok()),
            ) else {
                return Lifted::Malformed;
            };
            Lifted::TransferFee {
                date: date.to_string(),
                amount: net.abs(),
                reference: str_of("id").map(str::to_string),
            }
        }
        _ => Lifted::NonTrade,
    }
}

/// A transfer-in-kind row: shares moved with no cash. Its account is
/// stamped by the reader ([`super::provider_trades`]).
fn transfer_trade(
    date: &str,
    symbol: String,
    quantity: i64,
    expires: Option<String>,
    reference: Option<String>,
) -> Trade {
    Trade {
        date: date.to_string(),
        time: None,
        symbol,
        quantity,
        net_amount: Amount::ZERO,
        effect: Effect::Transfer,
        valid: true,
        expires,
        // No cash to sign; only the zero-quantity floor applies.
        signing: CashSigning::DerivedAtLift,
        delivery: None,
        account: None,
        transfer: Some(realized::TransferLeg {
            reference,
            ..realized::TransferLeg::default()
        }),
        split: None,
        restated: None,
        lot: None,
    }
}

/// One rhd `acats-transfer-list/v1` item → one transfer row per equity
/// asset leg (robinhood-cli docs/api.md, ACATS): `direction` `incoming`
/// or `outgoing` signs the quantity; only a `settled` transfer moved
/// anything (a rejected or pending one is unexecuted, a missing state
/// unknown). Cash legs are not shares. Robinhood's listing carries no cost
/// basis, so the basis comes from the sending broker's side, which the
/// engine links. A leg whose symbol did not resolve keeps its instrument id
/// as its symbol, so it is named rather than dropped.
pub(super) fn lift_rhd_acats_row(row: &Value) -> Lifted {
    let str_of = |k: &str| row.get(k).and_then(Value::as_str);
    match str_of("state") {
        Some("settled") => {}
        Some(_) => return Lifted::Unexecuted,
        None => return Lifted::UnknownState,
    }
    let sign = match str_of("direction") {
        Some("incoming") => 1,
        Some("outgoing") => -1,
        _ => return Lifted::Malformed,
    };
    let Some(date) = str_of("date").and_then(|d| d.get(..10)) else {
        return Lifted::Malformed;
    };
    let reference = str_of("id").map(str::to_string);
    let mut trades = Vec::new();
    for asset in row
        .get("assets")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
    {
        let field = |k: &str| asset.get(k).and_then(Value::as_str);
        if field("asset_type") != Some("equity") {
            continue;
        }
        let Some(qty) = field("quantity").and_then(parse_rhd_qty).filter(|q| *q > 0) else {
            return Lifted::Malformed;
        };
        // A short position moved is not shares held; nothing to carry.
        if field("direction") == Some("short") {
            continue;
        }
        let symbol = match (field("symbol"), field("instrument_id")) {
            (Some(s), _) if !s.is_empty() => s.to_string(),
            (_, Some(id)) => format!("instrument {id}"),
            _ => return Lifted::Malformed,
        };
        trades.push(transfer_trade(
            date,
            symbol,
            sign * qty,
            None,
            reference.clone(),
        ));
    }
    match trades.len() {
        0 => Lifted::NonTrade,
        1 => Lifted::Trade(trades.remove(0)),
        _ => Lifted::Legs {
            trades,
            estimated: None,
        },
    }
}

/// One rhd `split-payment-list/v1` item, a split as paid into one account
/// (robinhood-cli docs/api.md §3.15), lifted to the split engine's two
/// legs: the old shares out and the new shares in, tied by the split's id
/// and carrying its ratio. Only a `paid` row moved shares (another state
/// is unexecuted, a missing one unknown). A row whose shares or ratio do
/// not read is malformed, never a split of nothing. An instrument whose
/// ticker did not resolve keeps its id as its symbol, so it is named.
pub(super) fn lift_rhd_split_row(row: &Value) -> Lifted {
    let str_of = |k: &str| row.get(k).and_then(Value::as_str).filter(|s| !s.is_empty());
    match str_of("state") {
        Some("paid") => {}
        Some(_) => return Lifted::Unexecuted,
        None => return Lifted::UnknownState,
    }
    let Some(date) = str_of("date").and_then(|d| d.get(..10)) else {
        return Lifted::Malformed;
    };
    let shares = |k: &str| str_of(k).and_then(parse_rhd_qty).filter(|q| *q > 0);
    let (Some(old_shares), Some(new_shares)) = (shares("old_shares"), shares("new_shares")) else {
        return Lifted::Malformed;
    };
    let ratio = row.get("split_ratio").and_then(|r| {
        let part = |k: &str| r.get(k).and_then(Value::as_str).and_then(parse_rhd_qty);
        realized::Ratio::of(part("new")?, part("old")?)
    });
    let Some(ratio) = ratio else {
        return Lifted::Malformed;
    };
    let named = |symbol: &str, id: &str| match (str_of(symbol), str_of(id)) {
        (Some(s), _) => Some(s.to_string()),
        (None, Some(id)) => Some(format!("instrument {id}")),
        (None, None) => None,
    };
    let Some(new_symbol) = named("symbol", "instrument_id") else {
        return Lifted::Malformed;
    };
    // The old instrument only when the split moved the shares to another.
    let old_symbol = match str_of("old_instrument_id") {
        Some(_) => match named("old_symbol", "old_instrument_id") {
            Some(s) => s,
            None => return Lifted::Malformed,
        },
        None => new_symbol.clone(),
    };
    let action = str_of("corporate_action_id")
        .or_else(|| str_of("id"))
        .map(str::to_string);
    let leg = |symbol: String, quantity: i64| {
        let mut t = Trade {
            date: date.to_string(),
            time: None,
            symbol,
            quantity,
            net_amount: Amount::ZERO,
            effect: Effect::Split,
            valid: true,
            expires: None,
            signing: CashSigning::DerivedAtLift,
            delivery: None,
            account: None,
            transfer: None,
            split: None,
            restated: None,
            lot: None,
        };
        t.split = Some(realized::SplitLeg {
            action: action.clone(),
            ratio: Some(ratio),
            cusip: None,
            cash_in_lieu: false,
        });
        t
    };
    Lifted::Legs {
        trades: vec![leg(old_symbol, -old_shares), leg(new_symbol, new_shares)],
        estimated: None,
    }
}

#[cfg(test)]
mod tests;
