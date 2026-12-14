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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::estimate::realized::ProviderTrades;
    use serde_json::json;

    /// The brokerage profile's `RECEIVE_AND_DELIVER` rows: each kind lifts
    /// to its event, and a row missing what its kind needs is malformed,
    /// never read as zero.
    #[test]
    fn brokerage_delivery_rows_lift_by_kind_and_refuse_what_they_cannot_read() {
        let row = |extra: Value| {
            let mut r = json!({ "id": "d1", "date": "2026-03-20",
                                "type": "RECEIVE_AND_DELIVER" });
            for (k, v) in extra.as_object().unwrap() {
                r[k] = v.clone();
            }
            lift_brokerage_row(&r)
        };
        let call = "SAMPL 260320C00055000";
        let Lifted::Trade(t) = row(json!({ "activity_type": "expiration",
                                           "symbol": call, "quantity": "-2" }))
        else {
            panic!("an expiry is a trade");
        };
        assert_eq!((t.effect, t.quantity), (Effect::Expiration, 2_000_000));
        let event = |kind: &str, net: Value| {
            let mut r = json!({ "activity_type": kind, "symbol": call, "quantity": "1" });
            if !net.is_null() {
                r["net_amount"] = net;
            }
            row(r)
        };
        let Lifted::OptionEvent(a) = event("assignment", Value::Null) else {
            panic!("an assignment is an option event");
        };
        let Lifted::OptionEvent(x) = event("exercise", json!({"amount": "0.00"})) else {
            panic!("an exercise is an option event");
        };
        // A writer's contracts come back in; a holder's go out.
        assert_eq!((a.quantity, x.quantity), (1_000_000, -1_000_000));
        assert_eq!(a.effect, Effect::Closing);
        assert!(matches!(
            event("assignment", json!({"amount": "n/a"})),
            Lifted::Malformed
        ));
        for bad in [
            json!({ "activity_type": "expiration", "quantity": "2" }),
            json!({ "activity_type": "expiration", "symbol": call, "quantity": "0" }),
            json!({ "activity_type": "assignment", "symbol": call }),
            json!({ "activity_type": "cash_in_lieu", "symbol": "SAMPL" }),
            json!({ "activity_type": "split", "symbol": "SAMPL", "quantity": "0" }),
        ] {
            assert!(matches!(row(bad.clone()), Lifted::Malformed), "{bad}");
        }
        assert!(matches!(
            row(json!({ "activity_type": "Transfer of security" })),
            Lifted::NonTrade
        ));
        let Lifted::Trade(cash) = row(json!({ "activity_type": "cash_in_lieu",
            "symbol": "SAMPL", "corporate_action_id": "x",
            "net_amount": {"amount": "5.50", "currency": "USD"} }))
        else {
            panic!("cash in lieu is a split row");
        };
        assert_eq!((cash.effect, cash.quantity), (Effect::Split, 0));
        assert!(cash.split.as_ref().is_some_and(|s| s.cash_in_lieu));
    }

    /// alp's transfer activities: the ACATS share leg is a transfer signed
    /// as the wire signs it (negative out), the outgoing-transfer fee is a
    /// positive fee, and every other fee and the ACATC cash leg are
    /// non-trade rows.
    #[test]
    fn alp_transfer_activities_lift_to_transfers_and_the_fee() {
        let out = json!({ "id": "a1", "activity_type": "ACATS", "date": "2026-03-02",
                          "symbol": "SAMPL", "qty": "-4", "price": "130.00",
                          "net_amount": "0" });
        let Lifted::Trade(t) = lift_alp_activity_row(&out) else {
            panic!("an ACATS share leg is a transfer");
        };
        assert_eq!(t.effect, Effect::Transfer);
        assert_eq!(t.quantity, -4_000_000);
        assert_eq!(
            t.net_amount,
            Amount::ZERO,
            "the price is a valuation, not cash"
        );
        assert_eq!(t.date, "2026-03-02");
        assert_eq!(t.transfer.and_then(|l| l.reference).as_deref(), Some("a1"));
        let mut zero = out.clone();
        zero["qty"] = json!("0");
        assert!(matches!(lift_alp_activity_row(&zero), Lifted::Malformed));
        for key in ["symbol", "date", "qty"] {
            let mut missing = out.clone();
            missing.as_object_mut().unwrap().remove(key);
            assert!(
                matches!(lift_alp_activity_row(&missing), Lifted::Malformed),
                "{key}"
            );
        }

        let fee = json!({ "id": "a2", "activity_type": "FEE",
                          "activity_sub_type": "ACATSOUT", "date": "2026-03-02",
                          "net_amount": "-25" });
        let Lifted::TransferFee { amount, date, .. } = lift_alp_activity_row(&fee) else {
            panic!("the outgoing-transfer fee is named");
        };
        assert_eq!(amount, Amount::parse("25.00").unwrap());
        assert_eq!(date, "2026-03-02");
        let mut regulatory = fee.clone();
        regulatory["activity_sub_type"] = json!("REG");
        assert!(matches!(
            lift_alp_activity_row(&regulatory),
            Lifted::NonTrade
        ));
        let cash = json!({ "id": "a3", "activity_type": "ACATC", "date": "2026-03-02",
                           "net_amount": "-10.00" });
        assert!(matches!(lift_alp_activity_row(&cash), Lifted::NonTrade));
    }

    /// rhd's ACATS listing: a settled transfer's long equity legs are
    /// transfer rows signed by direction; a pending or rejected one moved
    /// nothing, a missing state is unknown, a short leg and a cash leg are
    /// not shares held, and an unresolved symbol keeps the instrument id.
    #[test]
    fn rhd_acats_rows_lift_to_signed_transfer_legs() {
        let row = json!({ "id": "t1", "date": "2026-03-02", "state": "settled",
        "direction": "outgoing", "assets": [
            { "asset_type": "equity", "symbol": "SAMPL", "quantity": "3",
              "direction": "long" },
            { "asset_type": "equity", "symbol": "SHRT", "quantity": "1",
              "direction": "short" },
            { "asset_type": "cash", "quantity": "1.50", "direction": "long",
              "currency": "USD" }
        ]});
        let Lifted::Trade(t) = lift_rhd_acats_row(&row) else {
            panic!("one long equity leg lifts to one transfer");
        };
        assert_eq!(t.effect, Effect::Transfer);
        assert_eq!(t.quantity, -3_000_000);
        assert_eq!(t.symbol, "SAMPL");
        assert_eq!(t.transfer.and_then(|l| l.reference).as_deref(), Some("t1"));
        let mut incoming = row.clone();
        incoming["direction"] = json!("incoming");
        incoming["assets"][0]["symbol"] = json!(null);
        incoming["assets"][0]["instrument_id"] = json!("00000000-0000-4000-8000-000000000001");
        let Lifted::Trade(t) = lift_rhd_acats_row(&incoming) else {
            panic!("an incoming leg lifts");
        };
        assert_eq!(t.quantity, 3_000_000);
        assert_eq!(t.symbol, "instrument 00000000-0000-4000-8000-000000000001");
        for state in ["pending", "rejected"] {
            let mut unsettled = row.clone();
            unsettled["state"] = json!(state);
            assert!(matches!(lift_rhd_acats_row(&unsettled), Lifted::Unexecuted));
        }
        let mut stateless = row.clone();
        stateless.as_object_mut().unwrap().remove("state");
        assert!(matches!(
            lift_rhd_acats_row(&stateless),
            Lifted::UnknownState
        ));
        let mut zero = row.clone();
        zero["assets"][0]["quantity"] = json!("0");
        assert!(matches!(lift_rhd_acats_row(&zero), Lifted::Malformed));
        for direction in [json!("sideways"), json!(null)] {
            let mut odd = row.clone();
            odd["direction"] = direction;
            assert!(matches!(lift_rhd_acats_row(&odd), Lifted::Malformed));
        }
        let mut cash_only = row.clone();
        cash_only["assets"] = json!([{ "asset_type": "cash", "quantity": "2.00" }]);
        assert!(matches!(lift_rhd_acats_row(&cash_only), Lifted::NonTrade));
    }

    /// The alp FILL lift: cash derived exactly (price × qty, signed by
    /// side), dates truncated from the activity datetime, non-FILL
    /// activities non-trade, and the malformed shapes named.
    #[test]
    fn alp_fill_rows_derive_signed_cash_and_pass_non_trades_through() {
        let buy = json!({
            "id": "a1", "activity_type": "FILL",
            "transaction_time": "2026-04-01T14:30:00Z", "type": "fill",
            "price": "100.00", "qty": "10", "side": "buy", "symbol": "SAMPA"
        });
        let Lifted::Trade(t) = lift_alp_fill_row(&buy) else {
            panic!("a FILL must lift");
        };
        assert_eq!(t.date, "2026-04-01");
        assert_eq!(
            t.time.as_ref().map(ToString::to_string).as_deref(),
            Some("2026-04-01T14:30:00.000000000Z")
        );
        assert_eq!(t.quantity, 10_000_000);
        assert_eq!(t.net_amount, Amount::parse("-1000.00").unwrap());
        assert_eq!(t.effect, Effect::Infer);
        assert_eq!(t.signing, CashSigning::DerivedAtLift);

        // A fractional sell: 0.5 × 123.45 = 61.725 → 61.73 (half away).
        let sell = json!({
            "id": "a2", "activity_type": "FILL",
            "transaction_time": "2026-04-02T10:00:00Z", "type": "partial_fill",
            "price": "123.45", "qty": "0.5", "side": "sell", "symbol": "SAMPA"
        });
        let Lifted::Trade(t) = lift_alp_fill_row(&sell) else {
            panic!("a partial fill is an execution slice");
        };
        assert_eq!(t.quantity, -500_000);
        assert_eq!(t.net_amount, Amount::parse("61.73").unwrap());

        // Sub-cent fill prices are Alpaca's normal precision, not a malformed
        // row: 3 × 12.3456 = 37.0368 → $37.04, rounded once on the product.
        // (A cents-only parse dropped these BUYs, losing the lot's basis.)
        let sub_cent = json!({
            "id": "a2b", "activity_type": "FILL",
            "transaction_time": "2026-02-19T15:00:00Z", "type": "fill",
            "price": "12.3456", "qty": "3", "side": "buy", "symbol": "SAMPL"
        });
        let Lifted::Trade(t) = lift_alp_fill_row(&sub_cent) else {
            panic!("a sub-cent price is provider precision, not malformed");
        };
        assert_eq!(t.quantity, 3_000_000);
        assert_eq!(t.net_amount, Amount::parse("-37.04").unwrap());

        // An OPTION fill (unpadded OCC symbol): the contract multiplier
        // applies — 2 contracts × $1.50/share × 100 = $300.00 — and the
        // symbol normalizes to the cross-brokerage identity with expiry.
        let opt = json!({
            "id": "a3", "activity_type": "FILL",
            "transaction_time": "2026-05-01T10:00:00Z", "type": "fill",
            "price": "1.50", "qty": "2", "side": "sell",
            "symbol": "SAMPA260619C00055000"
        });
        let Lifted::Trade(t) = lift_alp_fill_row(&opt) else {
            panic!("an option FILL must lift");
        };
        assert_eq!(t.symbol, "SAMPA 2026-06-19 call 55.00");
        assert_eq!(t.expires.as_deref(), Some("2026-06-19"));
        assert_eq!(t.quantity, -2_000_000, "quantity stays in contracts");
        assert_eq!(
            t.net_amount,
            Amount::parse("300.00").unwrap(),
            "per-share price × 100-share contracts — the 100x understatement guard"
        );

        // Every non-FILL activity is non-trade HERE (income owns DIV/INT).
        let div = json!({ "id": "d", "activity_type": "DIV", "net_amount": "3.25" });
        assert!(matches!(lift_alp_fill_row(&div), Lifted::NonTrade));

        // A FILL missing its price is malformed — counted, never guessed.
        let bad = json!({
            "id": "x", "activity_type": "FILL",
            "transaction_time": "2026-04-01T00:00:00Z",
            "qty": "1", "side": "buy", "symbol": "SAMPA"
        });
        assert!(matches!(lift_alp_fill_row(&bad), Lifted::Malformed));
    }

    /// OCC symbols normalize to the SAME canonical contract identity the rhd
    /// lift builds — the requirement that makes wash-sale matching and pair
    /// keys work across brokerages — and carry their expiry; equities pass
    /// through verbatim with none.
    #[test]
    fn occ_symbols_normalize_to_the_cross_brokerage_contract_identity() {
        assert_eq!(
            normalize_occ_symbol("QQQ  260819C00570000"),
            (
                "QQQ 2026-08-19 call 570.00".to_string(),
                Some("2026-08-19".to_string())
            )
        );
        assert_eq!(
            normalize_occ_symbol("F     261218P00012500"),
            (
                "F 2026-12-18 put 12.50".to_string(),
                Some("2026-12-18".to_string())
            )
        );
        // A half-dollar-thousandths strike keeps its precision.
        assert_eq!(
            normalize_occ_symbol("XYZ   270115C00007505").0,
            "XYZ 2027-01-15 call 7.505"
        );
        // Equities (and anything non-OCC) pass through verbatim, no expiry.
        assert_eq!(normalize_occ_symbol("QQQ"), ("QQQ".to_string(), None));
        assert_eq!(normalize_occ_symbol("BRK.B"), ("BRK.B".to_string(), None));
    }

    /// The SAME contract lifted from BOTH providers' realistic payloads keys
    /// byte-identically — the invariant cross-brokerage wash matching and
    /// pairing rest on. schw arrives as an OCC symbol (strike in
    /// thousandths); rhd arrives as leg fields whose strike Money can carry
    /// any decimal padding ("570", "570.0000") and whose type casing is not
    /// load-bearing.
    #[test]
    fn schw_and_rhd_lifts_key_the_same_contract_identically() {
        let schw = json!({ "type": "TRADE", "date": "2026-08-01",
            "symbol": "QQQ  260819C00570000", "quantity": "-1",
            "position_effect": "CLOSING",
            "net_amount": { "amount": "125.00", "currency": "USD" } });
        let Lifted::Trade(schw_trade) = lift_brokerage_row(&schw) else {
            panic!("schw row lifts");
        };
        assert_eq!(schw_trade.expires.as_deref(), Some("2026-08-19"));
        for (strike, opt_type) in [("570.0000", "call"), ("570", "Call"), ("570.00", "CALL")] {
            let rhd = json!({ "date": "2026-08-01T14:00:00Z", "symbol": "QQQ",
                "state": "filled", "direction": "debit", "quantity": "1.00000000",
                "processed_premium": { "amount": "-120.00", "currency": "USD" },
                "legs": [{ "side": "buy", "position_effect": "open",
                           "option_type": opt_type,
                           "strike_price": { "amount": strike, "currency": "USD" },
                           "expiration_date": "2026-08-19", "ratio_quantity": 1 }] });
            let Lifted::Trade(rhd_trade) = lift_rhd_option_row(&rhd) else {
                panic!("rhd row lifts ({strike}/{opt_type})");
            };
            assert_eq!(schw_trade.symbol, rhd_trade.symbol, "{strike}/{opt_type}");
            assert_eq!(rhd_trade.symbol, "QQQ 2026-08-19 call 570.00");
        }
        // A non-ASCII symbol cannot panic the byte-offset OCC parse — it
        // falls back verbatim like every other non-OCC shape.
        assert_eq!(
            normalize_occ_symbol("QQQ  260819C0057000é").0,
            "QQQ  260819C0057000é"
        );
    }

    /// The lift-level validation rails, row by row: direction/premium
    /// disagreement, a missing side, and a negative magnitude are Malformed
    /// (excluded + counted, the engine warns) — never guessed.
    #[test]
    fn rhd_lift_validation_fails_closed_row_by_row() {
        // Premium signed AGAINST its direction: the signing is checkable and
        // a disagreement must not be mis-signed into the total.
        let bad_direction = json!({ "date": "2026-05-01", "symbol": "UND",
            "state": "filled", "direction": "debit", "quantity": "1.0",
            "processed_premium": { "amount": "100.00", "currency": "USD" },
            "legs": [{ "side": "buy", "position_effect": "open", "option_type": "call",
                       "strike_price": { "amount": "10.00", "currency": "USD" },
                       "expiration_date": "2026-12-18", "ratio_quantity": 1 }] });
        assert!(matches!(
            lift_rhd_option_row(&bad_direction),
            Lifted::Malformed
        ));
        // A filled equity row with no side cannot be signed.
        let no_side = json!({ "date": "2026-05-01", "symbol": "X", "state": "filled",
            "cumulative_quantity": "1.0",
            "executed_notional": { "amount": "10.00", "currency": "USD" } });
        assert!(matches!(lift_rhd_equity_row(&no_side), Lifted::Malformed));
        // A negative "magnitude" is a lie by contract.
        let neg = json!({ "date": "2026-05-01", "symbol": "X", "side": "buy",
            "state": "filled", "cumulative_quantity": "1.0",
            "executed_notional": { "amount": "-10.00", "currency": "USD" } });
        assert!(matches!(lift_rhd_equity_row(&neg), Lifted::Malformed));
        // A whole row with no symbol is unidentified, with its signed cash
        // (a sell: proceeds less fees); one missing more stays Malformed.
        let no_symbol = json!({ "date": "2026-05-01", "side": "sell", "state": "filled",
            "instrument_id": "00000000-0000-4000-8000-000000000001",
            "cumulative_quantity": "2.0",
            "executed_notional": { "amount": "20.00", "currency": "USD" },
            "fees": { "amount": "0.05", "currency": "USD" } });
        match lift_rhd_equity_row(&no_symbol) {
            Lifted::Unidentified(cash) => assert_eq!(cash, Amount::parse("19.95").unwrap()),
            other => panic!(
                "expected unidentified, got {:?}",
                std::mem::discriminant(&other)
            ),
        }
        let mut bare = no_symbol.clone();
        bare.as_object_mut().unwrap().remove("side");
        assert!(matches!(lift_rhd_equity_row(&bare), Lifted::Malformed));
        // Fees fold into the derived cash: buy 10 @ 1000 + 1 fee = −1001.
        let buy = json!({ "date": "2026-05-01", "symbol": "X", "side": "buy",
            "state": "filled", "cumulative_quantity": "10.0",
            "executed_notional": { "amount": "1000.00", "currency": "USD" },
            "fees": { "amount": "1.00", "currency": "USD" } });
        match lift_rhd_equity_row(&buy) {
            Lifted::Trade(t) => {
                assert_eq!(t.net_amount, Amount::parse("-1001.00").unwrap());
                assert_eq!(t.quantity, 10_000_000);
                assert!(matches!(t.effect, Effect::Infer));
                assert_eq!(t.signing, CashSigning::DerivedAtLift);
            }
            other => panic!("expected a trade, got {:?}", std::mem::discriminant(&other)),
        }
    }

    /// A cancelled order that executed part of itself still traded those
    /// shares or contracts: the executed quantity and figure lift. One that
    /// executed nothing stays unexecuted, and a resting one too.
    #[test]
    fn rhd_partial_fills_on_cancelled_orders_lift() {
        let money = |a: &str| json!({ "amount": a, "currency": "USD" });
        for state in ["cancelled", "partially_filled_rest_cancelled"] {
            let partial = json!({ "date": "2026-08-03", "symbol": "X", "side": "buy",
                "state": state, "quantity": "40",
                "executed_notional": money("400.00") });
            let Lifted::Trade(t) = lift_rhd_equity_row(&partial) else {
                panic!("a partial fill is executed ({state})");
            };
            assert_eq!(
                (t.quantity, t.net_amount),
                (40_000_000, Amount::parse("-400.00").unwrap())
            );
        }
        let empty = json!({ "date": "2026-08-03", "symbol": "X", "side": "buy",
            "state": "cancelled", "quantity": "0" });
        assert!(matches!(lift_rhd_equity_row(&empty), Lifted::Unexecuted));
        let resting = json!({ "date": "2026-08-03", "symbol": "X", "side": "buy",
            "state": "confirmed", "quantity": "5" });
        assert!(matches!(lift_rhd_equity_row(&resting), Lifted::Unexecuted));

        let option = json!({ "date": "2026-08-03", "symbol": "UND", "state": "cancelled",
            "direction": "credit", "quantity": "2", "processed_premium": money("80.00"),
            "legs": [{ "side": "sell", "position_effect": "open", "option_type": "call",
                       "strike_price": money("10.00"), "expiration_date": "2026-09-18",
                       "ratio_quantity": 1 }] });
        let Lifted::Trade(t) = lift_rhd_option_row(&option) else {
            panic!("a partially filled option order is executed");
        };
        assert_eq!(t.quantity, -2_000_000);
    }

    /// The rhd option-events lift, row by row: each event type's trade
    /// shape, the state gate, and the shapes that fail closed.
    #[test]
    fn rhd_option_events_lift_by_type_and_fail_closed() {
        let money = |a: &str| json!({ "amount": a, "currency": "USD" });
        let row = |kind: &str, deliveries: Value, cash: &str| {
            json!({ "id": "v", "date": "2026-04-17", "event_type": kind,
                    "state": "confirmed", "symbol": "UND", "option_type": "call",
                    "strike_price": money("40.0000"), "expiration_date": "2026-04-17",
                    "quantity": "2", "cash_amount": money(cash), "deliveries": deliveries })
        };
        let leg = |side: &str, shares: &str| {
            json!([{ "symbol": "UND", "side": side, "quantity": shares,
                     "price": money("40.00") }])
        };
        let lifted = |v: &Value| match lift_rhd_option_event_row(v) {
            Lifted::Trade(t) => t,
            _ => panic!("lifts: {v}"),
        };

        // Expiration: unsigned contracts, no cash, the engine picks the side.
        let t = lifted(&row("expiration", json!([]), "0.00"));
        assert_eq!(
            t.symbol, "UND 2026-04-17 call 40.00",
            "keys like the orders"
        );
        assert_eq!((t.quantity, t.effect), (2_000_000, Effect::Expiration));
        assert_eq!(t.net_amount, Amount::ZERO);
        assert_eq!(t.expires.as_deref(), Some("2026-04-17"));
        assert!(t.delivery.is_none());

        // Exercise: closes a long (sell-to-close sign), shares received.
        let t = lifted(&row("exercise", leg("buy", "200"), "-8000.00"));
        assert_eq!((t.quantity, t.effect), (-2_000_000, Effect::Closing));
        assert_eq!(t.net_amount, Amount::ZERO, "no gain on the option");
        let d = t.delivery.expect("the share leg");
        assert_eq!((d.symbol.as_str(), d.quantity), ("UND", 200_000_000));
        assert_eq!(d.net_amount, Amount::parse("-8000.00").unwrap());

        // Assignment: closes a short, shares delivered for the net cash.
        let t = lifted(&row("assignment", leg("sell", "200"), "7999.90"));
        assert_eq!(t.quantity, 2_000_000);
        let d = t.delivery.expect("the share leg");
        assert_eq!(d.quantity, -200_000_000);
        assert_eq!(d.net_amount, Amount::parse("7999.90").unwrap());

        // Cash-settled exercise: the holder's cash closes the option.
        let t = lifted(&row("exercise", json!([]), "500.00"));
        assert_eq!(
            (t.quantity, t.net_amount),
            (-2_000_000, Amount::parse("500.00").unwrap())
        );
        assert!(t.delivery.is_none());

        // The state gate: only `confirmed` happened; absent is unknown.
        let mut pending = row("expiration", json!([]), "0.00");
        pending["state"] = json!("pending");
        assert!(matches!(
            lift_rhd_option_event_row(&pending),
            Lifted::Unexecuted
        ));
        pending.as_object_mut().unwrap().remove("state");
        assert!(matches!(
            lift_rhd_option_event_row(&pending),
            Lifted::UnknownState
        ));

        // Fail closed: shares received for cash in, an unknown type, a
        // missing contract detail, two share legs, a missing settlement
        // (never read as zero) on a share event and on a cash-settled one.
        let no_cash = |deliveries: Value| {
            let mut v = row("exercise", deliveries, "0.00");
            v.as_object_mut().unwrap().remove("cash_amount");
            v
        };
        let bad = [
            no_cash(leg("buy", "200")),
            no_cash(json!([])),
            row("exercise", leg("buy", "200"), "8000.00"),
            row("assignment", leg("sell", "200"), "-7999.90"),
            row("rollover", json!([]), "0.00"),
            {
                let mut v = row("expiration", json!([]), "0.00");
                v.as_object_mut().unwrap().remove("strike_price");
                v
            },
            row(
                "exercise",
                json!([{ "symbol": "UND", "side": "buy", "quantity": "100" },
                       { "symbol": "UND", "side": "buy", "quantity": "100" }]),
                "-8000.00",
            ),
        ];
        for v in &bad {
            assert!(
                matches!(lift_rhd_option_event_row(v), Lifted::Malformed),
                "{v}"
            );
        }
    }

    fn amt(s: &str) -> Amount {
        Amount::parse(s).unwrap()
    }

    /// A synthetic rhd option leg; `fills` are `(price per share, contracts)`
    /// and become the leg's `executions` when any are given.
    fn leg(side: &str, effect: &str, expiry: &str, strike: &str, fills: &[(&str, &str)]) -> Value {
        let mut leg = json!({ "side": side, "position_effect": effect, "option_type": "call",
            "strike_price": { "amount": strike, "currency": "USD" },
            "expiration_date": expiry, "ratio_quantity": 1 });
        if !fills.is_empty() {
            leg["executions"] = fills
                .iter()
                .map(|(price, qty)| {
                    json!({ "price": { "amount": price, "currency": "USD" }, "quantity": qty,
                            "settlement_date": "2026-06-02",
                            "timestamp": "2026-06-01T14:00:05Z" })
                })
                .collect();
        }
        leg
    }

    fn order(date: &str, premium: &str, qty: &str, legs: Vec<Value>) -> Value {
        let direction = if premium.starts_with('-') {
            "debit"
        } else {
            "credit"
        };
        json!({ "date": date, "symbol": "UND", "state": "filled", "direction": direction,
                "quantity": qty, "processed_premium": { "amount": premium, "currency": "USD" },
                "legs": legs })
    }

    /// `(contract, signed contracts, cash, effect)` of each lifted leg, and
    /// the estimate.
    type LiftedLeg = (String, i64, Amount, Effect);

    fn legs_of(row: &Value) -> (Vec<LiftedLeg>, Option<LegEstimate>) {
        match lift_rhd_option_row(row) {
            Lifted::Legs { trades, estimated } => (
                trades
                    .into_iter()
                    .map(|t| (t.symbol, t.quantity, t.net_amount, t.effect))
                    .collect(),
                estimated,
            ),
            _ => panic!("a multi-leg order lifts leg by leg: {row}"),
        }
    }

    fn estimate(premium: &str, cause: LegEstimateCause) -> Option<LegEstimate> {
        Some(LegEstimate {
            premium: amt(premium),
            cause,
        })
    }

    const OLD: &str = "UND 2026-09-18 call 50.00";
    const NEW: &str = "UND 2026-10-16 call 50.00";

    /// A roll priced by its legs' own executions: each leg trades its own
    /// contract at its own fills, the closing leg first, and the legs sum
    /// to the order's premium. A small remainder (fees) lands on the
    /// closing leg. Fills that cannot price the legs fall back to the rule,
    /// and the estimate says why.
    #[test]
    fn a_roll_splits_by_each_legs_executions() {
        let roll = |premium: &str, close_fills: &[(&str, &str)]| {
            order(
                "2026-06-01T14:00:05Z",
                premium,
                "2",
                vec![
                    leg("buy", "open", "2026-10-16", "50.00", &[("3.50", "2")]),
                    leg("sell", "close", "2026-09-18", "50.00", close_fills),
                ],
            )
        };
        // Sell-to-close 2 at 2.00 (+400), buy-to-open 2 at 3.50 (−700).
        let (legs, estimated) = legs_of(&roll("-300.00", &[("2.00", "1"), ("2.00", "1")]));
        assert_eq!(estimated, None, "priced by executions");
        assert_eq!(
            legs,
            vec![
                (OLD.into(), -2_000_000, amt("400.00"), Effect::Closing),
                (NEW.into(), 2_000_000, amt("-700.00"), Effect::Opening),
            ]
        );
        // A 4-cent fee in the premium: the closing leg bears it.
        let (legs, estimated) = legs_of(&roll("-300.04", &[("2.00", "2")]));
        assert_eq!(estimated, None);
        assert_eq!(legs[0].2, amt("399.96"));
        assert_eq!(legs[1].2, amt("-700.00"));
        // Each way the fills can fail to price the legs, named.
        let cases = [
            (
                "-320.00",
                &[("2.00", "2")][..],
                LegEstimateCause::OffPremium,
            ),
            (
                "-300.00",
                &[("2.00", "1")][..],
                LegEstimateCause::PartialFills,
            ),
            ("-300.00", &[][..], LegEstimateCause::NoFills),
            ("-300.00", &[("two", "2")][..], LegEstimateCause::BadFill),
        ];
        for (premium, fills, cause) in cases {
            let (_, estimated) = legs_of(&roll(premium, fills));
            assert_eq!(estimated, estimate(premium, cause), "{cause:?}");
        }
        // Fills whose remainder would push a leg against its side: a sold
        // leg filled at nothing cannot bear a debit remainder.
        let (_, estimated) = legs_of(&roll("-700.10", &[("0.00", "2")]));
        assert_eq!(
            estimated,
            estimate("-700.10", LegEstimateCause::AgainstSide)
        );
    }

    /// The fallback rule without executions: the net rides the legs whose
    /// side runs with it (a debit on the bought legs, a credit on the sold
    /// ones), the opening ones among them when any open, by contracts;
    /// every other leg trades at no premium. The legs always sum to the
    /// premium, and no leg's cash runs against its side.
    #[test]
    fn the_fallback_apportions_the_net_by_rule() {
        let short_roll = |premium: &str| {
            order(
                "2026-06-01",
                premium,
                "1",
                vec![
                    leg("buy", "close", "2026-09-18", "50.00", &[]),
                    leg("sell", "open", "2026-10-16", "50.00", &[]),
                ],
            )
        };
        // A credit roll: the new short carries the credit, the old closes at
        // no cash (as if it lapsed).
        let (legs, estimated) = legs_of(&short_roll("40.00"));
        assert_eq!(estimated, estimate("40.00", LegEstimateCause::NoFills));
        assert_eq!(
            legs,
            vec![
                (OLD.into(), 1_000_000, Amount::ZERO, Effect::Closing),
                (NEW.into(), -1_000_000, amt("40.00"), Effect::Opening),
            ]
        );
        // A debit roll: only the buy-to-close can pay it.
        let (legs, _) = legs_of(&short_roll("-30.00"));
        assert_eq!(legs[0].2, amt("-30.00"));
        assert_eq!(legs[1].2, Amount::ZERO);
        // A 1×2 ratio spread opened for a debit: the bought leg pays it all.
        let mut ratio = order(
            "2026-06-01",
            "-100.00",
            "1",
            vec![
                leg("buy", "open", "2026-10-16", "50.00", &[]),
                leg("sell", "open", "2026-10-16", "55.00", &[]),
            ],
        );
        ratio["legs"][1]["ratio_quantity"] = json!(2);
        let (legs, _) = legs_of(&ratio);
        assert_eq!(legs[0].1, 1_000_000);
        assert_eq!(legs[1].1, -2_000_000, "the ratio scales the leg");
        assert_eq!((legs[0].2, legs[1].2), (amt("-100.00"), Amount::ZERO));
        // Two bought legs share a debit by contracts.
        let strangle = order(
            "2026-06-01",
            "-90.00",
            "3",
            vec![
                leg("buy", "open", "2026-10-16", "50.00", &[]),
                leg("buy", "open", "2026-10-16", "45.00", &[]),
            ],
        );
        let (legs, _) = legs_of(&strangle);
        assert_eq!((legs[0].2, legs[1].2), (amt("-45.00"), amt("-45.00")));
        // A credit no leg can receive is a shape the rule cannot honor.
        let impossible = order(
            "2026-06-01",
            "20.00",
            "1",
            vec![
                leg("buy", "open", "2026-10-16", "50.00", &[]),
                leg("buy", "close", "2026-09-18", "50.00", &[]),
            ],
        );
        assert!(matches!(
            lift_rhd_option_row(&impossible),
            Lifted::Malformed
        ));
        // An effect that is neither open nor close is never guessed.
        let mut odd = short_roll("40.00");
        odd["legs"][0]["position_effect"] = json!("adjust");
        assert!(matches!(lift_rhd_option_row(&odd), Lifted::Malformed));
    }

    /// Per-leg lots pair across orders: a vertical spread opened as one
    /// order and closed one leg at a time, and a roll whose rolled-from
    /// contract an earlier single-leg order opened. The year realizes
    /// exactly the cash the orders moved, leg by leg.
    #[test]
    fn per_leg_lots_pair_with_single_leg_orders() {
        let single = |date: &str, premium: &str, side: &str, effect: &str, expiry: &str| {
            order(
                date,
                premium,
                "1",
                vec![leg(side, effect, expiry, "50.00", &[])],
            )
        };
        let rows = [
            // Long call bought, rolled out a month, the new one sold.
            single("2026-05-01", "-300.00", "buy", "open", "2026-09-18"),
            order(
                "2026-06-01",
                "-150.00",
                "1",
                vec![
                    leg("sell", "close", "2026-09-18", "50.00", &[("2.00", "1")]),
                    leg("buy", "open", "2026-10-16", "50.00", &[("3.50", "1")]),
                ],
            ),
            single("2026-07-01", "420.00", "sell", "close", "2026-10-16"),
            // A call spread opened as one order, its legs closed apart.
            order(
                "2026-07-06",
                "-120.00",
                "1",
                vec![
                    leg("buy", "open", "2026-12-18", "60.00", &[("2.00", "1")]),
                    leg("sell", "open", "2026-12-18", "65.00", &[("0.80", "1")]),
                ],
            ),
            {
                let mut close = single("2026-08-03", "-30.00", "buy", "close", "2026-12-18");
                close["legs"][0]["strike_price"]["amount"] = json!("65.00");
                close
            },
            {
                let mut close = single("2026-08-04", "260.00", "sell", "close", "2026-12-18");
                close["legs"][0]["strike_price"]["amount"] = json!("60.00");
                close
            },
        ];
        let mut trades = Vec::new();
        for row in &rows {
            match lift_rhd_option_row(row) {
                Lifted::Trade(t) => trades.push(t),
                Lifted::Legs { trades: legs, .. } => trades.extend(legs),
                _ => panic!("lifts: {row}"),
            }
        }
        let r = crate::estimate::realized::compute(
            &[ProviderTrades {
                provider: "rhd".into(),
                trades,
                ..ProviderTrades::default()
            }],
            "2026-12-31",
        );
        assert_eq!(r.unmatched_closes, 0);
        assert_eq!(r.unresolved_option_lots, 0);
        assert!(r.open_lots.is_empty(), "{:?}", r.open_lots);
        // Roll: −300 + 200 = −100 on the old call; −350 + 420 = +70 on the
        // new. Spread: −200 + 260 = +60 long; +80 − 30 = +50 short.
        assert_eq!(r.short_term, amt("80.00"));
        assert_eq!(r.pairs.len(), 4);
        let cash: Amount = rows
            .iter()
            .map(|row| money_amount(row.get("processed_premium")).unwrap())
            .sum();
        assert_eq!(cash, r.short_term, "the year realizes the cash it moved");
    }
}
