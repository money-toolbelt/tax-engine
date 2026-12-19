//! The **financial-position** store — the second, separate output of `tax pull`.
//!
//! Where the pull registry (`commands/pull.rs`) lifts the one or two tax
//! *figures* a provider publishes into the estimate scenario, this module
//! captures the provider's whole **position** — a loan servicer's balances,
//! rates, and accrued interest today; a brokerage's holdings and balances
//! later — as a dated snapshot the household can watch move over the year.
//! Two concerns, cleanly separated, both fed by one `tax pull`:
//!
//! 1. tax figures → the scenario (the pull registry — unchanged).
//! 2. financial position → a dated `positions/<as-of>/<provider>.json` store
//!    (this module).
//!
//! What a provider contributes is declared once, in [`POSITION_SOURCES`]: a
//! `source_cli` → its `kind` (debt/asset) → the position data command(s) to run
//! and the schema each answers. A brokerage slots in as another row with
//! `kind: asset`, no new control flow. The provider DTOs are already
//! schema-tagged, so a snapshot stores each **verbatim** under its schema and
//! adds only a self-describing envelope; nothing here parses a Money to a float.

use std::collections::{BTreeMap, BTreeSet};

use crate::error::CliError;
use serde_json::{json, Map, Value};

use crate::estimate::account_tax::AccountTax;
use crate::estimate::amount::{percent, Amount, Rate};
use crate::estimate::optimize::{DebtPosition, InterestTreatment};
use crate::store::{cli_status, Entity, EntityStatus, Store};
mod debts;
mod emptied;
mod return_of_capital;
mod rows;
mod status;
mod views;
pub use debts::*;
pub use emptied::*;
pub use return_of_capital::*;
pub use rows::*;
pub use status::*;
pub use views::*;

/// The schema a position snapshot is tagged with. Every persisted artifact in
/// this repo carries a version discriminator, so a snapshot is self-describing:
/// a file dropped into the positions tree by hand — or by a future command
/// writing alongside — is not mistaken for one of these, and the reader has a
/// defined skip when the shape next changes.
pub const POSITION_SCHEMA: &str = "tax-position/v1";

/// The schema the latest-positions payload ([`read_positions`]) is tagged
/// with, so a consumer can tell this shape from a later one.
pub const POSITIONS_SCHEMA: &str = "tax-positions/v1";

/// The root of the dated position store, under the data root.
pub const DIR: &str = crate::capture_store::POSITIONS_DIR;

// --------------------------------------------------------- the source registry

/// Whether a provider's position is a **debt** (a balance owed — loans, cards,
/// a mortgage) or an **asset** (a balance held — a brokerage, a bank). The
/// display view and the paydown call-out branch on this; a new provider is a
/// new row, not new control flow.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PositionKind {
    Debt,
    Asset,
}

impl PositionKind {
    pub fn as_str(self) -> &'static str {
        match self {
            PositionKind::Debt => "debt",
            PositionKind::Asset => "asset",
        }
    }

    /// Parse a stored `kind` string back into the enum, so the reader dispatches
    /// on a type rather than a bare string — the seam where an asset display
    /// (brokerage holdings/balances) slots in as a new match arm.
    fn from_str(s: &str) -> Option<Self> {
        match s {
            "debt" => Some(PositionKind::Debt),
            "asset" => Some(PositionKind::Asset),
            _ => None,
        }
    }
}

/// A provider CLI's code-free re-login argv. The collector runs it; the
/// source table only names it.
pub type ReloginArgv = &'static [&'static str];
/// The family's non-interactive re-login.
pub const RELOGIN_NON_INTERACTIVE: ReloginArgv = &["auth", "login", "--non-interactive"];

/// One provider data command that contributes to a position snapshot: the
/// subcommand + args to run (after the binary), and the schema its payload must
/// be tagged with — the key the DTO is stored under, and the guard against a
/// payload of the wrong shape.
pub struct PositionCommand {
    pub args: &'static [&'static str],
    pub schema: &'static str,
    /// Whether the snapshot needs this command. A supplementary command
    /// (`false`) that the installed CLI does not have — it exits 2, usage —
    /// is skipped and named in the capture note, so an older binary keeps
    /// its core feeds; every other failure still fails the capture.
    pub required: bool,
    /// Whether the feed lists holdings: a supplementary feed that does
    /// (`false` only for one that lists none, such as an account list)
    /// leaves them unscreened when the installed CLI lacks it.
    pub holdings: bool,
}

/// A provider whose full financial position `tax pull` captures, keyed by the
/// entity registry's `source_cli` so a registered provider is captured with no
/// per-provider code here.
pub struct PositionSource {
    pub source_cli: &'static str,
    pub kind: PositionKind,
    /// For a debt, how its interest is treated for tax (see [`InterestTreatment`]);
    /// `None` for an asset, where it is not applicable.
    pub interest_treatment: Option<InterestTreatment>,
    /// The position data command(s) run and assembled into one snapshot.
    pub commands: &'static [PositionCommand],
    /// Which of the provider's accounts are cash on hand
    /// ([`crate::cash::CashRule`]): none (a loan, a brokerage), or each by
    /// its `type` in the provider's own vocabulary, so `cash` at one
    /// provider (a bank balance) and at another (a non-margin brokerage
    /// account) are never read alike.
    pub cash: crate::cash::CashRule,
    /// How the provider's feeds name a traditional, SEP or SIMPLE IRA
    /// ([`crate::ira_positions::IraRule`]) — what `tax pull` sums into each
    /// person's December 31 value (Form 8606 line 6).
    pub ira: crate::ira_positions::IraRule,
    /// What the provider's net worth says of the accounts it lists with no
    /// balance, the ones the provider could not price ([`UnpricedBound`]):
    /// m1f's unmatched Invest remainder ([`m1f_unpriced_bound`]). `None`
    /// for a provider whose feeds say nothing of such an account's value.
    pub unpriced: Option<fn(&Value) -> Option<UnpricedBound>>,
    /// The CLI's code-free re-login, for a provider whose portal honours a
    /// remembered device — run ONCE by the capture when a command answers
    /// needs-login, then the command is retried (see
    /// the collector's `run_json_relogin`). `None` for a CLI that needs a code
    /// or re-logs in internally.
    pub silent_relogin: Option<ReloginArgv>,
    /// The provider's account reading ([`crate::stamps::AccountStamp`], the
    /// shape the trades registry shares): its account-tax stamp, which maps
    /// the provider's wire vocabulary onto `estimate::account_tax::classify`
    /// so a row missing the stamp is named rather than read as taxable, and,
    /// for a provider that reads every account of a login, the tag naming
    /// each row's account (the realized engine's positions evidence keeps
    /// each account apart, [`held_book`]). `None` for a non-stamping
    /// provider, whose rows are `Unreported` — joined as taxable, with the
    /// provider named in a note.
    pub account: Option<crate::stamps::AccountStamp>,
    /// Where the provider's per-symbol rows carry their cost and unrealized
    /// P/L (see [`CostKeys`]). `None` for a provider with no per-symbol feed
    /// or no cost figures: its rows are unscreened (named), never read with
    /// another feed's key meaning.
    pub cost: Option<CostKeys>,
}

/// The position registry. Nelnet's student-loan debt — `nlnt summary --json`
/// answers `loan-summary/v1` (the paydown view: principal, accrued interest,
/// payoff, plan, next payment) and `nlnt loans list --json` answers
/// `loan-list/v1` (the per-loan breakdown) — and PennyMac's mortgage debt —
/// `pmac summary --json` answers the same `loan-summary/v1` shape (principal,
/// rate, escrow, monthly P&I), so it captures with no new plumbing and lands in
/// the same Accounts debt view alongside the student loans. M1 Finance is the
/// first `kind: asset` source: `m1f net-worth --json` → `net-worth/v1`; the
/// per-symbol brokerages add `position-list/v1`, and Schwab the account
/// list (`brokerage-account-list/v1`) that carries its cash.
///
/// NB: whether a mortgage is a residence's or a **rental property's** is the
/// household's fact, not the servicer's, so the registry names no treatment
/// for a mortgage servicer. [`treatment_for`] reads it from the entities: a
/// servicer whose entity names a rental property ([`Entity::property`]) holds
/// a rental-property mortgage, whose interest and escrowed property tax are
/// **Schedule E** expenses (against the same property's rental income), NOT
/// Schedule A itemized interest / SALT. The debt **position** captured here is
/// a balance-sheet reading and is tax-treatment-agnostic.
pub const POSITION_SOURCES: &[PositionSource] = &[
    PositionSource {
        source_cli: "nlnt",
        kind: PositionKind::Debt,
        interest_treatment: Some(InterestTreatment::StudentLoan),
        commands: &[
            PositionCommand {
                args: &["summary", "--json"],
                schema: "loan-summary/v1",
                required: true,
                holdings: true,
            },
            PositionCommand {
                args: &["loans", "list", "--json"],
                schema: "loan-list/v1",
                required: true,
                holdings: true,
            },
        ],
        cash: crate::cash::CashRule::NoCash,
        ira: crate::ira_positions::IraRule::Untyped,
        unpriced: None,
        silent_relogin: None,
        account: None,
        cost: None,
    },
    PositionSource {
        source_cli: "pmac",
        kind: PositionKind::Debt,
        // A residence's or a rental's: the entities say (see the note above).
        interest_treatment: None,
        commands: &[PositionCommand {
            args: &["summary", "--json"],
            schema: "loan-summary/v1",
            required: true,
            holdings: true,
        }],
        // The servicer portal honours a remembered device, so a lapsed
        // session re-logs in without a code.
        cash: crate::cash::CashRule::NoCash,
        ira: crate::ira_positions::IraRule::Untyped,
        unpriced: None,
        silent_relogin: Some(RELOGIN_NON_INTERACTIVE),
        account: None,
        cost: None,
    },
    // M1 Finance — the first **asset** source. `m1f net-worth --json` answers
    // `net-worth/v1` (household total, assets, and — from m1-cli 0.2.0 — one
    // row per investment account in place of M1's lumped Invest line, typed
    // in the family spelling: `ira_traditional`, `ira_roth`, `individual`, …),
    // so the brokerage's value lands in the Accounts view opposite the debts.
    // `m1f positions list --json` (m1-cli, live-verified 2026-09-23) adds the
    // per-symbol `position-list/v1` rows across every account — valued
    // (`market_value`) and stamped with each account's `is_retirement`,
    // `registration` and (0.2.0) `account_type`, so the holdings view keeps
    // IRA positions out of its taxable join.
    PositionSource {
        source_cli: "m1f",
        kind: PositionKind::Asset,
        interest_treatment: None,
        commands: &[
            PositionCommand {
                args: &["net-worth", "--json"],
                schema: "net-worth/v1",
                required: true,
                holdings: true,
            },
            PositionCommand {
                args: &["positions", "list", "--json"],
                schema: "position-list/v1",
                required: true,
                holdings: true,
            },
            // The login's accounts (account-list/v1, m1-cli `accounts
            // list`): each one's id, name, `registration` and
            // `total_value` — the first feed the December 31 value of a
            // traditional or SEP IRA reads (`crate::ira_positions`,
            // `IraRule::ByAccount`, which falls back to per-account
            // net-worth rows, then the positions grouped by account).
            PositionCommand {
                args: &["accounts", "list", "--json"],
                schema: crate::accounts::ACCOUNT_LIST_SCHEMA,
                required: false,
                holdings: false,
            },
        ],
        cash: crate::cash::CashRule::ByType(crate::cash::m1f_class),
        ira: crate::ira_positions::IraRule::ByAccount(crate::ira_positions::m1f_ira),
        unpriced: Some(m1f_unpriced_bound),
        silent_relogin: None,
        account: Some(crate::stamps::M1F),
        cost: Some(CostKeys {
            cost: CostKey::Total("cost_basis"),
            unrealized: None,
            options: OptionMarker::NotPublished,
        }),
    },
    // Robinhood — the same shared `net-worth/v1` profile (robinhood-cli PR #5
    // conformed `rhd net-worth --json` to it: per-account totals from the
    // provider's own portfolio equity). One row, zero new plumbing — exactly
    // the point of standardizing brokerage surfaces on the family profile.
    // Captures only once the owner adds a Robinhood entity with
    // `source_cli: rhd` (see docs/ideas/QUESTIONS.md for the live-smoke note).
    PositionSource {
        source_cli: "rhd",
        kind: PositionKind::Asset,
        interest_treatment: None,
        commands: &[
            PositionCommand {
                args: &["net-worth", "--json"],
                schema: "net-worth/v1",
                required: true,
                holdings: true,
            },
            // Per-symbol holdings (position-list/v1) — the holdings view's
            // join key. rhd rows carry symbol/quantity but NO market value
            // (the reader notes it; yield needs a valued provider).
            // Every account of the login (`--all-accounts`, robinhood-cli
            // docs/api.md §3.3): an unscoped read answers the default account
            // only. Each row names its account and kind, which the stamp reads,
            // so IRA holdings stay out of the taxable join.
            PositionCommand {
                args: &["positions", "list", "--all-accounts", "--json"],
                schema: "position-list/v1",
                required: true,
                holdings: true,
            },
            // Open option positions valued at the mark
            // (option-position-list/v1, robinhood-cli docs/api.md §3.9,
            // live-verified 2026-10-01): contract, FIFO cost basis, market
            // value and unrealized P/L per contract — the loss-harvest
            // screen's option lots (see [`option_rows`]).
            PositionCommand {
                args: &["options", "positions", "--all-accounts", "--json"],
                schema: OPTION_POSITIONS_SCHEMA,
                required: false,
                holdings: true,
            },
            // The login's accounts (account-list/v1, robinhood-cli #17):
            // each one's kind, the nickname the owner set and the default
            // mark. Captured only, once per pull: no figure reads it; it
            // labels each account's realized-gains book (`crate::books`)
            // by its nickname rather than its number.
            PositionCommand {
                args: &["accounts", "list", "--json"],
                schema: crate::accounts::ACCOUNT_LIST_SCHEMA,
                required: false,
                holdings: false,
            },
        ],
        cash: crate::cash::CashRule::NoCash,
        ira: crate::ira_positions::IraRule::ByType(crate::ira_positions::rhd_ira),
        unpriced: None,
        silent_relogin: None,
        account: Some(crate::stamps::RHD),
        cost: Some(CostKeys {
            cost: CostKey::AveragePrice("average_buy_price"),
            unrealized: None,
            options: OptionMarker::NotPublished,
        }),
    },
    // The family brokerage profile ([`brokerage_source`]): Schwab, E*TRADE
    // and Fidelity answer the same per-symbol holdings and account list, and
    // so does the Florida 529 plan (fpp), whose rows carry the 529 tag: its
    // holdings are education savings, in no taxable join.
    brokerage_source(&crate::brokerage::SCHW),
    brokerage_source(&crate::brokerage::ETRD),
    brokerage_source(&crate::brokerage::FID),
    brokerage_source(&crate::brokerage::VGD),
    brokerage_source(&crate::brokerage::LNC),
    brokerage_source(&crate::brokerage::FPP),
    // Alpaca (alpaca-cli 2026-08-27): per-symbol holdings with market
    // values — position-list/v1 rows lead symbol/quantity/market_value.
    PositionSource {
        source_cli: "alp",
        kind: PositionKind::Asset,
        interest_treatment: None,
        commands: &[PositionCommand {
            args: &["positions", "list", "--json"],
            schema: "position-list/v1",
            required: true,
            holdings: true,
        }],
        cash: crate::cash::CashRule::NoCash,
        ira: crate::ira_positions::IraRule::Untyped,
        unpriced: None,
        silent_relogin: None,
        account: None,
        cost: Some(CostKeys {
            cost: CostKey::AveragePrice("average_entry_price"),
            unrealized: Some("unrealized_pl"),
            options: OptionMarker::Field {
                key: "asset_class",
                contains: "option",
            },
        }),
    },
    // Wealthfront — same profile, same pattern (wealthfront-cli PR #7 conformed
    // `wfr net-worth --json`: per-account rows from the live overviews2 read,
    // client-side integer-cents rollup). Captures once a Wealthfront entity
    // with `source_cli: wfr` exists.
    PositionSource {
        source_cli: "wfr",
        kind: PositionKind::Asset,
        interest_treatment: None,
        commands: &[PositionCommand {
            args: &["net-worth", "--json"],
            schema: "net-worth/v1",
            required: true,
            holdings: true,
        }],
        cash: crate::cash::CashRule::ByType(crate::cash::wfr_class),
        ira: crate::ira_positions::IraRule::ByType(crate::ira_positions::wfr_ira),
        unpriced: None,
        silent_relogin: None,
        account: None,
        cost: None,
    },
    // SoFi — checking and savings accounts (net-worth/v1, so their
    // balances land beside the brokerages), and beside them SoFi
    // Invest's holdings (sofi-cli v0.4.0, `sfi invest positions list`: the
    // brokerage profile's position-list/v1, every row naming its account),
    // which the realized replay and the wash-sale scan read as any broker's.
    // The Invest feed is supplementary: an sfi from before v0.4.0 has no
    // `invest` and the bank figures still land. Its account list is not
    // captured: the net worth's figures are authoritative in a snapshot,
    // and SoFi's covers the bank accounts only. Captures once a SoFi entity
    // with `source_cli: sfi` exists.
    PositionSource {
        source_cli: "sfi",
        kind: PositionKind::Asset,
        interest_treatment: None,
        commands: &[
            PositionCommand {
                args: &["net-worth", "--json"],
                schema: "net-worth/v1",
                required: true,
                holdings: true,
            },
            PositionCommand {
                args: &["invest", "positions", "list", "--json"],
                schema: crate::brokerage::POSITIONS_SCHEMA,
                required: false,
                holdings: true,
            },
        ],
        cash: crate::cash::CashRule::ByType(crate::cash::sfi_class),
        ira: crate::ira_positions::IraRule::Untyped,
        unpriced: None,
        silent_relogin: None,
        account: Some(crate::stamps::SFI),
        cost: Some(BROKERAGE_COST),
    },
];

/// The family brokerage profile's position commands (`crate::brokerage`):
/// per-symbol holdings PLUS the account list (no broker on the profile
/// publishes a net-worth command, but `accounts list` answers each
/// account's `equity` and `cash`). A scalper's intraday book is often EMPTY
/// in the holdings feed — an empty list is a legitimate answer, not a
/// failure — and that is exactly when the accounts feed matters: the idle
/// cash still reaches the household asset total (`assets` = Σ equity, see
/// [`AccountFigures`]).
const BROKERAGE_COMMANDS: &[PositionCommand] = &[
    PositionCommand {
        args: &["positions", "list", "--json"],
        schema: crate::brokerage::POSITIONS_SCHEMA,
        required: true,
        holdings: true,
    },
    PositionCommand {
        args: &["accounts", "list", "--json"],
        schema: crate::brokerage::ACCOUNTS_SCHEMA,
        required: true,
        holdings: true,
    },
];

/// The profile's per-symbol cost keys: the row's total `cost_basis` (etrd,
/// fid) else quantity × `average_price` (a bare decimal; schw publishes
/// only this), the broker's own `open_pl`, and options marked by
/// `asset_type`. An option row reads only the total, never the average.
const BROKERAGE_COST: CostKeys = CostKeys {
    cost: CostKey::TotalElseAverage {
        total: "cost_basis",
        average: "average_price",
    },
    unrealized: Some("open_pl"),
    options: OptionMarker::Field {
        key: "asset_type",
        contains: "option",
    },
};

/// The position source of a broker on the family brokerage profile: every
/// field but the account reading and the IRA rule is the profile's.
pub const fn brokerage_source(b: &crate::brokerage::Brokerage) -> PositionSource {
    PositionSource {
        source_cli: b.cli,
        kind: PositionKind::Asset,
        interest_treatment: None,
        commands: BROKERAGE_COMMANDS,
        cash: crate::cash::CashRule::NoCash,
        ira: b.ira,
        unpriced: None,
        silent_relogin: None,
        account: b.account,
        cost: Some(BROKERAGE_COST),
    }
}

/// The registry entry for a `source_cli`, or `None` when it publishes no
/// position (a fetch/manual/tax-only provider).
pub fn source_for(cli: &str) -> Option<&'static PositionSource> {
    POSITION_SOURCES.iter().find(|s| s.source_cli == cli)
}

/// The pullable provider CLIs, for an empty-state hint.
pub fn source_clis() -> Vec<&'static str> {
    POSITION_SOURCES.iter().map(|s| s.source_cli).collect()
}

// ------------------------------------------------------- on-disk layout + write

/// A given day's snapshot directory (all providers for one date live together).
pub fn dir(as_of: &str) -> String {
    format!("{DIR}/{as_of}")
}

/// The file a provider's snapshot for `as_of` lands in.
pub fn rel(as_of: &str, provider: &str) -> String {
    format!("{}/{provider}.json", dir(as_of))
}

/// Tests only: put a capture in the data root, returning its display path.
/// Writing captures is the collector's.
#[cfg(test)]
pub fn write(store: &Store, rel: &str, capture: &Value) -> Result<String, CliError> {
    crate::capture_store::write(store, rel, capture, "position snapshot")
}

// ----------------------------------------------------------- snapshot assembly

/// Assemble a `tax-position/v1` snapshot from a provider's captured DTOs. Each
/// DTO is stored **verbatim** under its provider schema — they are already
/// schema-tagged, so this adds only the self-describing envelope. Pure/IO-free
/// (the network already happened), so it is unit-tested directly.
///
/// The collector's write side, kept here for the tests that build captures.
#[cfg(test)]
pub fn assemble(
    provider: &str,
    as_of: &str,
    kind: PositionKind,
    sources: &[(&str, Value)],
) -> Value {
    let mut src = Map::new();
    for (schema, dto) in sources {
        src.insert((*schema).to_string(), dto.clone());
    }
    json!({
        "schema": POSITION_SCHEMA,
        "provider": provider,
        "as_of": as_of,
        "kind": kind.as_str(),
        "sources": Value::Object(src),
    })
}

// ---------------------------------------------------------- capturing (with IO)

// -------------------------------------------------------------- reading back

/// Read the LATEST snapshot per provider from the positions store into a
/// `tax-positions/v1` payload ([`POSITIONS_SCHEMA`]). "Latest" is the most
/// recent date directory a provider has a file in; `year`, when given,
/// restricts the search to that tax year's snapshots (positions span years,
/// so the default is the most recent reading regardless of year). A missing
/// store is an **empty** result, not an error — the caller renders a hint to
/// run `tax pull --force`. A provider whose newest capture is left out
/// ([`LeftOut`]) is listed under `left_out`, never dropped silently.
pub fn read_positions(store: &Store, year: Option<u16>) -> Result<Value, CliError> {
    read_positions_in(store, &dated(store, year)?)
}

/// [`read_positions`] over a listing the caller already holds, so a command
/// that also reads the emptied runs lists the store once.
pub fn read_positions_in(store: &Store, dated: &Dated) -> Result<Value, CliError> {
    let latest = read_latest_snapshots_in(store, dated)?;
    let mut providers: Vec<Value> = Vec::new();
    let mut entities: Option<Vec<Entity>> = None;
    for snap in &latest.snapshots {
        if let Some(mut row) = provider_view(snap) {
            if row["kind"] == PositionKind::Debt.as_str() {
                if entities.is_none() {
                    entities = Some(store.load_entities()?);
                }
                let provider = row["provider"].as_str().unwrap_or_default().to_string();
                let entities = entities.as_deref().unwrap_or_default();
                match treatment_for(entities, &provider) {
                    Some(t) => {
                        row["interest_treatment"] = Value::String(t.as_str().to_string());
                    }
                    None => {
                        if let Some(note) = unkeyed_mortgage(entities, &provider) {
                            row["interest_treatment_note"] = Value::String(note);
                        }
                    }
                }
            }
            providers.push(row);
        }
    }
    providers.sort_by(|a, b| a["provider"].as_str().cmp(&b["provider"].as_str()));
    let left_out: Vec<Value> = latest
        .left_out
        .iter()
        .map(|l| {
            json!({
                "provider": l.provider,
                "as_of": l.as_of,
                "code": l.why.as_str(),
                "reason": l.why.reason(),
                "remedy": l.why.remedy(),
            })
        })
        .collect();
    Ok(json!({
        "schema": POSITIONS_SCHEMA,
        "count": providers.len(),
        "providers": providers,
        "left_out": left_out,
    }))
}

/// A provider's capture that a read left out, and why: its newest one
/// ([`Latest::left_out`]), or a dated one a reader needed
/// (`ira_positions::Inputs::unreadable`, which may also be
/// [`LeftOutWhy::NotASnapshot`]). The household's figures read without it
/// would be built as if the provider held nothing, so every reader names it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LeftOut {
    pub provider: String,
    /// The capture's date directory.
    pub as_of: String,
    pub why: LeftOutWhy,
}

/// Why a capture was left out, which decides what to do about it. Only a
/// file that does not parse is lost: a file under another version and
/// another login's capture are good, and a pull cannot capture a past
/// date's balances again, so neither is to be removed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LeftOutWhy {
    /// The file does not parse: a torn write.
    Unparsed,
    /// The file is under another version of the snapshot schema (the
    /// version found): a collector a version ahead of this reader wrote it.
    OtherVersion(String),
    /// Another login's capture: the store's sentence for it
    /// ([`crate::capture_store::one_login_why`]), which says what to do.
    OtherLogin(String),
    /// No file, or one not tagged as a position snapshot: only a reader of
    /// one dated capture names it ([`read_snapshots_why`]); a reader of the
    /// newest captures passes over such a file.
    NotASnapshot,
}

impl LeftOutWhy {
    /// The stable machine tag (`unparsed`, `other_version`, `other_login`,
    /// `not_a_snapshot`).
    pub fn as_str(&self) -> &'static str {
        match self {
            LeftOutWhy::Unparsed => "unparsed",
            LeftOutWhy::OtherVersion(_) => "other_version",
            LeftOutWhy::OtherLogin(_) => "other_login",
            LeftOutWhy::NotASnapshot => "not_a_snapshot",
        }
    }

    /// Why, in words.
    pub fn reason(&self) -> String {
        match self {
            LeftOutWhy::Unparsed => {
                "it is not a readable positions snapshot (it does not parse)".to_string()
            }
            LeftOutWhy::OtherVersion(found) => format!(
                "it is a {found} snapshot, which this reader ({POSITION_SCHEMA}) cannot read"
            ),
            LeftOutWhy::OtherLogin(_) => "it is another login's capture".to_string(),
            LeftOutWhy::NotASnapshot => {
                "it is absent, or not tagged as a position snapshot".to_string()
            }
        }
    }

    /// What to do about it.
    pub fn remedy(&self) -> String {
        match self {
            LeftOutWhy::Unparsed => "restore the file from a copy if one exists; otherwise the \
                                     next pull's capture takes its place as the newest"
                .to_string(),
            LeftOutWhy::OtherVersion(found) => format!(
                "keep the file, which is good: update this reader to one that reads {found} \
                 (a pull writes {found} again)"
            ),
            LeftOutWhy::OtherLogin(sentence) => sentence.clone(),
            LeftOutWhy::NotASnapshot => "restore the capture from a copy if one exists; \
                                         otherwise the next pull's capture takes its place as \
                                         the newest"
                .to_string(),
        }
    }
}

/// The LATEST raw snapshot per provider, and each provider whose latest
/// capture was left out.
#[derive(Debug, Default)]
pub struct Latest {
    pub snapshots: Vec<Value>,
    pub left_out: Vec<LeftOut>,
}

/// The LATEST raw snapshot per provider — the same "most recent date dir"
/// rule as [`read_positions`], without the display projection. The holdings
/// join reads these (it needs the verbatim `sources`, not the Accounts
/// view's rollup).
pub fn read_latest_snapshots(store: &Store, year: Option<u16>) -> Result<Latest, CliError> {
    let best = latest_paths_of(&dated(store, year)?);
    read_latest_snapshots_inner(store, &best)
}

/// provider → the date of its latest snapshot — what the pull's dry run
/// shows as each position capture's stored `as_of`.
pub fn latest_as_of(store: &Store) -> Result<BTreeMap<String, String>, CliError> {
    Ok(latest_paths_of(&dated(store, None)?)
        .into_iter()
        .map(|(provider, (date, _))| (provider, date))
        .collect())
}

/// provider → its snapshot dates, NEWEST FIRST: the ONE scan of the
/// positions store (the `<date>/<provider>.json` shape check and the year
/// prefix filter). Every reader (the latest snapshot, the emptied-run
/// history) goes through it, so the rules cannot drift between them.
/// BTreeMap for stable order.
#[derive(Debug, Default)]
pub struct Dated(BTreeMap<String, Vec<String>>);

/// List the store into a [`Dated`] (one recursive listing).
pub fn dated(store: &Store, year: Option<u16>) -> Result<Dated, CliError> {
    let mut out: BTreeMap<String, Vec<String>> = BTreeMap::new();
    for name in store.backend().list_files_recursive(DIR)? {
        // `list_files_recursive` is recursive; a valid snapshot is exactly
        // `<date>/<provider>.json` — one level down, a `.json` leaf.
        let Some((date, file)) = name.split_once('/') else {
            continue;
        };
        if file.contains('/') || !file.ends_with(".json") {
            continue;
        }
        // Only a date directory holds snapshots: a copy kept under any other
        // name (`backup/`, `old/`) sorts above every date and would pass for
        // the provider's newest reading.
        if date.len() != 10 || crate::core::time::iso_days(date).is_none() {
            continue;
        }
        if year.is_some_and(|y| !date.starts_with(&format!("{y}-"))) {
            continue;
        }
        out.entry(file.trim_end_matches(".json").to_string())
            .or_default()
            .push(date.to_string());
    }
    // ISO dates sort lexicographically: descending is newest first.
    for dates in out.values_mut() {
        dates.sort_unstable_by(|a, b| b.cmp(a));
        dates.dedup();
    }
    Ok(Dated(out))
}

impl Dated {
    /// A provider's snapshot dates, newest first (empty when it has none).
    pub fn dates(&self, provider: &str) -> &[String] {
        self.0.get(provider).map_or(&[], Vec::as_slice)
    }

    /// Every provider with a snapshot, in name order.
    pub fn providers(&self) -> impl Iterator<Item = &str> {
        self.0.keys().map(String::as_str)
    }
}

/// [`read_latest_snapshots`] over a listing the caller already holds, so a
/// pull that also reads dated snapshots lists the store once.
pub fn read_latest_snapshots_in(store: &Store, dated: &Dated) -> Result<Latest, CliError> {
    read_latest_snapshots_inner(store, &latest_paths_of(dated))
}

/// One stored snapshot, or `None` when the file is absent, does not parse,
/// or is not a correctly-tagged snapshot.
pub fn read_snapshot(
    store: &Store,
    as_of: &str,
    provider: &str,
) -> Result<Option<Value>, CliError> {
    let rel = rel(as_of, provider);
    let content = store.backend().read_file(&rel)?;
    let read = noted_snapshot(store, &rel, content.as_deref());
    Ok(crate::capture_store::one_login(store, vec![(rel, read)])?.remove(0))
}

/// [`read_snapshot`] for many `(as_of, provider)` captures, in `wanted`
/// order, read in one batch ([`crate::drive::Backend::read_files`]): the
/// read fails at the first capture, in that order, that fails.
pub fn read_snapshots(
    store: &Store,
    wanted: &[(String, String)],
) -> Result<Vec<Option<Value>>, CliError> {
    Ok(read_snapshots_why(store, wanted)?
        .into_iter()
        .map(Result::ok)
        .collect())
}

/// [`read_snapshots`], keeping why each capture that does not read was
/// left out ([`LeftOutWhy::NotASnapshot`] for one absent or not tagged as a
/// position snapshot), so a reader that needs a dated capture can say what
/// to do about it.
pub fn read_snapshots_why(
    store: &Store,
    wanted: &[(String, String)],
) -> Result<Vec<Result<Value, LeftOutWhy>>, CliError> {
    let rels: Vec<String> = wanted
        .iter()
        .map(|(as_of, provider)| rel(as_of, provider))
        .collect();
    Ok(read_why(store, rels)?
        .into_iter()
        .map(|r| r.map_err(|why| why.unwrap_or(LeftOutWhy::NotASnapshot)))
        .collect())
}

/// [`parse_snapshot`] for a read the store's notes hear about: a file at
/// `rel` that does not parse, or that is under another version of the
/// snapshot schema (a collector a version ahead), is left out with a note
/// ([`Store::take_notes`]), since a left-out snapshot reads as none and the
/// household's figures would be built without that provider. An absent file
/// and a file under an unrelated schema are not noted.
fn noted_snapshot(store: &Store, rel: &str, content: Option<&str>) -> Option<Value> {
    noted(store, rel, content).ok()
}

/// [`noted_snapshot`], keeping why a file was left out
/// ([`snapshot_or_why`]).
fn noted(store: &Store, rel: &str, content: Option<&str>) -> Result<Value, Option<LeftOutWhy>> {
    snapshot_or_why(content).inspect_err(|why| {
        if let Some(why) = why {
            let reason = why.reason();
            let reason = reason.strip_prefix("it ").unwrap_or(&reason);
            store.note(format!("{rel} {reason}; it is left out"));
        }
    })
}

/// A stored file's text as a snapshot, or why not: `Err(Some(why))` for a
/// file a reader must name (it does not parse, or is under another version
/// of the snapshot schema), `Err(None)` for an absent file or one under an
/// unrelated schema.
fn snapshot_or_why(content: Option<&str>) -> Result<Value, Option<LeftOutWhy>> {
    let content = content.ok_or(None)?;
    let Ok(snap) = serde_json::from_str::<Value>(content) else {
        return Err(Some(LeftOutWhy::Unparsed));
    };
    match snap.get("schema").and_then(Value::as_str) {
        Some(POSITION_SCHEMA) => Ok(snap),
        Some(found) if crate::capture_store::same_family(found, POSITION_SCHEMA) => {
            Err(Some(LeftOutWhy::OtherVersion(found.to_string())))
        }
        _ => Err(None),
    }
}

/// A stored file's text as a snapshot: `None` when it does not parse or is
/// not a correctly-tagged snapshot (self-describing: only those are data
/// points).
pub fn parse_snapshot(content: &str) -> Option<Value> {
    serde_json::from_str::<Value>(content)
        .ok()
        .filter(|snap| snap.get("schema").and_then(Value::as_str) == Some(POSITION_SCHEMA))
}

/// Snapshots read ahead in one batch ([`crate::drive::Backend::read_files`])
/// for a reader that asks for them a provider at a time. Only a prefetch: a
/// snapshot asked for that was not read ahead is read then.
#[derive(Default)]
pub struct ReadAhead(BTreeMap<String, Option<String>>);

impl ReadAhead {
    /// Read the `(date, provider)` snapshots in one batch.
    pub fn read(store: &Store, wanted: &[(String, String)]) -> Result<Self, CliError> {
        let mut rels: Vec<String> = wanted.iter().map(|(date, p)| rel(date, p)).collect();
        rels.sort_unstable();
        rels.dedup();
        let contents = store.backend().read_files(&rels)?;
        Ok(Self(rels.into_iter().zip(contents).collect()))
    }

    /// Whether the batch read this snapshot (present, absent or unparsed).
    pub fn holds(&self, as_of: &str, provider: &str) -> bool {
        self.0.contains_key(&rel(as_of, provider))
    }

    /// [`read_snapshot`], from the batch when it holds the file.
    pub fn snapshot(
        &self,
        store: &Store,
        as_of: &str,
        provider: &str,
    ) -> Result<Option<Value>, CliError> {
        match self.0.get(&rel(as_of, provider)) {
            Some(content) => {
                let read = noted_snapshot(store, &rel(as_of, provider), content.as_deref());
                Ok(
                    crate::capture_store::one_login(store, vec![(rel(as_of, provider), read)])?
                        .remove(0),
                )
            }
            None => read_snapshot(store, as_of, provider),
        }
    }
}

/// provider → (latest date dir, store-relative path).
fn latest_paths_of(dated: &Dated) -> BTreeMap<String, (String, String)> {
    dated
        .0
        .iter()
        .filter_map(|(provider, dates)| {
            let date = dates.first()?;
            Some((provider.clone(), (date.clone(), rel(date, provider))))
        })
        .collect()
}

/// Every provider's latest snapshot, read in one batch, in provider order,
/// and each one left out ([`LeftOut`]).
fn read_latest_snapshots_inner(
    store: &Store,
    best: &BTreeMap<String, (String, String)>,
) -> Result<Latest, CliError> {
    let rels: Vec<String> = best.values().map(|(_date, path)| path.clone()).collect();
    let mut out = Latest::default();
    for ((provider, (date, _)), read) in best.iter().zip(read_why(store, rels)?) {
        match read {
            Ok(snap) => out.snapshots.push(snap),
            Err(Some(why)) => out.left_out.push(LeftOut {
                provider: provider.clone(),
                as_of: date.clone(),
                why,
            }),
            // Absent, or not a positions snapshot at all: not one.
            Err(None) => {}
        }
    }
    Ok(out)
}

/// The files at `rels` read in one batch, each as a snapshot or why not:
/// `Err(Some(why))` for one a reader must name (it does not parse, is under
/// another version, or is another login's), `Err(None)` for one absent or
/// under an unrelated schema. Each one named is noted too.
fn read_why(
    store: &Store,
    rels: Vec<String>,
) -> Result<Vec<Result<Value, Option<LeftOutWhy>>>, CliError> {
    let contents = store.backend().read_files(&rels)?;
    let mut read: Vec<(String, Option<Value>)> = Vec::new();
    let mut why: Vec<Option<LeftOutWhy>> = Vec::new();
    for (rel, content) in rels.into_iter().zip(contents) {
        let (snap, left_out) = match noted(store, &rel, content.as_deref()) {
            Ok(snap) => (Some(snap), None),
            Err(why) => (None, why),
        };
        why.push(left_out);
        read.push((rel, snap));
    }
    let kept = crate::capture_store::one_login_why(store, read)?;
    Ok(kept
        .into_iter()
        .zip(why)
        .map(|(snap, why)| match (snap, why) {
            (Ok(snap), _) => Ok(snap),
            (Err(_), Some(why)) => Err(Some(why)),
            (Err(Some(sentence)), None) => Err(Some(LeftOutWhy::OtherLogin(sentence))),
            (Err(None), None) => Err(None),
        })
        .collect())
}

/// The date a capture's figures are as of: the oldest `as_of` its envelope
/// or any of its feeds states. A live feed is read at the pull, so its
/// envelope's date is its data's; an offline one (fid, lnc: a stored import)
/// dates its own feed, and an old import pulled today is that old. A stated
/// date that is not an ISO date is passed over.
pub fn data_as_of(snap: &Value) -> String {
    let envelope = snap
        .get("as_of")
        .and_then(Value::as_str)
        .unwrap_or_default();
    snap.get("sources")
        .and_then(Value::as_object)
        .into_iter()
        .flat_map(|s| s.values())
        .filter_map(|dto| dto.get("as_of").and_then(Value::as_str))
        .filter(|d| d.len() == 10 && crate::core::time::iso_days(d).is_some())
        .chain(Some(envelope).filter(|d| !d.is_empty()))
        .min()
        .unwrap_or_default()
        .to_string()
}

#[cfg(test)]
mod tests;
