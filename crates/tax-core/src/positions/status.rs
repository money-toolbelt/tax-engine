//! What a provider's snapshots say about its account's state: empty or
//! holding, how long it has been empty, how old a snapshot may get, and
//! whether an emptied account is winding down.

use super::*;

/// A balance under this is **dust**: the residual cents an emptied account
/// keeps (a final interest credit, a sub-dollar sweep). It reads as zero for
/// the emptied-account signal. Policy, not tax law (no tax-year constant).
pub const EMPTY_DUST: Amount = Amount::from_cents(100);

/// What one snapshot says about the account's contents.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Holding {
    /// A balance at or above [`EMPTY_DUST`], or at least one position.
    Held,
    /// A stated balance under [`EMPTY_DUST`] and no positions: an asset
    /// emptied (closed out, transferred away), a debt paid off.
    Empty,
    /// The snapshot states no balance to judge by (a per-symbol-only feed
    /// with an empty book says nothing about the cash), so it neither
    /// starts nor continues an emptied run.
    Unknown,
}

/// The [`Holding`] a stored snapshot shows, judged on the SAME projection the
/// Accounts view reads ([`provider_view`]), so "empty" here is what a card
/// shows as zero. A debt is empty when its principal (and its payoff, when
/// stated) is dust. An asset is empty when its held balance (`assets`, else
/// `net_worth`) is dust in absolute value (a negative balance is margin
/// owed, not an empty account) and its book, when the snapshot carries one,
/// has no rows.
pub fn holding(snap: &Value) -> Holding {
    let Some(row) = provider_view(snap) else {
        return Holding::Unknown;
    };
    let money = |k: &str| {
        row.get(k)
            .and_then(|m| m.get("amount"))
            .and_then(Value::as_str)
            .and_then(|a| Amount::parse_valuation(a).ok())
    };
    let dust = |a: Amount| a.abs() < EMPTY_DUST;
    match PositionKind::from_str(row["kind"].as_str().unwrap_or("")) {
        Some(PositionKind::Debt) => match money("principal_balance") {
            None => Holding::Unknown,
            Some(p) if dust(p) && money("payoff_amount").is_none_or(dust) => Holding::Empty,
            Some(_) => Holding::Held,
        },
        Some(PositionKind::Asset) => {
            let positions = row.get("holdings_count").and_then(Value::as_u64);
            if positions.is_some_and(|n| n > 0) {
                return Holding::Held;
            }
            match money("assets").or_else(|| money("net_worth")) {
                None => Holding::Unknown,
                Some(b) if dust(b) => Holding::Empty,
                Some(_) => Holding::Held,
            }
        }
        None => Holding::Unknown,
    }
}

/// A provider whose latest snapshot shows the account [`Holding::Empty`]:
/// the trailing run of consecutive empty readings, and the latest captured
/// trade dated after the run began (activity that says the account is still
/// in use, whatever the balance reads).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EmptiedRun {
    pub provider: String,
    /// The earliest reading of the trailing empty run.
    pub since: String,
    /// The latest reading: the run's end, the provider's latest snapshot.
    pub latest: String,
    /// How many empty readings the run holds.
    pub readings: usize,
    /// The latest captured trade dated after `since`, if any.
    pub trade_after: Option<String>,
    /// The year of the provider's trades capture, of a year from the
    /// run's own start on, that did not read in full (torn, another
    /// login's, or a feed that did not read): a later trade is not ruled
    /// out. The latest such year when there are several.
    pub trades_unread: Option<u16>,
}

impl EmptiedRun {
    /// Days the readings themselves span. This is evidence, not inference:
    /// one empty reading spans 0 days however old it is.
    pub fn span_days(&self) -> i64 {
        crate::core::time::iso_days(&self.latest)
            .zip(crate::core::time::iso_days(&self.since))
            .map_or(0, |(l, s)| l - s)
    }
}

/// The trailing empty run over one provider's readings, given NEWEST FIRST.
/// The run extends while readings are [`Holding::Empty`] and stops at the
/// first held or unknown one. `None` when the newest reading is not empty.
pub fn trailing_empty_run<'a>(
    provider: &str,
    newest_first: impl IntoIterator<Item = (&'a str, Holding)>,
) -> Option<EmptiedRun> {
    let mut run: Option<EmptiedRun> = None;
    for (as_of, h) in newest_first {
        if h != Holding::Empty {
            break;
        }
        match run.as_mut() {
            None => {
                run = Some(EmptiedRun {
                    provider: provider.to_string(),
                    since: as_of.to_string(),
                    latest: as_of.to_string(),
                    readings: 1,
                    trade_after: None,
                    trades_unread: None,
                })
            }
            Some(r) => {
                r.since = as_of.to_string();
                r.readings += 1;
            }
        }
    }
    run
}

/// How old a snapshot may get before it is flagged `age_warning`, by the
/// account's cadence: how often its balance actually moves. A market-priced
/// account moves daily, a bank account with each transaction, a loan or a
/// rental ledger once a statement cycle. The same warning then means "older
/// than this account's own rhythm" on every card. Keyed by the linked
/// entity's registry `kind`; `None` for a kind with no balance cadence
/// (employer, utility and the like), which falls back on the position kind
/// ([`fallback_age_threshold`]). Policy, not tax law (no tax-year constant).
pub fn age_threshold_days(entity_kind: &str) -> Option<i64> {
    match entity_kind {
        "brokerage" | "crypto-exchange" | "retirement" | "hsa-custodian" => Some(7),
        "bank" | "credit-card" => Some(14),
        // One monthly statement cycle plus a few days' posting slack.
        "loan-servicer" | "mortgage-servicer" | "property" => Some(35),
        _ => None,
    }
}

/// The threshold for a provider no entity kind names: a debt moves monthly,
/// an asset is held to the bank cadence (the former flat threshold).
pub fn fallback_age_threshold(position_kind: &str) -> i64 {
    if position_kind == "debt" {
        35
    } else {
        14
    }
}

/// A provider's age threshold and the kind it came from: the tightest
/// cadence among the entities linking it at its most active status (the
/// [`cli_status`] rule), else the position-kind fallback.
pub fn age_threshold(entities: &[Entity], provider: &str, position_kind: &str) -> (i64, String) {
    let status = cli_status(entities, provider);
    entities
        .iter()
        .filter(|e| e.linked_cli() == Some(provider) && Some(e.lifecycle()) == status)
        .filter_map(|e| age_threshold_days(&e.kind).map(|d| (d, e.kind.clone())))
        .min()
        .unwrap_or_else(|| {
            (
                fallback_age_threshold(position_kind),
                position_kind.to_string(),
            )
        })
}

/// An account whose captures read empty across at least this many days is
/// suggested `winding-down`. Long enough that a transfer between accounts
/// in flight is not mistaken for a close-out. Policy, not tax law.
pub const WIND_DOWN_SUSTAIN_DAYS: i64 = 30;

/// An entity a wind-down suggestion names.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WindDownEntity {
    pub id: String,
    pub name: String,
}

/// What an emptied run says about winding the account down: the ONE
/// verdict every surface renders (`tax positions`, `tax doctor`, the
/// Accounts view), computed by [`verdict`]. Advisory: nothing acts on it but
/// the owner.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WindDown {
    /// Suggest `winding-down` for every ACTIVE entity linking the provider.
    Suggested(Vec<WindDownEntity>),
    /// The linking entities are already winding-down or closed.
    Inactive(EntityStatus),
    /// No entity links the provider, so there is no status to set.
    Unlinked,
    /// A captured trade after the run began: the account is still in use.
    TradeAfter(String),
    /// The provider's trades capture of `year`, a year the run spans, did
    /// not read, so whether the account traded is not known.
    TradesUnread { provider: String, year: u16 },
    /// The empty readings span fewer than [`WIND_DOWN_SUSTAIN_DAYS`].
    TooShort { span_days: i64 },
}

impl WindDown {
    /// The verdict's wire name.
    pub fn as_str(&self) -> &'static str {
        match self {
            WindDown::Suggested(_) => "suggested",
            WindDown::Inactive(_) => "inactive",
            WindDown::Unlinked => "unlinked",
            WindDown::TradeAfter(_) => "trade-after",
            WindDown::TradesUnread { .. } => "trades-unread",
            WindDown::TooShort { .. } => "too-short",
        }
    }

    /// The human reason, shared by every surface.
    pub fn reason(&self) -> String {
        match self {
            WindDown::Suggested(_) => {
                format!("empty for {WIND_DOWN_SUSTAIN_DAYS}+ days of readings with no trade since")
            }
            WindDown::Inactive(s) => format!("entity already {}", s.as_str()),
            WindDown::Unlinked => "no entity links this provider".into(),
            WindDown::TradeAfter(d) => format!("a trade on {d} says it is still in use"),
            WindDown::TradesUnread { provider, year } => format!(
                "the trades capture `trades/{year}/{provider}.json`, of a year since it emptied, \
                 could not be read in full (torn, another login's, or a feed that did not read), \
                 so a later trade is not ruled out: take it again with `tax pull --year {year} \
                 --only trades --provider {provider} --force`"
            ),
            WindDown::TooShort { span_days } => format!(
                "{span_days} days of readings; a reading {WIND_DOWN_SUSTAIN_DAYS}+ days after \
                 the first confirms a wind-down"
            ),
        }
    }
}

/// The verdict for one emptied run. Pure. Status gates first (an inactive
/// or unlinked provider has nothing to suggest), then the evidence: a later
/// trade, then the span.
pub fn verdict(run: &EmptiedRun, entities: &[Entity]) -> WindDown {
    match cli_status(entities, &run.provider) {
        None => return WindDown::Unlinked,
        Some(s) if !s.is_active() => return WindDown::Inactive(s),
        Some(_) => {}
    }
    if let Some(d) = &run.trade_after {
        return WindDown::TradeAfter(d.clone());
    }
    if let Some(year) = run.trades_unread {
        return WindDown::TradesUnread {
            provider: run.provider.clone(),
            year,
        };
    }
    let span_days = run.span_days();
    if span_days < WIND_DOWN_SUSTAIN_DAYS {
        return WindDown::TooShort { span_days };
    }
    WindDown::Suggested(
        entities
            .iter()
            .filter(|e| e.linked_cli() == Some(run.provider.as_str()) && e.lifecycle().is_active())
            .map(|e| WindDownEntity {
                id: e.id.clone(),
                name: e.name.clone(),
            })
            .collect(),
    )
}
