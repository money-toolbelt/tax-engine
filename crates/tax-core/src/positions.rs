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

/// The schema a position snapshot is tagged with. Every persisted artifact in
/// this repo carries a version discriminator, so a snapshot is self-describing:
/// a file dropped into the positions tree by hand — or by a future command
/// writing alongside — is not mistaken for one of these, and the reader has a
/// defined skip when the shape next changes.
pub const POSITION_SCHEMA: &str = "tax-position/v1";

/// The root of the dated position store, under the data root.
pub const DIR: &str = "positions";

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
    // SoFi — checking and savings accounts through the same net-worth/v1
    // profile, so cash balances land beside the brokerages and the
    // emergency-fund rungs can eventually read machine-fed cash. Captures
    // once a SoFi entity with `source_cli: sfi` exists.
    PositionSource {
        source_cli: "sfi",
        kind: PositionKind::Asset,
        interest_treatment: None,
        commands: &[PositionCommand {
            args: &["net-worth", "--json"],
            schema: "net-worth/v1",
            required: true,
            holdings: true,
        }],
        cash: crate::cash::CashRule::ByType(crate::cash::sfi_class),
        ira: crate::ira_positions::IraRule::Untyped,
        unpriced: None,
        silent_relogin: None,
        account: None,
        cost: None,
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
/// `tax-positions/v1` payload. "Latest" is the most recent date directory a
/// provider has a file in; `year`, when given, restricts the search to that tax
/// year's snapshots (positions span years, so the default is the most recent
/// reading regardless of year). A missing store is an **empty** result, not an
/// error — the caller renders a hint to run `tax pull --force`.
pub fn read_positions(store: &Store, year: Option<u16>) -> Result<Value, CliError> {
    read_positions_in(store, &dated(store, year)?)
}

/// [`read_positions`] over a listing the caller already holds, so a command
/// that also reads the emptied runs lists the store once.
pub fn read_positions_in(store: &Store, dated: &Dated) -> Result<Value, CliError> {
    let best = latest_paths_of(dated);
    let mut providers: Vec<Value> = Vec::new();
    let mut entities: Option<Vec<Entity>> = None;
    for snap in read_latest_snapshots_inner(store, &best)? {
        if let Some(mut row) = provider_view(&snap) {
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
    Ok(json!({
        "count": providers.len(),
        "providers": providers,
    }))
}

/// The LATEST raw snapshot per provider — the same "most recent date dir"
/// rule as [`read_positions`], without the display projection. The holdings
/// join reads these (it needs the verbatim `sources`, not the Accounts
/// view's rollup).
pub fn read_latest_snapshots(store: &Store, year: Option<u16>) -> Result<Vec<Value>, CliError> {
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
pub fn read_latest_snapshots_in(store: &Store, dated: &Dated) -> Result<Vec<Value>, CliError> {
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
    let rels: Vec<String> = wanted
        .iter()
        .map(|(as_of, provider)| rel(as_of, provider))
        .collect();
    let read = store.backend().read_files(&rels)?;
    let read: Vec<(String, Option<Value>)> = rels
        .into_iter()
        .zip(read)
        .map(|(rel, c)| {
            let snap = noted_snapshot(store, &rel, c.as_deref());
            (rel, snap)
        })
        .collect();
    crate::capture_store::one_login(store, read)
}

/// [`parse_snapshot`] for a read the store's notes hear about: a file at
/// `rel` that does not parse, or that is under another version of the
/// snapshot schema (a collector a version ahead), is left out with a note
/// ([`Store::take_notes`]), since a left-out snapshot reads as none and the
/// household's figures would be built without that provider. An absent file
/// and a file under an unrelated schema are not noted.
fn noted_snapshot(store: &Store, rel: &str, content: Option<&str>) -> Option<Value> {
    let content = content?;
    let Ok(snap) = serde_json::from_str::<Value>(content) else {
        store.note(format!(
            "{rel} is not a readable positions snapshot (it does not parse); it is left out"
        ));
        return None;
    };
    match snap.get("schema").and_then(Value::as_str) {
        Some(POSITION_SCHEMA) => Some(snap),
        Some(found) if crate::capture_store::same_family(found, POSITION_SCHEMA) => {
            store.note(format!(
                "{rel} is a {found} snapshot, which this reader ({POSITION_SCHEMA}) cannot \
                 read; it is left out"
            ));
            None
        }
        _ => None,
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

/// Every provider's latest snapshot, read in one batch, in provider order.
fn read_latest_snapshots_inner(
    store: &Store,
    best: &BTreeMap<String, (String, String)>,
) -> Result<Vec<Value>, CliError> {
    let rels: Vec<String> = best.values().map(|(_date, path)| path.clone()).collect();
    let read = store.backend().read_files(&rels)?;
    let read: Vec<(String, Option<Value>)> = rels
        .into_iter()
        .zip(read)
        .map(|(rel, c)| {
            let snap = noted_snapshot(store, &rel, c.as_deref());
            (rel, snap)
        })
        .collect();
    let kept = crate::capture_store::one_login(store, read)?;
    Ok(kept.into_iter().flatten().collect())
}

// ------------------------------------------------- the emptied-account signal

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

/// Every provider whose latest snapshot in the listing shows
/// the account empty, with its trailing run. Snapshots are read newest first
/// and the walk stops at the first non-empty reading, so a provider that
/// holds something costs one reading, in a batch with every other
/// provider's. A file that does not parse as a snapshot
/// ends the run: it is no evidence the account stayed empty. The trade check
/// reads the trades captures from the run's first year through `today`'s
/// year, in one batch, and only when some provider has a run.
pub fn emptied_runs(
    store: &Store,
    dated: &Dated,
    today: &str,
) -> Result<BTreeMap<String, EmptiedRun>, CliError> {
    // Each round reads, in one batch, the next readings of every provider
    // still in an empty run: one apiece first (most providers hold
    // something, and stop there), then twice as many each round, so a long
    // run costs a few batches rather than a read per reading. A reading past
    // a provider's first non-empty one is read but not used.
    let mut readings: BTreeMap<&str, Vec<(&str, Holding)>> = BTreeMap::new();
    let mut open: Vec<&str> = dated.providers().collect();
    let (mut done, mut ahead) = (0usize, 1usize);
    while !open.is_empty() {
        let wanted: Vec<(&str, &str)> = open
            .iter()
            .flat_map(|p| {
                let dates = dated.dates(p).iter().skip(done).take(ahead);
                dates.map(move |d| (*p, d.as_str()))
            })
            .collect();
        let rels: Vec<String> = wanted.iter().map(|(p, d)| rel(d, p)).collect();
        let contents = store.backend().read_files(&rels)?;
        let mut stopped: BTreeSet<&str> = BTreeSet::new();
        for ((provider, date), content) in wanted.into_iter().zip(contents) {
            if stopped.contains(provider) {
                continue;
            }
            let h = content
                .as_deref()
                .and_then(parse_snapshot)
                .map_or(Holding::Unknown, |s| holding(&s));
            readings.entry(provider).or_default().push((date, h));
            if h != Holding::Empty {
                stopped.insert(provider);
            }
        }
        done += ahead;
        ahead *= 2;
        open.retain(|p| !stopped.contains(p) && dated.dates(p).len() > done);
    }
    let mut runs = BTreeMap::new();
    for (provider, readings) in readings {
        if let Some(run) = trailing_empty_run(provider, readings) {
            runs.insert(provider.to_string(), run);
        }
    }
    attach_trades_after(store, &mut runs, today)?;
    Ok(runs)
}

/// Stamp each run with the latest captured trade dated strictly after its
/// `since`. A liquidation dated the day of the first empty reading is the
/// emptying itself, not later activity.
fn attach_trades_after(
    store: &Store,
    runs: &mut BTreeMap<String, EmptiedRun>,
    today: &str,
) -> Result<(), CliError> {
    let year_of = |d: &str| d.get(..4).and_then(|y| y.parse::<u16>().ok());
    let Some(first) = runs.values().filter_map(|r| year_of(&r.since)).min() else {
        return Ok(());
    };
    let last = year_of(today).unwrap_or(first).max(first);
    let years = crate::trades::read_years(store, |y| (first..=last).contains(&y))?;
    for pts in years.into_values() {
        for pt in pts {
            let Some(run) = runs.get_mut(&pt.provider) else {
                continue;
            };
            let latest_after = pt
                .trades
                .iter()
                .map(|t| t.date.as_str())
                .filter(|d| *d > run.since.as_str())
                .max();
            if let Some(d) = latest_after {
                if run.trade_after.as_deref().is_none_or(|have| d > have) {
                    run.trade_after = Some(d.to_string());
                }
            }
        }
    }
    Ok(())
}

// ------------------------------------------------ the account-status policy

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

/// Where a feed's row carries its cost: an average price per share (times
/// the quantity), the position's total cost basis, or the total where the
/// row carries one and the average price where it does not (the brokerage
/// profile: etrd and fid publish the total, schw only the average).
#[derive(Debug, Clone, Copy)]
pub enum CostKey {
    AveragePrice(&'static str),
    Total(&'static str),
    TotalElseAverage {
        total: &'static str,
        average: &'static str,
    },
}

impl CostKey {
    /// The key of the row's total cost basis, when the feed publishes one —
    /// the only cost an option row is read with (its multiplier is in it).
    fn total(self) -> Option<&'static str> {
        match self {
            CostKey::Total(key) | CostKey::TotalElseAverage { total: key, .. } => Some(key),
            CostKey::AveragePrice(_) => None,
        }
    }

    /// The key of the row's average price per share, when the feed
    /// publishes one.
    fn average(self) -> Option<&'static str> {
        match self {
            CostKey::AveragePrice(key) | CostKey::TotalElseAverage { average: key, .. } => {
                Some(key)
            }
            CostKey::Total(_) => None,
        }
    }
}

/// One provider's per-symbol cost keys: where the row carries its cost, and
/// the key holding the provider's own unrealized P/L (`None` when the feed
/// publishes none).
#[derive(Debug, Clone, Copy)]
pub struct CostKeys {
    pub cost: CostKey,
    pub unrealized: Option<&'static str>,
    /// How the feed marks an option row — whose average price is per
    /// underlying share while its value carries the contract multiplier, so
    /// its basis is never derived from quantity × price.
    pub options: OptionMarker,
}

/// How a per-symbol feed marks its option rows.
#[derive(Debug, Clone, Copy)]
pub enum OptionMarker {
    /// The row's `key` field contains `contains` (case-insensitive).
    Field {
        key: &'static str,
        contains: &'static str,
    },
    /// The feed serves no option rows.
    NotPublished,
}

impl OptionMarker {
    fn marks(&self, row: &Value) -> bool {
        match self {
            OptionMarker::Field { key, contains } => row
                .get(*key)
                .and_then(Value::as_str)
                .is_some_and(|v| v.to_ascii_lowercase().contains(contains)),
            OptionMarker::NotPublished => false,
        }
    }
}

/// A snapshot's per-symbol rows as typed positions — `None` when the
/// snapshot carries no `position-list/v1` source at all (a net-worth-only
/// provider: the holdings join's "uncovered" case). The payload shape
/// knowledge (family rows lead symbol + quantity/qty; `market_value` is a
/// Money object where served; `CURRENCY_USD` is cash, not a holding) lives
/// HERE with the store's other shapes, so the command layer never reaches
/// into snapshot internals. A stamping provider's account-tax fields are
/// read by its adapter in `crate::stamps`, via the registry.
///
/// Cost and unrealized P/L, per provider shape (the registry's [`CostKeys`]): the average
/// price arrives as `average_entry_price` (alp), `average_buy_price` (rhd) or
/// `average_price` (schw, a bare decimal string), m1f publishes the total
/// `cost_basis` itself, and the provider's own unrealized figure arrives as
/// `unrealized_pl` (alp) or `open_pl` (schw). The provider figure wins; a row
/// without one derives `market_value − cost basis`. An option row never
/// derives: its average price is per underlying share while its value
/// carries the contract multiplier, so quantity × price would be off by that
/// multiplier. Only a provider-published figure is trusted there.
pub fn per_symbol_rows(snap: &Value) -> Option<Vec<crate::estimate::holdings::SymbolPosition>> {
    match (equity_rows(snap), option_rows(snap)) {
        (None, None) => None,
        (equities, options) => Some(
            equities
                .unwrap_or_default()
                .into_iter()
                .chain(options.unwrap_or_default())
                .collect(),
        ),
    }
}

/// What the reader decided about a per-symbol row beyond its position.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum RowKind {
    Equity,
    /// `canonical`: keyed by the contract identity the trades lifts give
    /// the same contract. A row without one is keyed so it never matches.
    Option {
        canonical: bool,
    },
}

type ReadRow = (
    crate::estimate::holdings::SymbolPosition,
    RowKind,
    Option<crate::stamps::AccountTag>,
);

/// The account tag of a provider's row, through its registry reader
/// ([`PositionSource::account`]); `None` for a provider that tags none.
fn account_of(provider: &str, row: &Value) -> Option<crate::stamps::AccountTag> {
    source_for(provider)
        .and_then(|s| s.account)
        .and_then(|stamp| stamp.tag_of(row))
}

/// What a snapshot says of the provider's accounts, by number: its account
/// list (`account-list/v1`: kind, nickname, default, opening day) and the
/// account tags on its per-symbol rows. Labels the realized-gains books
/// (`crate::books`).
pub fn account_facts(snap: &Value) -> BTreeMap<String, crate::accounts::AccountFacts> {
    let provider = snap.get("provider").and_then(Value::as_str).unwrap_or("?");
    let sources = snap.get("sources");
    let mut out = sources
        .and_then(|s| s.get(crate::accounts::ACCOUNT_LIST_SCHEMA))
        .map(crate::accounts::account_list_facts)
        .unwrap_or_default();
    for schema in ["position-list/v1", OPTION_POSITIONS_SCHEMA] {
        let rows = sources
            .and_then(|s| s.get(schema))
            .and_then(|d| d.get("items"))
            .and_then(Value::as_array);
        for tag in rows
            .into_iter()
            .flatten()
            .filter_map(|r| account_of(provider, r))
        {
            if let Some(number) = tag.number {
                out.entry(number)
                    .or_default()
                    .merge(&crate::accounts::AccountFacts {
                        kind: Some(tag.kind),
                        default: tag.default,
                        ..Default::default()
                    });
            }
        }
    }
    out
}

/// The `position-list/v1` half of [`per_symbol_rows`].
fn equity_rows(snap: &Value) -> Option<Vec<crate::estimate::holdings::SymbolPosition>> {
    Some(read_equity_rows(snap)?.into_iter().map(|r| r.0).collect())
}

/// [`equity_rows`] with each row's [`RowKind`]. An option row there
/// (schw/alp mark theirs) is keyed by the canonical contract identity
/// ([`crate::contract::normalize_occ_symbol`]) — the key the trades lifts give
/// the same contract, so a held lot and a recent buy of it match. A short
/// reads negative: a feed that states the side apart (alp's `side: short`)
/// has it signed here.
fn read_equity_rows(snap: &Value) -> Option<Vec<ReadRow>> {
    let provider = snap.get("provider").and_then(Value::as_str).unwrap_or("?");
    let source = source_for(provider);
    let cost_keys = source.and_then(|s| s.cost);
    let stamp = source.and_then(|s| s.account).map(|s| s.tax);
    let feed = snap
        .get("sources")
        .and_then(|s| s.get("position-list/v1"))?;
    let items = feed.get("items").and_then(Value::as_array)?;
    // A feed that dates itself serves a stored snapshot (fid's imported
    // export), not a live read at the pull.
    let feed_as_of = feed
        .get("as_of")
        .and_then(Value::as_str)
        .filter(|d| !d.is_empty())
        .map(str::to_string);
    Some(
        items
            .iter()
            .filter_map(|row| {
                let symbol = row.get("symbol").and_then(Value::as_str)?;
                if symbol.is_empty() || symbol == "CURRENCY_USD" {
                    return None;
                }
                let short = row.get("side").and_then(Value::as_str) == Some("short");
                let quantity = row
                    .get("quantity")
                    .or_else(|| row.get("qty"))
                    .and_then(Value::as_str)
                    .map(|q| {
                        if short && !q.starts_with('-') {
                            format!("-{}", q.trim_start_matches('+'))
                        } else {
                            q.to_string()
                        }
                    });
                // A provider valuation may carry sub-cent precision (alp's
                // do): parsed at its own precision and rounded once to cents
                // — a cents-only parse dropped the value and mis-named the
                // provider value-less.
                let market_value = row
                    .pointer("/market_value/amount")
                    .and_then(Value::as_str)
                    .and_then(|s| Amount::parse_valuation(s).ok());
                let is_option = cost_keys.is_some_and(|k| k.options.marks(row));
                let (symbol, kind) = if is_option {
                    let (key, expiry) = crate::contract::normalize_occ_symbol(symbol);
                    let canonical = expiry.is_some();
                    (key, RowKind::Option { canonical })
                } else {
                    (symbol.to_string(), RowKind::Equity)
                };
                // The provider holds no basis for the position (etrd's
                // `basis_known: false`): no cost, no gain, never a zero
                // cost read as all gain.
                let basis_known = row.get("basis_known").and_then(Value::as_bool) != Some(false);
                let cost = cost_keys.map(|k| k.cost).filter(|_| basis_known);
                let total = cost
                    .and_then(CostKey::total)
                    .and_then(|key| money_str(row, key))
                    .and_then(|total| Amount::parse_valuation(total).ok());
                let cost_basis = if is_option {
                    // An option's average price is per underlying share while
                    // its value carries the multiplier: only a total reads.
                    total
                } else {
                    total.or_else(|| {
                        cost.and_then(CostKey::average)
                            .and_then(|key| money_str(row, key))
                            .and_then(|price| Amount::parse_micro_dollars(price).ok())
                            .zip(
                                quantity
                                    .as_deref()
                                    .and_then(crate::estimate::realized::parse_qty),
                            )
                            .and_then(|(price, qty)| {
                                Amount::from_micro_times_millionths(price, qty)
                            })
                    })
                };
                // A cash-equivalent row with neither a quantity nor a cost is
                // the account's core cash sweep (fid's `HELD IN MONEY
                // MARKET`): cash, whose basis is its value, so it carries no
                // gain or loss rather than reading as one without a basis.
                let core_cash = quantity.is_none()
                    && cost_basis.is_none()
                    && row.get("asset_type").and_then(Value::as_str) == Some("CASH_EQUIVALENT");
                let cost_basis = if core_cash { market_value } else { cost_basis };
                let unrealized = cost_keys
                    .and_then(|k| k.unrealized)
                    .filter(|_| basis_known)
                    .and_then(|k| money_str(row, k))
                    .and_then(|s| Amount::parse_valuation(s).ok())
                    .or_else(|| Some(market_value? - cost_basis?));
                let position = crate::estimate::holdings::SymbolPosition {
                    provider: provider.to_string(),
                    symbol,
                    quantity,
                    market_value,
                    cost_basis,
                    unrealized,
                    basis_known,
                    lots: if basis_known {
                        tax_lots(row)
                    } else {
                        Vec::new()
                    },
                    as_of: feed_as_of.clone(),
                    account: stamp.map_or(AccountTax::Unreported, |read| read(row)),
                };
                Some((position, kind, account_of(provider, row)))
            })
            .collect(),
    )
}

/// The schema an open-option-positions feed answers (rhd, robinhood-cli
/// docs/api.md §3.9).
pub const OPTION_POSITIONS_SCHEMA: &str = "option-position-list/v1";

/// A snapshot's open option lots (`option-position-list/v1`) as typed
/// positions — `None` when the snapshot carries no such source.
///
/// Every figure is the provider's own, valued at the mark: `cost_basis`
/// (the clearing firm's FIFO remaining-lot basis), `market_value` (mark ×
/// multiplier × contracts) and `unrealized_pl`, all signed by position — a
/// short carries negative basis and value, so its P/L still reads
/// value − basis. Nothing is derived from a per-share price here (the
/// multiplier trap [`per_symbol_rows`] names); a row without the provider's
/// P/L derives it only from the two provider totals. The symbol is the
/// canonical contract identity (`ROOT YYYY-MM-DD call|put STRIKE`,
/// [`crate::contract::contract_key`]) — the key the trades lifts give the
/// same contract — falling back to the OCC symbol, normalized the same way.
/// A short lot's quantity reads negative.
pub fn option_rows(snap: &Value) -> Option<Vec<crate::estimate::holdings::SymbolPosition>> {
    Some(read_option_rows(snap)?.into_iter().map(|r| r.0).collect())
}

/// [`option_rows`] with each row's [`RowKind`].
fn read_option_rows(snap: &Value) -> Option<Vec<ReadRow>> {
    let provider = snap.get("provider").and_then(Value::as_str).unwrap_or("?");
    let stamp = source_for(provider).and_then(|s| s.account).map(|s| s.tax);
    let items = snap
        .get("sources")
        .and_then(|s| s.get(OPTION_POSITIONS_SCHEMA))
        .and_then(|d| d.get("items"))
        .and_then(Value::as_array)?;
    Some(
        items
            .iter()
            .enumerate()
            .filter_map(|(i, row)| {
                let str_of = |k: &str| row.get(k).and_then(Value::as_str);
                let root = str_of("symbol")?;
                let (symbol, canonical) = match (
                    str_of("expiration_date"),
                    str_of("option_type"),
                    money_str(row, "strike_price"),
                ) {
                    (Some(exp), Some(t), Some(strike)) => {
                        (crate::contract::contract_key(root, exp, t, strike), true)
                    }
                    _ => match str_of("occ_symbol").map(crate::contract::normalize_occ_symbol) {
                        Some((key, Some(_))) => (key, true),
                        // No contract identity at all: still screened, but
                        // never under the bare ticker (that would match the
                        // stock's trades as if they were this lot's), and
                        // never under a key another unresolved lot shares
                        // (the holdings join folds equal symbols into one
                        // row) — the provider's option id, else the row's
                        // place in the feed, keeps each lot its own.
                        _ => match str_of("option_id") {
                            Some(id) => (format!("{root} option {id}"), false),
                            None => (format!("{root} option #{}", i + 1), false),
                        },
                    },
                };
                let quantity = str_of("quantity").map(|q| {
                    if str_of("position_type") == Some("short") {
                        format!("-{q}")
                    } else {
                        q.to_string()
                    }
                });
                let money =
                    |k: &str| money_str(row, k).and_then(|s| Amount::parse_valuation(s).ok());
                let market_value = money("market_value");
                let cost_basis = money("cost_basis");
                let unrealized =
                    money("unrealized_pl").or_else(|| Some(market_value? - cost_basis?));
                let position = crate::estimate::holdings::SymbolPosition {
                    provider: provider.to_string(),
                    symbol,
                    quantity,
                    market_value,
                    cost_basis,
                    unrealized,
                    basis_known: true,
                    lots: Vec::new(),
                    as_of: None,
                    account: stamp.map_or(AccountTax::Unreported, |read| read(row)),
                };
                Some((
                    position,
                    RowKind::Option { canonical },
                    account_of(provider, row),
                ))
            })
            .collect(),
    )
}

/// What a snapshot's per-symbol feeds held, per symbol: the evidence the
/// realized engine reconciles the lots carried in from earlier years
/// against ([`crate::estimate::realized::HeldBook`]). Equities and options
/// are told apart as the feeds' readers decide ([`RowKind`]). Options
/// count as covered only when the capture carries them (the
/// option-positions feed was captured, or the per-symbol feed marks option
/// rows, [`OptionMarker::Field`]) and every option row is keyed by its
/// contract identity: a row without one could be any carried contract, so
/// the capture then checks no option lot. A symbol listed more than once
/// (one row per account) sums. Rows tagged with a non-default account
/// (read by the registry's [`PositionSource::account`]) go to that account's own book in `accounts`,
/// because the engine keeps one FIFO book per account; the rest are the
/// default account's. `Err` says why the snapshot cannot bound the
/// carried lots: no per-symbol feed, or a page-capped one (an unlisted
/// symbol would read as sold).
pub fn held_book(
    snap: &Value,
    as_of: &str,
) -> Result<crate::estimate::realized::HeldBook, crate::estimate::realized::UnverifiedReason> {
    use crate::estimate::realized::UnverifiedReason;
    let as_of = as_of.to_string();
    if per_symbol_capped(snap) {
        return Err(UnverifiedReason::PageCapped { as_of });
    }
    let Some(equities) = read_equity_rows(snap) else {
        return Err(UnverifiedReason::NoPerSymbolFeed { as_of });
    };
    let provider = snap.get("provider").and_then(Value::as_str).unwrap_or("?");
    let options = read_option_rows(snap);
    let marks_options = source_for(provider)
        .and_then(|s| s.cost)
        .is_some_and(|k| matches!(k.options, OptionMarker::Field { .. }));
    let covered = options.is_some() || marks_options;
    let rows: Vec<ReadRow> = equities
        .into_iter()
        .chain(options.unwrap_or_default())
        .collect();
    let unkeyed = rows
        .iter()
        .any(|(_, kind, _)| *kind == RowKind::Option { canonical: false });
    let empty = || crate::estimate::realized::HeldBook {
        as_of: as_of.clone(),
        options: if unkeyed {
            Err(UnverifiedReason::UnkeyedOptionRow {
                as_of: as_of.clone(),
            })
        } else if covered {
            Ok(BTreeMap::new())
        } else {
            Err(UnverifiedReason::NoOptionFeed {
                as_of: as_of.clone(),
            })
        },
        equities: BTreeMap::new(),
        unknown: Default::default(),
        accounts: BTreeMap::new(),
        tagged: false,
        default_accounts: Default::default(),
    };
    let mut main = empty();
    main.tagged = rows.iter().any(|(_, _, account)| account.is_some());
    for (row, kind, account) in rows {
        if let Some(number) = account
            .as_ref()
            .filter(|t| t.default)
            .and_then(|t| t.number.clone())
        {
            main.default_accounts.insert(number);
        }
        let book = match account.and_then(|tag| tag.book()) {
            Some(number) => main.accounts.entry(number).or_insert_with(empty),
            None => &mut main,
        };
        let Some(qty) = row
            .quantity
            .as_deref()
            .and_then(crate::estimate::realized::parse_qty)
        else {
            book.unknown.insert(row.symbol);
            continue;
        };
        let held = match kind {
            RowKind::Equity => book.equities.entry(row.symbol).or_insert(0),
            RowKind::Option { .. } => match book.options.as_mut() {
                Ok(options) => options.entry(row.symbol).or_insert(0),
                Err(_) => continue,
            },
        };
        *held += qty;
    }
    Ok(main)
}

/// The per-symbol positions from the latest snapshot per provider.
#[derive(Debug, Default)]
pub struct SymbolPositions {
    pub positions: Vec<crate::estimate::holdings::SymbolPosition>,
    /// Holdings no per-symbol feed shows: a provider with account totals
    /// only, or a feed its capture skipped (see
    /// [`crate::estimate::holdings::Uncovered`]).
    pub uncovered: Vec<crate::estimate::holdings::Uncovered>,
    /// Providers whose per-symbol feed was page-capped (`truncated: true`).
    pub capped: Vec<String>,
    /// The position and account feeds whose CLI warned they may be
    /// incomplete (`crate::feed_warning`), as stored with the capture.
    pub warned: Vec<crate::feed_warning::Warned>,
}

/// Read the latest per-symbol positions — by `tax holdings` and by
/// `tax next`'s loss-harvest rung.
pub fn symbol_positions(store: &Store) -> Result<SymbolPositions, CliError> {
    let mut out = SymbolPositions::default();
    for snap in read_latest_snapshots(store, None)? {
        if snap.get("kind").and_then(Value::as_str) != Some("asset") {
            continue; // debts have no symbols
        }
        let provider = snap
            .get("provider")
            .and_then(Value::as_str)
            .unwrap_or("?")
            .to_string();
        if per_symbol_capped(&snap) {
            out.capped.push(provider.clone());
        }
        out.warned.extend(crate::feed_warning::of_capture(&snap));
        // A supplementary feed the capture skipped hides that slice of the
        // provider's holdings: typed as not-captured, so every screen voices
        // the gap with its cause.
        out.uncovered.extend(skipped_feeds(&snap, &provider));
        match per_symbol_rows(&snap) {
            Some(rows) => out.positions.extend(rows),
            None => out
                .uncovered
                .push(crate::estimate::holdings::Uncovered::NoPerSymbolFeed(
                    provider,
                )),
        }
    }
    Ok(out)
}

/// The year's return-of-capital checks and the reads they missed.
pub struct ReturnOfCapitalChecks {
    pub checks: Vec<crate::estimate::return_of_capital::Check>,
    /// A neighbouring year's income capture, or the positions store, that
    /// did not read.
    pub unread: Vec<crate::estimate::return_of_capital::Unread>,
}

/// Each return-of-capital payment of `year` checked against the broker's
/// basis in the positions captures that bracket it inside its window
/// ([`crate::estimate::return_of_capital::window`], `check`). Reads nothing
/// without a payment; otherwise the income captures of the years either
/// side (the window), one listing of the positions store and one batch of
/// the bracketing captures. A positions store that does not read leaves
/// each payment unchecked and is named (`positions_store`), so it costs
/// the check, never the command.
pub fn return_of_capital_checks(
    store: &Store,
    year: u16,
    payments: &[crate::estimate::return_of_capital::Payment],
) -> ReturnOfCapitalChecks {
    use crate::estimate::return_of_capital::{unread_checks, Unread, UnreadCode};
    if payments.is_empty() {
        return ReturnOfCapitalChecks {
            checks: Vec::new(),
            unread: Vec::new(),
        };
    }
    let (neighbours, unread) = crate::income::return_of_capital_neighbours(store, year);
    match checked(store, year, payments, &neighbours) {
        Ok(checks) => ReturnOfCapitalChecks { checks, unread },
        // Nothing is compared, so what the neighbouring years would have
        // bounded is moot.
        Err(e) => ReturnOfCapitalChecks {
            checks: unread_checks(payments, &e.to_string()),
            unread: vec![Unread {
                code: UnreadCode::PositionsStore,
                path: Some(format!("{DIR}/")),
                sentence: format!(
                    "the positions captures could not be read ({e}), so the broker's basis is \
                     not checked against the year's return of capital"
                ),
                error: e.to_string(),
            }],
        },
    }
}

/// [`return_of_capital_checks`] once the window's neighbours are read. An
/// error is the positions store's.
fn checked(
    store: &Store,
    year: u16,
    payments: &[crate::estimate::return_of_capital::Payment],
    neighbours: &crate::estimate::return_of_capital::Neighbours,
) -> Result<Vec<crate::estimate::return_of_capital::Check>, CliError> {
    use crate::estimate::return_of_capital::{bracket, check, window, Pick};
    let dated = dated(store, None)?;
    let windows: Vec<_> = payments
        .iter()
        .map(|p| window(year, p, neighbours))
        .collect();
    let brackets: Vec<(Pick, Pick)> = payments
        .iter()
        .zip(&windows)
        .map(|(p, w)| bracket(dated.dates(&p.provider), p, w))
        .collect();
    let mut wanted: Vec<(String, String)> = payments
        .iter()
        .zip(&brackets)
        .flat_map(|(p, (before, after))| {
            [before, after].into_iter().filter_map(|pick| match pick {
                Pick::At(date) => Some((date.to_string(), p.provider.clone())),
                _ => None,
            })
        })
        .collect();
    wanted.sort();
    wanted.dedup();
    let read = read_snapshots(store, &wanted)?;
    let rows: BTreeMap<(String, String), Option<Vec<crate::estimate::holdings::SymbolPosition>>> =
        wanted
            .into_iter()
            .zip(read)
            .map(|(key, snap)| (key, snap.as_ref().and_then(per_symbol_rows)))
            .collect();
    Ok(payments
        .iter()
        .zip(&windows)
        .zip(brackets)
        .map(|((p, w), (before, after))| {
            check(
                p,
                w,
                side(before, &rows, &p.provider),
                side(after, &rows, &p.provider),
            )
        })
        .collect())
}

/// A bracket's pick as the store read it: a capture with its rows.
fn side<'a>(
    pick: crate::estimate::return_of_capital::Pick<'a>,
    rows: &'a BTreeMap<(String, String), Option<Vec<crate::estimate::holdings::SymbolPosition>>>,
    provider: &str,
) -> crate::estimate::return_of_capital::Side<'a> {
    use crate::estimate::return_of_capital::{Pick, Side, Snapshot};
    match pick {
        Pick::At(date) => Side::Capture(Snapshot {
            date,
            rows: rows
                .get(&(date.to_string(), provider.to_string()))
                .and_then(Option::as_deref),
        }),
        Pick::Missing => Side::Missing,
        Pick::Outside(date) => Side::Outside(date),
    }
}

/// The per-symbol slices a snapshot's capture skipped (its `skipped`
/// schemas — a supplementary command the installed CLI lacked), typed so
/// every screen names the cause: `options` for the option-positions feed,
/// the schema itself for anything else. A feed the registry says lists no
/// holdings ([`PositionCommand::holdings`]) uncovers none; a schema the
/// registry no longer declares is counted as one that did.
fn skipped_feeds(snap: &Value, provider: &str) -> Vec<crate::estimate::holdings::Uncovered> {
    let lists_holdings = |schema: &str| {
        source_for(provider)
            .and_then(|s| s.commands.iter().find(|c| c.schema == schema))
            .is_none_or(|c| c.holdings)
    };
    snap.get("skipped")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .filter(|schema| lists_holdings(schema))
        .map(
            |schema| crate::estimate::holdings::Uncovered::FeedNotCaptured {
                provider: provider.to_string(),
                feed: match schema {
                    OPTION_POSITIONS_SCHEMA => "options".to_string(),
                    other => other.to_string(),
                },
            },
        )
        .collect()
}

/// A row's money field as its decimal string, whether served as a family
/// Money object (`{"amount": "…"}`) or a bare string (schw's `average_price`).
fn money_str<'a>(row: &'a Value, key: &str) -> Option<&'a str> {
    let v = row.get(key)?;
    v.get("amount")
        .and_then(Value::as_str)
        .or_else(|| v.as_str())
}

/// A brokerage-profile row's tax lots (etrd's `lots`, oldest first:
/// `acquired`, signed `quantity`, `cost_basis`, `market_value`, `gain`), as
/// typed lots — empty when the row carries none. A lot's gain is the
/// provider's own figure, else market value − cost basis.
fn tax_lots(row: &Value) -> Vec<crate::estimate::holdings::TaxLot> {
    let money =
        |lot: &Value, key: &str| money_str(lot, key).and_then(|s| Amount::parse_valuation(s).ok());
    row.get("lots")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .map(|lot| {
            let text = |key: &str| {
                lot.get(key)
                    .and_then(Value::as_str)
                    .filter(|s| !s.is_empty())
                    .map(str::to_string)
            };
            let cost_basis = money(lot, "cost_basis");
            let market_value = money(lot, "market_value");
            crate::estimate::holdings::TaxLot {
                acquired: text("acquired"),
                quantity: text("quantity"),
                cost_basis,
                market_value,
                unrealized: money(lot, "gain").or_else(|| Some(market_value? - cost_basis?)),
            }
        })
        .collect()
}

/// Whether a snapshot's per-symbol feed says it was page-capped
/// (`truncated: true`), so the holdings view can name the gap.
pub fn per_symbol_capped(snap: &Value) -> bool {
    snap.pointer("/sources/position-list~1v1/truncated")
        .and_then(Value::as_bool)
        == Some(true)
}

/// A debt's interest treatment: a rental-property mortgage when an open entity
/// linked to `provider` names a rental property ([`Entity::property_key`]),
/// else the registry's ([`PositionSource::interest_treatment`]), else none.
pub fn treatment_for(entities: &[Entity], provider: &str) -> Option<InterestTreatment> {
    let rental = entities.iter().any(|e| {
        e.linked_cli() == Some(provider)
            && e.property_key().is_some()
            && e.lifecycle() != crate::store::EntityStatus::Closed
    });
    if rental {
        return Some(InterestTreatment::RentalMortgage);
    }
    source_for(provider).and_then(|s| s.interest_treatment)
}

/// Why a debt reads as non-deductible when the registry leaves its
/// treatment to the household (a mortgage servicer's) and no open entity
/// linked to `provider` names a rental property: the sentence the debt row
/// carries as `interest_treatment_note` and [`DebtPosition::treatment_note`]
/// passes on. A rental's mortgage needs the key ([`Entity::property`]); the
/// predecessor's registry assumed it for one servicer, and a household that
/// relied on that sees this until the entity has it. `None` for a provider
/// whose registry row names a treatment, or that is not a debt source.
fn unkeyed_mortgage(entities: &[Entity], provider: &str) -> Option<String> {
    let source = source_for(provider)?;
    if source.kind != PositionKind::Debt || source.interest_treatment.is_some() {
        return None;
    }
    let entity = entities.iter().find(|e| {
        e.linked_cli() == Some(provider) && e.lifecycle() != crate::store::EntityStatus::Closed
    });
    let whose = match entity {
        Some(e) => format!("the entity `{}`'s", e.id),
        None => "its entity's".to_string(),
    };
    Some(format!(
        "the loan of {provider} reads as non-deductible, a residence's mortgage: if it is a \
         rental property's, set {whose} `property` to that property's key"
    ))
}

/// The captured debts as typed [`DebtPosition`]s for the optimizer. This is the
/// one place the debt display shape (APR string, balance figures) is read for the
/// optimizer, so a reshape of `debt_view` is caught here — not silently as an empty
/// `tax optimize`. The APR is parsed from the provider's percent string once, and
/// the tax treatment is [`treatment_for`]'s (a debt with none falls back to
/// non-deductible).
pub fn debts(store: &Store, year: Option<u16>) -> Result<Vec<DebtPosition>, CliError> {
    let snapshot = read_positions(store, year)?;
    let Some(providers) = snapshot.get("providers").and_then(Value::as_array) else {
        return Ok(Vec::new());
    };
    let mut out = Vec::new();
    for row in providers {
        if row.get("kind").and_then(Value::as_str) != Some(PositionKind::Debt.as_str()) {
            continue;
        }
        let provider = row
            .get("provider")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string();
        let treatment = row
            .get("interest_treatment")
            .and_then(Value::as_str)
            .and_then(InterestTreatment::parse)
            .unwrap_or(InterestTreatment::NonDeductible);
        let apr = row
            .get("interest_rate")
            .and_then(Value::as_str)
            .and_then(|s| Rate::from_percent_str(s).ok());
        let money = |k: &str| {
            row.get(k)
                .and_then(|v| v.get("amount"))
                .and_then(Value::as_str)
                .and_then(|s| Amount::parse(s).ok())
        };
        out.push(DebtPosition {
            treatment_note: row
                .get("interest_treatment_note")
                .and_then(Value::as_str)
                .map(str::to_string),
            provider,
            treatment,
            apr,
            apr_partial: row
                .get("interest_rate_partial")
                .and_then(Value::as_bool)
                .unwrap_or(false),
            principal_balance: money("principal_balance"),
            payoff_amount: money("payoff_amount"),
        });
    }
    Ok(out)
}

/// The captured loan figures of a debt snapshot's `loan-summary/v1`, typed for
/// the amortization check (`tax amortize check`). `None` for a snapshot that is
/// not a debt or carries no summary. Each servicer fills its own subset of the
/// shared shape — PennyMac's mortgage publishes the P&I, original terms and
/// year-to-date interest/principal; a student-loan summary publishes none of
/// them — so every field is optional and the check names what is missing.
pub fn captured_loan(snap: &Value) -> Option<crate::estimate::amortization::CapturedLoan> {
    if snap.get("kind").and_then(Value::as_str) != Some(PositionKind::Debt.as_str()) {
        return None;
    }
    let s = snap.get("sources")?.get("loan-summary/v1")?;
    Some(loan_summary(
        snap.get("provider")?.as_str()?,
        snap.get("as_of").and_then(Value::as_str),
        s,
    ))
}

/// One `loan-summary/v1` DTO typed, wherever it was captured — a debt
/// position snapshot ([`captured_loan`]) or the rental capture of the
/// mortgage servicer (`crate::rental`, read by the rental projection).
/// `as_of` is the capture's date.
pub fn loan_summary(
    provider: &str,
    as_of: Option<&str>,
    s: &Value,
) -> crate::estimate::amortization::CapturedLoan {
    use crate::estimate::amortization::{CapturedLoan, Ymd};
    let money = |k: &str| {
        s.pointer(&format!("/{k}/amount"))
            .and_then(Value::as_str)
            .and_then(|a| Amount::parse(a).ok())
    };
    let date = |v: Option<&Value>| v.and_then(Value::as_str).and_then(|d| Ymd::parse(d).ok());
    let count = |k: &str| s.get(k).and_then(Value::as_u64).map(|n| n as u32);
    CapturedLoan {
        provider: provider.to_string(),
        as_of: as_of.and_then(|d| Ymd::parse(d).ok()),
        principal_balance: money("principal_balance"),
        rate: s
            .get("interest_rate")
            .and_then(Value::as_str)
            .and_then(|r| Rate::from_percent_str(r).ok()),
        payment: money("monthly_principal_interest"),
        next_due: date(s.get("due_date").or_else(|| s.get("next_payment_due_date"))),
        original_amount: money("original_amount"),
        term_months: count("term_months"),
        maturity: date(s.get("maturity_date")),
        ytd_interest_paid: money("ytd_interest_paid"),
        ytd_principal_paid: money("ytd_principal_paid"),
        delinquent_payments: count("delinquent_payments"),
    }
}

/// The per-loan balances and rates of a debt snapshot's `loan-list/v1` (the
/// student-loan book), for the 1098-E accrual estimate. A loan missing either
/// figure is left out and counted in the second value, so the caller can say
/// the estimate is partial.
pub fn student_loans(snap: &Value) -> (Vec<crate::estimate::amortization::StudentLoan>, usize) {
    use crate::estimate::amortization::StudentLoan;
    let Some(items) = snap
        .pointer("/sources/loan-list~1v1/items")
        .and_then(Value::as_array)
    else {
        return (Vec::new(), 0);
    };
    let mut loans = Vec::new();
    let mut skipped = 0;
    for item in items {
        let balance = item
            .pointer("/principal_balance/amount")
            .and_then(Value::as_str)
            .and_then(|a| Amount::parse(a).ok());
        let rate = item
            .get("interest_rate")
            .and_then(Value::as_str)
            .and_then(|r| Rate::from_percent_str(r).ok());
        match (balance, rate) {
            (Some(balance), Some(rate)) if !balance.is_negative() => {
                loans.push(StudentLoan { balance, rate })
            }
            _ => skipped += 1,
        }
    }
    (loans, skipped)
}

/// The Form 1098 checks over a set of snapshots (`tax amortize check` and
/// the doctor's `1098-check` row read the same verdicts). A debt snapshot
/// with a `loan-list/v1` book is a student-loan book and gets the year's
/// accrual estimate; any other debt snapshot with a `loan-summary/v1` gets
/// the mortgage check. A book whose `as_of` is not a date is skipped. Pure.
pub fn loan_checks(
    snaps: &[Value],
    tolerance: Amount,
) -> (
    Vec<crate::estimate::amortization::MortgageCheck>,
    Vec<crate::estimate::amortization::StudentLoanEstimate>,
) {
    use crate::estimate::amortization::{
        check_mortgage, student_loan_accrual, StudentLoanEstimate, Ymd,
    };
    let mut mortgages = Vec::new();
    let mut student = Vec::new();
    for snap in snaps {
        if snap.get("kind").and_then(Value::as_str) != Some(PositionKind::Debt.as_str()) {
            continue;
        }
        if snap.pointer("/sources/loan-list~1v1").is_some() {
            let Some(as_of) = snap
                .get("as_of")
                .and_then(Value::as_str)
                .and_then(|d| Ymd::parse(d).ok())
            else {
                continue;
            };
            let (loans, skipped) = student_loans(snap);
            student.push(StudentLoanEstimate {
                provider: snap["provider"].as_str().unwrap_or_default().to_string(),
                as_of,
                loans: loans.len(),
                skipped,
                accrual: student_loan_accrual(&loans, as_of.year),
            });
        } else if let Some(c) = captured_loan(snap) {
            mortgages.push(check_mortgage(&c, tolerance));
        }
    }
    (mortgages, student)
}

/// Project one stored snapshot into the per-provider display row `tax positions`
/// emits: identity + the figures a human reads off, plus the accrued-interest
/// paydown call-out for a debt.
fn provider_view(snap: &Value) -> Option<Value> {
    let provider = snap.get("provider").and_then(Value::as_str)?;
    let kind = snap.get("kind").and_then(Value::as_str).unwrap_or("");
    let as_of = snap.get("as_of").and_then(Value::as_str).unwrap_or("");
    let sources = snap.get("sources");
    let mut row = json!({ "provider": provider, "kind": kind, "as_of": as_of });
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
struct BlendedRate {
    blended: Rate,
    low: Rate,
    high: Rate,
    /// True when any loan was EXCLUDED from the weighting — a positive
    /// balance without a parseable rate, or a rated loan without a usable
    /// balance. The blend then describes only the fully-specified slice and
    /// every surface must say so.
    partial: bool,
}

fn blended_loan_rate(sources: Option<&Value>) -> Option<BlendedRate> {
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
            .and_then(|a| Amount::parse(a).ok())
            .filter(|b| b.is_positive());
        let rate = item
            .get("interest_rate")
            .and_then(Value::as_str)
            .and_then(|r| Rate::from_percent_str(r).ok());
        match (rate, balance) {
            (Some(rate), Some(balance)) => {
                weighted += rate.millionths() as i128 * balance.cents() as i128;
                rated_cents += balance.cents() as i128;
                low = Some(low.map_or(rate, |l: Rate| if rate < l { rate } else { l }));
                high = Some(high.map_or(rate, |h: Rate| if rate > h { rate } else { h }));
            }
            (None, Some(balance)) => unrated_cents += balance.cents() as i128,
            // A rated loan with no usable balance is excluded from the
            // weighting too — the blend is partial in that direction as well.
            (Some(_), None) => unrated_cents += 1,
            (None, None) => {}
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
fn debt_view(sources: Option<&Value>) -> Value {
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
fn holdings_figures(sources: Option<&Value>, m: &mut Map<String, Value>) {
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
struct AccountFigures {
    /// Per-account rows in the shared `{ type?, total: equity, cash? }`
    /// shape a `net-worth/v1` provider's accounts take.
    rows: Vec<Value>,
    /// Σ cash across the accounts that state it — the idle-brokerage-cash
    /// figure the money optimizer wants to see.
    cash: Option<Amount>,
    /// Σ equity — `Some` only when EVERY account row carries `equity`: a
    /// partial sum would understate the total while looking complete.
    assets: Option<Amount>,
}

/// Whether a brokerage account-list row is a § 529 account: the family's
/// 529 registration on a row not flagged retirement. Such an account's
/// balance is education savings — in the money picture, never retirement
/// money and never spendable cash (its brokerage source is `NoCash`).
fn is_education_account(item: &Value) -> bool {
    item.get("registration").and_then(Value::as_str) == Some(crate::stamps::EDUCATION_529)
        && item.get("is_retirement").and_then(Value::as_bool) != Some(true)
}

fn account_figures(sources: Option<&Value>) -> Option<AccountFigures> {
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
fn insert_account_headline(figs: &AccountFigures, m: &mut Map<String, Value>) {
    if let Some(cash) = figs.cash {
        m.entry("cash").or_insert_with(|| json!(cash.money()));
    }
    if let Some(assets) = figs.assets {
        m.entry("assets").or_insert_with(|| json!(assets.money()));
    }
}

fn asset_view(sources: Option<&Value>) -> Value {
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
    priced: BTreeSet<String>,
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
fn key_figures(snap: &Value) -> Value {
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
fn is_positive_money(node: Option<&Value>) -> bool {
    node.and_then(|n| n.get("amount"))
        .and_then(Value::as_str)
        .and_then(|s| Amount::parse(s).ok())
        .map(Amount::is_positive)
        .unwrap_or(false)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::drive::Backend;

    fn store_at(dir: &std::path::Path) -> Store {
        Store::new(Backend::Mount(dir.to_path_buf()))
    }

    fn summary(principal: &str, accrued: &str, payoff: &str) -> Value {
        json!({
            "schema": "loan-summary/v1",
            "account": "****1234",
            "as_of": "2026-08-17",
            "loan_count": 4,
            "principal_balance": { "amount": principal, "currency": "USD" },
            "accrued_interest": { "amount": accrued, "currency": "USD" },
            "payoff_amount": { "amount": payoff, "currency": "USD" },
            "interest_rate": "5.375%",
            "repayment_plan": "SAVE",
            "next_payment_amount": { "amount": "0.00", "currency": "USD" },
            "next_payment_due_date": "2026-09-15"
        })
    }

    fn loan_list() -> Value {
        json!({
            "schema": "loan-list/v1",
            "items": [
                { "id": "01", "principal_balance": { "amount": "15500.00", "currency": "USD" },
                  "accrued_interest": { "amount": "206.27", "currency": "USD" } }
            ]
        })
    }

    #[test]
    fn every_per_symbol_source_declares_its_cost_keys() {
        for s in POSITION_SOURCES {
            let per_symbol = s.commands.iter().any(|c| c.schema == "position-list/v1");
            assert_eq!(
                s.cost.is_some(),
                per_symbol,
                "{}: cost keys are declared exactly for per-symbol feeds",
                s.source_cli
            );
        }
        // The average-price feeds that serve options say how they mark them.
        for cli in ["schw", "alp"] {
            let keys = source_for(cli).and_then(|s| s.cost).unwrap();
            assert!(
                matches!(keys.options, OptionMarker::Field { .. }),
                "{cli} marks its option rows"
            );
        }
    }

    #[test]
    fn nelnet_is_registered_as_a_debt_source_with_both_commands() {
        let s = source_for("nlnt").expect("nlnt is in the registry");
        assert_eq!(s.kind, PositionKind::Debt);
        assert_eq!(s.commands.len(), 2);
        assert_eq!(s.commands[0].args, ["summary", "--json"]);
        assert_eq!(s.commands[0].schema, "loan-summary/v1");
        // `loans` is a subcommand group — the data command is `loans list`.
        assert_eq!(s.commands[1].args, ["loans", "list", "--json"]);
        assert_eq!(s.commands[1].schema, "loan-list/v1");
        // A provider with no position is simply not a source.
        assert!(source_for("some-other-cli").is_none());
    }

    /// A PennyMac `loan-summary/v1` — same schema, mortgage shape: principal +
    /// rate + escrow, but none of a student loan's accrued/payoff figures.
    fn mortgage_summary(principal: &str) -> Value {
        json!({
            "schema": "loan-summary/v1",
            "loan_number": "****5678",
            "amount_due": { "amount": "1800.00", "currency": "USD" },
            "principal_balance": { "amount": principal, "currency": "USD" },
            "escrow_balance": { "amount": "2400.00", "currency": "USD" },
            "interest_rate": "6.125%",
            "monthly_principal_interest": { "amount": "1500.00", "currency": "USD" },
            "maturity_date": "2054-01-01"
        })
    }

    #[test]
    fn captured_loan_types_the_mortgage_summary_for_the_amortization_check() {
        use crate::estimate::amortization::Ymd;
        let mut summary = mortgage_summary("287500.00");
        let m = summary.as_object_mut().unwrap();
        m.insert("due_date".into(), json!("2026-09-01"));
        m.insert(
            "original_amount".into(),
            json!({"amount": "300000.00", "currency": "USD"}),
        );
        m.insert("term_months".into(), json!(360));
        m.insert(
            "ytd_interest_paid".into(),
            json!({"amount": "11000.00", "currency": "USD"}),
        );
        m.insert(
            "ytd_principal_paid".into(),
            json!({"amount": "2000.00", "currency": "USD"}),
        );
        m.insert("delinquent_payments".into(), json!(0));
        let snap = assemble(
            "pmac",
            "2026-08-18",
            PositionKind::Debt,
            &[("loan-summary/v1", summary)],
        );
        let c = captured_loan(&snap).unwrap();
        assert_eq!(c.provider, "pmac");
        assert_eq!(c.as_of, Ymd::parse("2026-08-18").ok());
        assert_eq!(c.principal_balance, Amount::parse("287500.00").ok());
        assert_eq!(c.rate, Rate::from_percent_str("6.125%").ok());
        assert_eq!(c.payment, Amount::parse("1500.00").ok());
        assert_eq!(c.next_due, Ymd::parse("2026-09-01").ok());
        assert_eq!(c.maturity, Ymd::parse("2054-01-01").ok());
        assert_eq!(c.term_months, Some(360));
        assert_eq!(c.ytd_interest_paid, Amount::parse("11000.00").ok());
        assert_eq!(c.ytd_principal_paid, Amount::parse("2000.00").ok());
        assert_eq!(c.delinquent_payments, Some(0));

        // An asset snapshot is not a loan.
        let asset = assemble("m1f", "2026-08-18", PositionKind::Asset, &[]);
        assert!(captured_loan(&asset).is_none());
    }

    #[test]
    fn student_loans_read_the_loan_list_and_count_what_they_skip() {
        // The shared fixture's loan carries no rate, so it is skipped too.
        let mut list = loan_list();
        let items = list["items"].as_array_mut().unwrap();
        items.push(json!({ "id": "02", "interest_rate": "4.500%",
            "principal_balance": { "amount": "8000.00", "currency": "USD" } }));
        items.push(json!({ "id": "03", "interest_rate": "5.000%" }));
        let snap = assemble(
            "nlnt",
            "2026-08-18",
            PositionKind::Debt,
            &[("loan-list/v1", list)],
        );
        let (loans, skipped) = student_loans(&snap);
        assert_eq!(skipped, 2);
        assert_eq!(loans.len(), 1);
        assert_eq!(loans[0].balance, Amount::parse("8000.00").unwrap());
        assert_eq!(loans[0].rate, Rate::from_percent_str("4.5%").unwrap());
    }

    #[test]
    fn loan_checks_route_student_books_and_mortgages() {
        let money = |a: &str| json!({ "amount": a, "currency": "USD" });
        let book = assemble(
            "nlnt",
            "2026-08-18",
            PositionKind::Debt,
            &[
                ("loan-summary/v1", summary("13650.00", "0.00", "13650.00")),
                (
                    "loan-list/v1",
                    json!({ "schema": "loan-list/v1", "items": [
                        { "id": "01", "interest_rate": "5.000%", "principal_balance": money("10000.00") },
                        { "id": "02", "interest_rate": "4.000%", "principal_balance": money("3650.00") },
                        { "id": "03", "principal_balance": money("50.00") },
                    ]}),
                ),
            ],
        );
        let mortgage = assemble(
            "pmac",
            "2026-08-18",
            PositionKind::Debt,
            &[("loan-summary/v1", mortgage_summary("287500.00"))],
        );
        let mut undated = book.clone();
        undated["as_of"] = json!("someday");
        let asset = assemble("m1f", "2026-08-18", PositionKind::Asset, &[]);
        let (m, s) = loan_checks(&[book, mortgage, undated, asset], Amount::from_cents(500));
        assert_eq!(s.len(), 1);
        assert_eq!(s[0].provider, "nlnt");
        assert_eq!(s[0].year(), 2026);
        assert_eq!((s[0].loans, s[0].skipped), (2, 1));
        assert_eq!(s[0].accrual, Amount::parse("646.05").unwrap());
        assert_eq!(m.len(), 1);
        assert_eq!(m[0].provider, "pmac");
        // The fixture summary carries no YTD figures: named, not guessed.
        assert!(m[0].missing.contains(&"ytd_interest_paid"));
    }

    #[test]
    fn pennymac_is_registered_as_a_debt_source_and_surfaces_its_principal() {
        let s = source_for("pmac").expect("pmac is in the registry");
        assert_eq!(s.kind, PositionKind::Debt);
        assert_eq!(s.commands.len(), 1);
        assert_eq!(s.commands[0].args, ["summary", "--json"]);
        assert_eq!(s.commands[0].schema, "loan-summary/v1");

        // PennyMac's loan-summary/v1 carries principal_balance but not the
        // accrued/payoff a student loan has — key_figures surfaces what's present
        // and omits what isn't, rather than erroring or inventing zeros.
        let snap = assemble(
            "pmac",
            "2026-08-18",
            PositionKind::Debt,
            &[("loan-summary/v1", mortgage_summary("287500.00"))],
        );
        let figs = key_figures(&snap);
        assert_eq!(figs["principal_balance"]["amount"], "287500.00");
        assert!(figs.get("accrued_interest").is_none());
        assert!(figs.get("payoff_amount").is_none());

        // The read projection must surface the mortgage's OWN figures (escrow,
        // monthly P&I, amount due, maturity, rate) — not just the fields a
        // student loan happens to share — or the row lands on disk and vanishes
        // on the way out.
        let view = debt_view(snap.get("sources"));
        assert_eq!(view["principal_balance"]["amount"], "287500.00");
        assert_eq!(view["escrow_balance"]["amount"], "2400.00");
        assert_eq!(view["monthly_principal_interest"]["amount"], "1500.00");
        assert_eq!(view["amount_due"]["amount"], "1800.00");
        assert_eq!(view["maturity_date"], "2054-01-01");
        assert_eq!(view["interest_rate"], "6.125%");
        // A mortgage has no separately-accruing unpaid-interest balance to target.
        assert_eq!(view["paydown_candidate"], false);
    }

    /// An M1 `net-worth/v1` where gross `assets` (held) exceeds net `total` (net
    /// worth) — the case that only makes sense once the provider carries internal
    /// borrowing (M1 Borrow/margin), and the one that proves the held-vs-net basis
    /// is kept distinct. Per-account balances sum to the gross held figure.
    fn net_worth(assets: &str, net: &str) -> Value {
        json!({
            "schema": "net-worth/v1",
            "total": { "amount": net, "currency": "USD" },
            "assets": { "amount": assets, "currency": "USD" },
            "asset_ratio": "0.83",
            "accounts": [
                { "type": "Invest", "total": { "amount": "80000.00", "currency": "USD" } },
                { "type": "Earn", "total": { "amount": "40000.00", "currency": "USD" } }
            ]
        })
    }

    #[test]
    fn m1_is_registered_as_an_asset_source_and_surfaces_held_balance_vs_net_worth() {
        let s = source_for("m1f").expect("m1f is in the registry");
        assert_eq!(s.kind, PositionKind::Asset);
        assert_eq!(s.commands.len(), 3);
        assert_eq!(s.commands[0].args, ["net-worth", "--json"]);
        assert_eq!(s.commands[0].schema, "net-worth/v1");
        assert_eq!(s.commands[1].args, ["positions", "list", "--json"]);
        assert_eq!(s.commands[1].schema, "position-list/v1");
        // The account list values each account (its IRAs among them); an
        // m1f without it keeps the core feeds.
        assert_eq!(s.commands[2].args, ["accounts", "list", "--json"]);
        assert_eq!(s.commands[2].schema, crate::accounts::ACCOUNT_LIST_SCHEMA);
        assert!(!s.commands[2].required);

        let snap = assemble(
            "m1f",
            "2026-08-19",
            PositionKind::Asset,
            &[("net-worth/v1", net_worth("120000.00", "100000.00"))],
        );
        // The read keeps the held balance (`assets`) and net worth separate, so
        // the asset column and the debt column stay on the same (gross) basis.
        let view = asset_view(snap.get("sources"));
        assert_eq!(view["assets"]["amount"], "120000.00");
        assert_eq!(view["net_worth"]["amount"], "100000.00");
        assert_eq!(view["accounts"][0]["type"], "Invest");
        // The pull-row headline is the held balance, not net worth or a debt triple.
        let figs = key_figures(&snap);
        assert_eq!(figs["assets"]["amount"], "120000.00");
        assert!(figs.get("net_worth").is_none());
        assert!(figs.get("principal_balance").is_none());

        // provider_view dispatches on kind: an asset row carries both figures.
        let row = provider_view(&snap).expect("asset snapshot projects to a row");
        assert_eq!(row["kind"], "asset");
        assert_eq!(row["assets"]["amount"], "120000.00");
        assert_eq!(row["net_worth"]["amount"], "100000.00");
    }

    /// m1-cli 0.2.0's net worth lists the Invest line one row per account:
    /// the Accounts view shows each with its name, and the designation rows
    /// carry the account id as the number the owner can name.
    #[test]
    fn m1fs_accounts_by_account_carry_their_names_and_ids() {
        let snap: Value = serde_json::from_str(include_str!(
            "../tests/fixtures/positions/m1f-ira-snapshot-by-account.json"
        ))
        .unwrap();
        let view = asset_view(snap.get("sources"));
        assert_eq!(view["accounts"][0]["name"], "Sample Rollover");
        assert_eq!(view["accounts"][0]["type"], "ira_traditional");
        assert!(view["accounts"][4].get("name").is_none(), "Earn has none");
        let rows = account_rows(&snap).unwrap();
        assert_eq!(rows[0]["account_number"], "acct-1111");
        assert_eq!(rows[0]["name"], "Sample Rollover");
        assert!(rows[3].get("account_number").is_none(), "the remainder row");
    }

    /// m1-cli's remainder row bounds the accounts its net worth did not
    /// price — listed without a total, or not listed — and no other.
    #[test]
    fn m1fs_unpriced_bound_is_its_remainder_row() {
        let snap: Value = serde_json::from_str(include_str!(
            "../tests/fixtures/positions/m1f-ira-snapshot-unpriced.json"
        ))
        .unwrap();
        let b = unpriced_bound(&snap).expect("m1f declares a bound");
        let cent = Some(Amount::from_cents(1));
        assert_eq!(b.remainder, Amount::from_cents(1));
        assert_eq!(b.proof_of_empty(None, Some("acct-4444")), cent);
        assert_eq!(b.proof_of_empty(None, Some(" acct-5555 ")), cent);
        assert_eq!(
            b.proof_of_empty(None, Some("acct-9999")),
            cent,
            "an account not listed"
        );
        assert_eq!(
            b.proof_of_empty(None, Some("acct-1111")),
            None,
            "a priced account"
        );
        assert_eq!(b.proof_of_empty(None, None), None, "an account with no id");
        // A balance its own feed reads needs no proof.
        assert_eq!(
            b.proof_of_empty(Some(Amount::ZERO), Some("acct-4444")),
            None
        );
        // Only the provider that declares one has a bound.
        let mut other = snap.clone();
        other["provider"] = json!("rhd");
        assert_eq!(unpriced_bound(&other), None);
        // Two remainder rows, or one with no readable total, bound nothing.
        let mut two = snap.clone();
        let rest = two["sources"]["net-worth/v1"]["accounts"][4].clone();
        two["sources"]["net-worth/v1"]["accounts"]
            .as_array_mut()
            .unwrap()
            .push(rest);
        assert_eq!(m1f_unpriced_bound(&two), None);
        let mut unreadable = snap;
        unreadable["sources"]["net-worth/v1"]["accounts"][4]["total"]["amount"] = json!("n/a");
        assert_eq!(m1f_unpriced_bound(&unreadable), None);
    }

    #[test]
    fn assemble_stores_provider_dtos_verbatim_under_their_schema() {
        let snap = assemble(
            "nlnt",
            "2026-08-18",
            PositionKind::Debt,
            &[
                ("loan-summary/v1", summary("31000.00", "412.55", "31412.55")),
                ("loan-list/v1", loan_list()),
            ],
        );
        assert_eq!(snap["schema"], POSITION_SCHEMA);
        assert_eq!(snap["provider"], "nlnt");
        assert_eq!(snap["as_of"], "2026-08-18");
        assert_eq!(snap["kind"], "debt");
        // DTOs live verbatim under their own schema key.
        assert_eq!(
            snap["sources"]["loan-summary/v1"]["principal_balance"]["amount"],
            "31000.00"
        );
        assert_eq!(snap["sources"]["loan-list/v1"]["items"][0]["id"], "01");
    }

    #[test]
    fn debt_view_surfaces_figures_and_flags_accrued_interest() {
        let snap = assemble(
            "nlnt",
            "2026-08-18",
            PositionKind::Debt,
            &[("loan-summary/v1", summary("31000.00", "412.55", "31412.55"))],
        );
        let row = provider_view(&snap).unwrap();
        assert_eq!(row["kind"], "debt");
        assert_eq!(row["as_of"], "2026-08-18");
        assert_eq!(row["loan_count"], 4);
        assert_eq!(row["principal_balance"]["amount"], "31000.00");
        assert_eq!(row["accrued_interest"]["amount"], "412.55");
        assert_eq!(row["payoff_amount"]["amount"], "31412.55");
        assert_eq!(row["interest_rate"], "5.375%");
        assert_eq!(row["repayment_plan"], "SAVE");
        assert_eq!(row["next_payment"]["amount"]["amount"], "0.00");
        assert_eq!(row["next_payment"]["due_date"], "2026-09-15");
        // Positive accrued interest → a paydown candidate.
        assert_eq!(row["paydown_candidate"], true);
    }

    #[test]
    fn zero_accrued_interest_is_not_a_paydown_candidate() {
        let snap = assemble(
            "nlnt",
            "2026-08-18",
            PositionKind::Debt,
            &[("loan-summary/v1", summary("31000.00", "0.00", "31000.00"))],
        );
        let row = provider_view(&snap).unwrap();
        assert_eq!(row["paydown_candidate"], false);
    }

    #[test]
    fn schw_and_alp_register_as_per_symbol_asset_sources() {
        for cli in ["schw", "alp"] {
            let src = source_for(cli).unwrap_or_else(|| panic!("{cli} registered"));
            assert!(matches!(src.kind, PositionKind::Asset));
            assert!(src.commands.iter().any(|c| c.schema == "position-list/v1"));
        }
        // schw ALSO captures the account list — the cash/equity feed.
        let schw = source_for("schw").expect("registered");
        let accounts = schw
            .commands
            .iter()
            .find(|c| c.schema == "brokerage-account-list/v1")
            .expect("schw captures accounts list");
        assert_eq!(accounts.args, ["accounts", "list", "--json"]);
        // rhd carries BOTH feeds: totals for the Accounts view, symbols for
        // the holdings join.
        let rhd = source_for("rhd").expect("registered");
        let schemas: Vec<&str> = rhd.commands.iter().map(|c| c.schema).collect();
        assert!(schemas.contains(&"net-worth/v1"));
        assert!(schemas.contains(&"position-list/v1"));
    }

    #[test]
    fn every_broker_on_the_brokerage_profile_registers_the_same_feeds() {
        for b in crate::brokerage::BROKERAGES {
            let src = source_for(b.cli).unwrap_or_else(|| panic!("{} registered", b.cli));
            assert!(matches!(src.kind, PositionKind::Asset));
            let argv: Vec<&[&str]> = src.commands.iter().map(|c| c.args).collect();
            assert_eq!(
                argv,
                [
                    &["positions", "list", "--json"][..],
                    &["accounts", "list", "--json"][..]
                ],
                "{}",
                b.cli
            );
            assert_eq!(src.account.is_some(), b.account.is_some(), "{}", b.cli);
        }
        // schw types no IRA; etrd and fid type each account from its list.
        assert!(matches!(
            source_for("schw").unwrap().ira,
            crate::ira_positions::IraRule::Untyped
        ));
        assert!(matches!(
            source_for("etrd").unwrap().ira,
            crate::ira_positions::IraRule::ByAccount(_)
        ));
        assert!(matches!(
            source_for("fid").unwrap().ira,
            crate::ira_positions::IraRule::ByAccount(_)
        ));
    }

    /// A brokerage-profile capture from the CLI's own DTOs
    /// (tests/fixtures/brokerage/), as `tax pull` stores it.
    fn brokerage_snap(provider: &str, positions: &str, accounts: &str) -> Value {
        assemble(
            provider,
            "2026-09-20",
            PositionKind::Asset,
            &[
                ("position-list/v1", serde_json::from_str(positions).unwrap()),
                (
                    "brokerage-account-list/v1",
                    serde_json::from_str(accounts).unwrap(),
                ),
            ],
        )
    }

    fn etrd_snap() -> Value {
        brokerage_snap(
            "etrd",
            include_str!("../tests/fixtures/brokerage/etrd-positions.json"),
            include_str!("../tests/fixtures/brokerage/etrd-accounts.json"),
        )
    }

    fn fid_snap() -> Value {
        brokerage_snap(
            "fid",
            include_str!("../tests/fixtures/brokerage/fid-positions.json"),
            include_str!("../tests/fixtures/brokerage/fid-accounts.json"),
        )
    }

    #[test]
    fn etrd_rows_carry_their_lots_their_account_and_an_unknown_basis_as_unknown() {
        let rows = per_symbol_rows(&etrd_snap()).expect("has the feed");
        let row = |symbol: &str| rows.iter().find(|r| r.symbol == symbol).unwrap();
        let m = |s: &str| Some(Amount::parse(s).unwrap());
        // The provider's total basis, not average × quantity.
        let dummy = row("DUMMY");
        assert_eq!(dummy.cost_basis, m("2500.00"));
        assert_eq!(dummy.unrealized, m("-500.00"));
        assert_eq!(dummy.account, AccountTax::Household);
        assert_eq!(dummy.as_of, None, "etrd is read live");
        let lots: Vec<(Option<&str>, Option<Amount>)> = dummy
            .lots
            .iter()
            .map(|l| (l.acquired.as_deref(), l.unrealized))
            .collect();
        assert_eq!(
            lots,
            [
                (Some("2025-03-02"), m("-500.00")),
                (Some("2026-08-03"), m("-100.00")),
                (Some("2026-09-01"), m("100.00")),
            ]
        );
        assert_eq!(dummy.lots[1].quantity.as_deref(), Some("5"));
        assert_eq!(dummy.lots[1].cost_basis, m("600.00"));
        assert_eq!(dummy.lots[1].market_value, m("500.00"));
        // No basis at E*TRADE: no cost, no gain, no lots — never zero cost.
        let fake = row("FAKE");
        assert!(!fake.basis_known);
        assert_eq!((fake.cost_basis, fake.unrealized), (None, None));
        assert!(fake.lots.is_empty());
        assert_eq!(fake.market_value, m("300.00"));
        // The option reads its total basis under its contract identity.
        let option = rows
            .iter()
            .find(|r| r.symbol.starts_with("DUMMY 2027-01-15"))
            .expect("the call, keyed by contract");
        assert_eq!(option.cost_basis, m("250.00"));
        assert_eq!(option.unrealized, m("-130.00"));
        // The Roth IRA's row is sheltered.
        assert_eq!(row("SAMPLE").account, AccountTax::Retirement);
    }

    #[test]
    fn fid_rows_date_themselves_and_read_the_core_as_cash() {
        let rows = per_symbol_rows(&fid_snap()).expect("has the feed");
        assert!(rows
            .iter()
            .all(|r| r.as_of.as_deref() == Some("2026-09-18")));
        let at = |symbol: &str, account: AccountTax| {
            rows.iter()
                .find(|r| r.symbol == symbol && r.account == account)
                .unwrap_or_else(|| panic!("{symbol} {account:?}"))
        };
        let m = |s: &str| Some(Amount::parse(s).unwrap());
        let core = at("SPAXX", AccountTax::Household);
        assert_eq!(core.quantity, None);
        assert_eq!((core.cost_basis, core.unrealized), (m("250.00"), m("0.00")));
        let taxable = at("SAMPL", AccountTax::Household);
        assert_eq!(taxable.unrealized, m("-150.00"));
        assert!(taxable.lots.is_empty(), "fid publishes no lots");
        at("SAMPL", AccountTax::Retirement);
        // An account fid could not type is unstamped, never assumed taxable.
        at("TESTQ", AccountTax::Unstamped);
        // Each row's account tag keeps the accounts apart.
        let tags: BTreeSet<String> = fid_snap()["sources"]["position-list/v1"]["items"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(crate::stamps::brokerage_account)
            .map(|t| format!("{}:{}", t.number.unwrap(), t.kind))
            .collect();
        assert_eq!(
            tags,
            BTreeSet::from([
                "1111:individual".to_string(),
                "2222:ira_roth".to_string(),
                "4444:unknown".to_string()
            ])
        );
    }

    #[test]
    fn a_brokerage_capture_totals_its_account_equity() {
        // Σ equity over the account list, cash included, IRAs included (a
        // net-worth figure): never equity plus the holdings again.
        let view = |snap: Value| asset_view(snap.get("sources"));
        let etrd = view(etrd_snap());
        assert_eq!(etrd["assets"]["amount"], "6620.00");
        assert_eq!(etrd["cash"]["amount"], "3400.00");
        assert_eq!(etrd["holdings_value"]["amount"], "3220.00");
        let fid = view(fid_snap());
        assert_eq!(fid["assets"]["amount"], "1404.00");
        assert_eq!(fid["accounts"].as_array().unwrap().len(), 3);
        assert_eq!(holding(&fid_snap()), Holding::Held);
    }

    /// The 529 plan's capture (tests/fixtures/brokerage/fpp-*.json): its
    /// account is education savings in the Accounts view, never cash, and
    /// its holdings are education-account rows — in no taxable join.
    #[test]
    fn a_529_capture_is_education_savings() {
        let snap = brokerage_snap(
            "fpp",
            include_str!("../tests/fixtures/brokerage/fpp-positions.json"),
            include_str!("../tests/fixtures/brokerage/fpp-accounts.json"),
        );
        let src = source_for("fpp").expect("fpp is a position source");
        assert!(matches!(src.cash, crate::cash::CashRule::NoCash));
        let view = asset_view(snap.get("sources"));
        assert_eq!(view["assets"]["amount"], "23760.00");
        assert_eq!(view["accounts"][0]["type"], "529");
        assert_eq!(view["accounts"][0]["savings"], EDUCATION_SAVINGS);
        let rows = account_rows(&snap).expect("lists its account");
        assert_eq!(rows[0]["savings"], EDUCATION_SAVINGS);
        let held = per_symbol_rows(&snap).expect("has the feed");
        assert_eq!(held.len(), 1);
        assert_eq!(held[0].account, AccountTax::Education529);
        // fid's own accounts carry no such tag.
        let fid = asset_view(fid_snap().get("sources"));
        assert!(fid["accounts"]
            .as_array()
            .unwrap()
            .iter()
            .all(|a| a.get("savings").is_none()));
    }

    #[test]
    fn a_multi_loan_book_projects_the_balance_weighted_blended_rate() {
        // Two loans: $1,000 @ 2.760% and $3,000 @ 3.450%.
        let sources = serde_json::json!({
            "loan-summary/v1": { "principal_balance": { "amount": "4000.00", "currency": "USD" } },
            "loan-list/v1": { "items": [
                { "id": "AA", "interest_rate": "2.760%",
                  "principal_balance": { "amount": "1000.00", "currency": "USD" } },
                { "id": "AB", "interest_rate": "3.450%",
                  "principal_balance": { "amount": "3000.00", "currency": "USD" } }
            ]}
        });
        let v = debt_view(Some(&serde_json::json!(sources)));
        // (2.760×1000 + 3.450×3000) / 4000 = 3.2775 exactly — one formatting
        // home (amount::percent), shortest exact decimal.
        assert_eq!(v["interest_rate"], "3.2775%");
        assert_eq!(v["interest_rate_low"], "2.76%");
        assert_eq!(v["interest_rate_high"], "3.45%");
        assert!(v.get("interest_rate_partial").is_none());
        // A positive-balance loan with NO rate marks the blend partial.
        let partial = serde_json::json!({
            "loan-list/v1": { "items": [
                { "id": "AA", "interest_rate": "2.760%",
                  "principal_balance": { "amount": "1000.00", "currency": "USD" } },
                { "id": "AB",
                  "principal_balance": { "amount": "9000.00", "currency": "USD" } }
            ]}
        });
        let v = debt_view(Some(&partial));
        assert_eq!(v["interest_rate"], "2.76%");
        assert_eq!(v["interest_rate_partial"], true);
        // A summary-stated rate is authoritative — never overwritten.
        let stated = serde_json::json!({
            "loan-summary/v1": { "interest_rate": "5.375%" },
            "loan-list/v1": { "items": [
                { "id": "AA", "interest_rate": "2.760%",
                  "principal_balance": { "amount": "1000.00", "currency": "USD" } }
            ]}
        });
        let v = debt_view(Some(&stated));
        assert_eq!(v["interest_rate"], "5.375%");
        assert!(v.get("interest_rate_low").is_none());
        assert!(v.get("interest_rate_high").is_none());
    }

    /// The projection → optimizer seam: a partial blend must arrive at the
    /// machine consumer as `apr_partial`, not only at the display surfaces.
    #[test]
    fn a_partial_blend_reaches_the_optimizer_as_apr_partial() {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::new(Backend::Mount(dir.path().to_path_buf()));
        let snap = serde_json::json!({
            "schema": POSITION_SCHEMA, "provider": "nlnt", "kind": "debt",
            "as_of": "2026-08-18",
            "sources": {
                "loan-summary/v1": {
                    "principal_balance": { "amount": "10000.00", "currency": "USD" }
                },
                "loan-list/v1": { "items": [
                    { "id": "AA", "interest_rate": "2.760%",
                      "principal_balance": { "amount": "1000.00", "currency": "USD" } },
                    { "id": "AB",
                      "principal_balance": { "amount": "9000.00", "currency": "USD" } }
                ]}
            }
        });
        store
            .backend()
            .write_file(
                "positions/2026-08-18/nlnt.json",
                &serde_json::to_string(&snap).unwrap(),
            )
            .unwrap();
        let debts = debts(&store, None).expect("reads");
        assert_eq!(debts.len(), 1);
        assert_eq!(debts[0].treatment, InterestTreatment::StudentLoan);
        assert_eq!(debts[0].treatment_note, None);
        assert!(debts[0].apr.is_some());
        assert!(
            debts[0].apr_partial,
            "the partial marker must cross the seam"
        );
    }

    #[test]
    fn key_figures_and_asset_view_share_the_holdings_projection() {
        let snap = serde_json::json!({
            "schema": POSITION_SCHEMA, "provider": "alp", "kind": "asset",
            "as_of": "2026-08-31",
            "sources": { "position-list/v1": { "items": [
                { "symbol": "SAMPA", "qty": "10",
                  "market_value": { "amount": "1300.00", "currency": "USD" } }
            ]}}
        });
        let kf = key_figures(&snap);
        assert_eq!(kf["holdings_count"], 1);
        assert_eq!(kf["holdings_value"]["amount"], "1300.00");
        let av = asset_view(snap.get("sources"));
        assert_eq!(av["holdings_count"], kf["holdings_count"]);
        assert_eq!(av["holdings_value"], kf["holdings_value"]);
    }

    #[test]
    fn asset_view_surfaces_holdings_figures_and_flags_partial_values() {
        let sources = serde_json::json!({
            "position-list/v1": { "schema": "position-list/v1", "items": [
                { "symbol": "SAMPA", "qty": "10",
                  "market_value": { "amount": "1300.00", "currency": "USD" } },
                { "symbol": "SAMPC", "quantity": "5" },
                // A sub-cent provider valuation SUMS (rounded once) — it used
                // to be dropped and counted as an unvalued row.
                { "symbol": "SAMPB", "qty": "10",
                  "market_value": { "amount": "1234.5678", "currency": "USD" } }
            ]}
        });
        let v = asset_view(Some(&sources));
        assert_eq!(v["holdings_count"], 3);
        assert_eq!(v["holdings_value"]["amount"], "2534.57");
        // Partial reflects only the genuinely unvalued row.
        assert_eq!(v["holdings_value_partial"], true);
    }

    /// A Schwab snapshot with BOTH feeds: two accounts (a margin account
    /// holding the symbols + cash, and a cash-only account with no
    /// positions). `assets` is Σ equity — equity already contains the
    /// holdings and the cash — and the per-symbol `holdings_value` stays
    /// informational beside it: the invariant is that the two never stack.
    fn schw_sources(with_positions: bool) -> Value {
        let positions = if with_positions {
            json!([
                { "symbol": "XYZ", "quantity": "10",
                  "market_value": { "amount": "1250.00", "currency": "USD" } },
                { "symbol": "ABC", "quantity": "6",
                  "market_value": { "amount": "720.00", "currency": "USD" } }
            ])
        } else {
            json!([])
        };
        json!({
            "position-list/v1": { "schema": "position-list/v1", "items": positions },
            "brokerage-account-list/v1": { "schema": "brokerage-account-list/v1", "items": [
                { "id": "HASH1", "account_number": "****1111", "type": "MARGIN",
                  "equity": { "amount": "2470.00", "currency": "USD" },
                  "cash": { "amount": "500.00", "currency": "USD" } },
                { "id": "HASH2", "account_number": "****2222", "type": "CASH",
                  "equity": { "amount": "1500.00", "currency": "USD" },
                  "cash": { "amount": "1500.00", "currency": "USD" } }
            ]}
        })
    }

    #[test]
    fn schwab_assets_are_the_account_equity_and_never_stack_the_holdings() {
        let sources = schw_sources(true);
        let v = asset_view(Some(&sources));
        // Σ equity across accounts, NOT equity + holdings (4440.00 would be
        // the double count).
        assert_eq!(v["assets"]["amount"], "3970.00");
        assert_eq!(v["cash"]["amount"], "2000.00");
        assert_eq!(v["holdings_count"], 2);
        assert_eq!(v["holdings_value"]["amount"], "1970.00");
        let assets = Amount::parse(v["assets"]["amount"].as_str().unwrap()).unwrap();
        let holdings = Amount::parse(v["holdings_value"]["amount"].as_str().unwrap()).unwrap();
        let cash = Amount::parse(v["cash"]["amount"].as_str().unwrap()).unwrap();
        // The margin account's equity is exactly its holdings + its cash:
        // the holdings are INSIDE `assets`, not beside it.
        assert_eq!(assets, holdings + cash);
        // Per-account rows in the shared `{ type, total, cash }` shape.
        let rows = v["accounts"].as_array().unwrap();
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[0]["type"], "MARGIN");
        assert_eq!(rows[0]["total"]["amount"], "2470.00");
        assert_eq!(rows[0]["cash"]["amount"], "500.00");
        assert_eq!(rows[1]["total"]["amount"], "1500.00");
        // The pull row carries the same headline figures (one projection).
        let snap = json!({
            "schema": POSITION_SCHEMA, "provider": "schw", "kind": "asset",
            "as_of": "2026-09-21", "sources": sources
        });
        let kf = key_figures(&snap);
        assert_eq!(kf["assets"], v["assets"]);
        assert_eq!(kf["cash"], v["cash"]);
        assert_eq!(kf["holdings_value"], v["holdings_value"]);
        assert!(kf.get("accounts").is_none(), "the pull row is a headline");
    }

    #[test]
    fn a_cash_only_schwab_book_still_reaches_the_asset_total() {
        // No security positions at all (the scalper's flat book) — before
        // the accounts feed this provider contributed NOTHING to "Total
        // assets"; now its cash is the equity.
        let sources = schw_sources(false);
        let v = asset_view(Some(&sources));
        assert_eq!(v["holdings_count"], 0);
        assert_eq!(v["holdings_value"]["amount"], "0.00");
        assert_eq!(v["assets"]["amount"], "3970.00");
        assert_eq!(v["cash"]["amount"], "2000.00");

        // A net-worth source that states `assets` is authoritative over the
        // account sum (no provider carries both today; the rule is fixed
        // here so one never stacks on the other).
        let mut both = schw_sources(false);
        both["net-worth/v1"] = json!({ "assets": { "amount": "9999.00", "currency": "USD" } });
        let v = asset_view(Some(&both));
        assert_eq!(v["assets"]["amount"], "9999.00");

        // An account row without `equity` withholds `assets` (a partial sum
        // would understate while looking complete); cash still sums.
        let mut partial = schw_sources(false);
        partial["brokerage-account-list/v1"]["items"][1]
            .as_object_mut()
            .unwrap()
            .remove("equity");
        let v = asset_view(Some(&partial));
        assert!(v.get("assets").is_none(), "{v}");
        assert_eq!(v["cash"]["amount"], "2000.00");
        assert_eq!(v["accounts"].as_array().unwrap().len(), 2);
    }

    #[test]
    fn per_symbol_rows_types_the_family_shape_and_skips_cash() {
        let snap = serde_json::json!({
            "schema": POSITION_SCHEMA, "provider": "alp", "kind": "asset",
            "as_of": "2026-08-31",
            "sources": { "position-list/v1": { "items": [
                { "symbol": "SAMPA", "qty": "10",
                  "market_value": { "amount": "1300.00", "currency": "USD" } },
                { "symbol": "SAMPB", "qty": "10",
                  "market_value": { "amount": "1234.5678", "currency": "USD" } },
                { "symbol": "CURRENCY_USD", "qty": "1" }
            ]}}
        });
        let rows = per_symbol_rows(&snap).expect("has the feed");
        assert_eq!(rows.len(), 2, "cash is not a holding");
        assert_eq!(rows[0].provider, "alp");
        assert_eq!(rows[0].symbol, "SAMPA");
        assert_eq!(
            rows[0].market_value,
            Some(Amount::parse("1300.00").unwrap())
        );
        // A sub-cent provider valuation is rounded once, never dropped (which
        // used to mis-name the whole provider as value-less).
        assert_eq!(rows[1].symbol, "SAMPB");
        assert_eq!(
            rows[1].market_value,
            Some(Amount::parse("1234.57").unwrap())
        );
        // No cost fields in this feed: no basis, no unrealized figure.
        assert_eq!(rows[0].cost_basis, None);
        assert_eq!(rows[0].unrealized, None);
        // A net-worth-only snapshot is None — the join's "uncovered" case.
        let bare = serde_json::json!({
            "schema": POSITION_SCHEMA, "provider": "m1f", "kind": "asset",
            "sources": { "net-worth/v1": {} }
        });
        assert!(per_symbol_rows(&bare).is_none());
    }

    #[test]
    fn per_symbol_rows_read_cost_and_unrealized_per_provider_shape() {
        let snap = |provider: &str, items: Value| {
            serde_json::json!({
                "schema": POSITION_SCHEMA, "provider": provider, "kind": "asset",
                "sources": { "position-list/v1": { "items": items } }
            })
        };
        let amt = |s: &str| Some(Amount::parse(s).unwrap());
        // alp: the provider's own unrealized figure wins over the derivation.
        let alp = per_symbol_rows(&snap(
            "alp",
            serde_json::json!([{ "symbol": "AAA", "qty": "10",
                "average_entry_price": { "amount": "100.25", "currency": "USD" },
                "unrealized_pl": { "amount": "-50.93", "currency": "USD" },
                "market_value": { "amount": "951.00", "currency": "USD" } }]),
        ))
        .unwrap();
        assert_eq!(alp[0].cost_basis, amt("1002.50"));
        assert_eq!(alp[0].unrealized, amt("-50.93"));
        // alp marks options by `asset_class`: never derived from the price.
        let alp_option = per_symbol_rows(&snap(
            "alp",
            serde_json::json!([{ "symbol": "AAA261218C00050000", "qty": "1",
                "asset_class": "us_option",
                "average_entry_price": { "amount": "2.00", "currency": "USD" },
                "market_value": { "amount": "50.00", "currency": "USD" } }]),
        ))
        .unwrap();
        assert_eq!(alp_option[0].cost_basis, None);
        assert_eq!(alp_option[0].unrealized, None);
        // schw: a bare-string average price; `open_pl` is the unrealized.
        let schw = per_symbol_rows(&snap(
            "schw",
            serde_json::json!([
                { "symbol": "BBB", "asset_type": "EQUITY", "quantity": "4",
                  "average_price": "50.0000",
                  "market_value": { "amount": "160.00", "currency": "USD" },
                  "open_pl": { "amount": "-40.00", "currency": "USD" } },
                // An option: the per-share average price is never multiplied
                // by the contract count; only the provider figure is read.
                { "symbol": "BBB 261218C00050000", "asset_type": "OPTION",
                  "quantity": "1", "average_price": "2.00",
                  "market_value": { "amount": "50.00", "currency": "USD" },
                  "open_pl": { "amount": "-150.00", "currency": "USD" } },
                { "symbol": "BBB 261218P00040000", "asset_type": "OPTION",
                  "quantity": "1", "average_price": "2.00",
                  "market_value": { "amount": "50.00", "currency": "USD" } }
            ]),
        ))
        .unwrap();
        assert_eq!(schw[0].cost_basis, amt("200.00"));
        assert_eq!(schw[0].unrealized, amt("-40.00"));
        assert_eq!(schw[1].cost_basis, None);
        assert_eq!(schw[1].unrealized, amt("-150.00"));
        // Option rows key by the canonical contract identity — the key the
        // trades lifts give the same contract — so a wash check can match.
        assert_eq!(schw[0].symbol, "BBB");
        assert_eq!(schw[1].symbol, "BBB 2026-12-18 call 50.00");
        assert_eq!(alp_option[0].symbol, "AAA 2026-12-18 call 50.00");
        assert_eq!(schw[2].unrealized, None, "an option never derives");
        // rhd: basis from the average buy price, but no value, so no unrealized.
        let rhd = per_symbol_rows(&snap(
            "rhd",
            serde_json::json!([{ "symbol": "CCC", "quantity": "5.000000",
                "average_buy_price": { "amount": "20.00", "currency": "USD" } }]),
        ))
        .unwrap();
        assert_eq!(rhd[0].cost_basis, amt("100.00"));
        assert_eq!(rhd[0].unrealized, None);
        // A provider outside the table: its keys are never read with another
        // feed's meaning, so the row carries no cost figures.
        let other = per_symbol_rows(&snap(
            "wfr",
            serde_json::json!([{ "symbol": "EEE", "quantity": "3",
                "average_price": "10.00",
                "market_value": { "amount": "20.00", "currency": "USD" },
                "open_pl": { "amount": "-10.00", "currency": "USD" } }]),
        ))
        .unwrap();
        assert_eq!(other[0].cost_basis, None);
        assert_eq!(other[0].unrealized, None);
        // A valued row with a basis and no provider figure derives it.
        let derived = per_symbol_rows(&snap(
            "alp",
            serde_json::json!([{ "symbol": "DDD", "qty": "2",
                "average_entry_price": { "amount": "30.00", "currency": "USD" },
                "market_value": { "amount": "45.00", "currency": "USD" } }]),
        ))
        .unwrap();
        assert_eq!(derived[0].unrealized, amt("-15.00"));
    }

    /// rhd's open option lots (`option-position-list/v1`) join the per-symbol
    /// feed beside its equities, every figure the provider's own.
    #[test]
    fn rhd_option_lots_join_the_feed_under_their_contract_identity() {
        let options: Value = serde_json::from_str(include_str!(
            "../tests/fixtures/positions/rhd-option-positions.json"
        ))
        .unwrap();
        let equities = serde_json::json!({ "schema": "position-list/v1", "items": [
            { "symbol": "SAMPL", "quantity": "5",
              "average_buy_price": { "amount": "20.00", "currency": "USD" } }
        ]});
        let snap = assemble(
            "rhd",
            "2026-10-01",
            PositionKind::Asset,
            &[
                ("position-list/v1", equities),
                (OPTION_POSITIONS_SCHEMA, options.clone()),
            ],
        );
        let rows = per_symbol_rows(&snap).expect("both feeds");
        let amt = |s: &str| Some(Amount::parse(s).unwrap());
        assert_eq!(rows.len(), 4, "one equity + three option lots");
        assert_eq!(rows[0].symbol, "SAMPL", "the shares keep the bare ticker");

        let call = &rows[1];
        assert_eq!(call.symbol, "SAMPL 2026-11-20 call 8.00");
        assert_eq!(call.quantity.as_deref(), Some("10"));
        assert_eq!(call.cost_basis, amt("1500.00"));
        assert_eq!(call.market_value, amt("1000.00"));
        assert_eq!(call.unrealized, amt("-500.00"));
        assert_eq!(call.account, AccountTax::Unreported);

        // A short reads negative quantity, basis and value; its P/L stands.
        let short = &rows[2];
        assert_eq!(short.symbol, "TESTF 2026-12-18 put 25.00");
        assert_eq!(short.quantity.as_deref(), Some("-2"));
        assert_eq!(short.cost_basis, amt("-300.00"));
        assert_eq!(short.market_value, amt("-100.00"));
        assert_eq!(short.unrealized, amt("200.00"));

        // No strike/type: the OCC symbol keys it the same canonical way; no
        // mark means no value and no P/L — unscreened, never a $0 loss.
        let bare = &rows[3];
        assert_eq!(bare.symbol, "SAMPL 2026-10-16 put 40.00");
        assert_eq!(bare.cost_basis, amt("100.00"));
        assert_eq!(bare.market_value, None);
        assert_eq!(bare.unrealized, None);

        // Without the OCC symbol either, the row never borrows the bare
        // ticker (which would match the shares' trades).
        let mut anon = options;
        anon["items"][2]
            .as_object_mut()
            .unwrap()
            .remove("occ_symbol");
        let only = assemble(
            "rhd",
            "2026-10-01",
            PositionKind::Asset,
            &[(OPTION_POSITIONS_SCHEMA, anon.clone())],
        );
        let rows = per_symbol_rows(&only).expect("the option feed alone is a feed");
        assert_eq!(
            rows[2].symbol,
            "SAMPL option 00000000-0000-4000-8000-0000000000b3"
        );

        // Two lots with no identity at all never fold into one holding.
        let mut twins = anon.clone();
        let mut second = twins["items"][2].clone();
        for lot in [&mut twins["items"][2], &mut second] {
            lot.as_object_mut().unwrap().remove("option_id");
        }
        twins["items"].as_array_mut().unwrap().push(second);
        let snap = assemble(
            "rhd",
            "2026-10-01",
            PositionKind::Asset,
            &[(OPTION_POSITIONS_SCHEMA, twins)],
        );
        let rows = per_symbol_rows(&snap).unwrap();
        assert_eq!(rows[2].symbol, "SAMPL option #3");
        assert_eq!(rows[3].symbol, "SAMPL option #4");
    }

    /// A snapshot whose capture skipped the option feed names the gap; one
    /// without a `skipped` list names nothing.
    #[test]
    fn a_skipped_option_feed_is_typed_as_not_captured() {
        let mut snap = assemble("rhd", "2026-10-01", PositionKind::Asset, &[]);
        assert!(skipped_feeds(&snap, "rhd").is_empty());
        snap["skipped"] = serde_json::json!([
            OPTION_POSITIONS_SCHEMA,
            "other-list/v1",
            crate::accounts::ACCOUNT_LIST_SCHEMA
        ]);
        let feed = |f: &str| crate::estimate::holdings::Uncovered::FeedNotCaptured {
            provider: "rhd".into(),
            feed: f.into(),
        };
        // The account list lists no holdings, so its absence uncovers none;
        // a schema the registry does not declare is counted.
        assert_eq!(
            skipped_feeds(&snap, "rhd"),
            vec![feed("options"), feed("other-list/v1")]
        );
        snap["skipped"] = serde_json::json!([crate::accounts::ACCOUNT_LIST_SCHEMA]);
        assert!(skipped_feeds(&snap, "rhd").is_empty());
    }

    /// Only a feed that lists no holdings says so: every per-symbol feed
    /// leaves holdings unscreened when it is skipped.
    #[test]
    fn only_the_account_lists_are_declared_holdings_free() {
        let free: Vec<(&str, &str)> = POSITION_SOURCES
            .iter()
            .flat_map(|s| s.commands.iter().map(move |c| (s.source_cli, c)))
            .filter(|(_, c)| !c.holdings)
            .map(|(cli, c)| (cli, c.schema))
            .collect();
        assert_eq!(
            free,
            [
                ("m1f", crate::accounts::ACCOUNT_LIST_SCHEMA),
                ("rhd", crate::accounts::ACCOUNT_LIST_SCHEMA)
            ]
        );
    }

    /// rhd's capture runs the option-positions command beside its equity
    /// feeds — the registry row, not new control flow.
    #[test]
    fn rhd_captures_its_open_option_positions() {
        let rhd = source_for("rhd").unwrap();
        let cmd = rhd
            .commands
            .iter()
            .find(|c| c.schema == OPTION_POSITIONS_SCHEMA)
            .expect("rhd declares the option feed");
        assert_eq!(
            cmd.args,
            ["options", "positions", "--all-accounts", "--json"]
        );
        let holdings = rhd
            .commands
            .iter()
            .find(|c| c.schema == "position-list/v1")
            .expect("rhd declares its holdings");
        assert_eq!(
            holdings.args,
            ["positions", "list", "--all-accounts", "--json"]
        );
        assert!(
            rhd.account.is_some_and(|s| s.tag.is_some()),
            "rhd rows carry their account kind"
        );
    }

    #[test]
    fn per_symbol_rows_read_the_m1f_shape_and_its_retirement_flag() {
        // m1-cli `positions list --json` rows (dummy values).
        let snap = serde_json::json!({
            "schema": POSITION_SCHEMA, "provider": "m1f", "kind": "asset",
            "as_of": "2026-09-23",
            "sources": { "position-list/v1": { "items": [
                { "symbol": "VTI", "quantity": "2.5",
                  "market_value": { "amount": "300.00", "currency": "USD" },
                  "cost_basis": { "amount": "250.00", "currency": "USD" },
                  "cusip": "00000DUMMY", "account_id": "acct-000000001",
                  "registration": "INDIVIDUAL", "is_retirement": false },
                { "symbol": "VTI", "quantity": "1",
                  "market_value": { "amount": "120.00", "currency": "USD" },
                  "account_id": "acct-000000002",
                  "registration": "ROTH_IRA", "is_retirement": true }
            ]}}
        });
        let rows = per_symbol_rows(&snap).expect("has the feed");
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[0].quantity.as_deref(), Some("2.5"));
        assert_eq!(rows[0].market_value, Some(Amount::parse("300.00").unwrap()));
        assert_eq!(rows[0].account, AccountTax::Household);
        assert_eq!(rows[1].account, AccountTax::Retirement);
        // m1f publishes the total cost basis; the unrealized figure derives.
        assert_eq!(rows[0].cost_basis, Some(Amount::parse("250.00").unwrap()));
        assert_eq!(rows[0].unrealized, Some(Amount::parse("50.00").unwrap()));
        assert_eq!(rows[1].cost_basis, None);

        // m1f stamps account tax status, so a row without the stamp is named,
        // never read as taxable.
        let unstamped = serde_json::json!({
            "schema": POSITION_SCHEMA, "provider": "m1f", "kind": "asset",
            "sources": { "position-list/v1": { "items": [
                { "symbol": "VTI", "quantity": "1", "registration": "INDIVIDUAL" }
            ]}}
        });
        assert_eq!(
            per_symbol_rows(&unstamped).unwrap()[0].account,
            AccountTax::Unstamped
        );
        // A non-stamping provider's rows are Unreported: assumed taxable, not read.
        let alp = serde_json::json!({
            "schema": POSITION_SCHEMA, "provider": "alp", "kind": "asset",
            "sources": { "position-list/v1": { "truncated": true, "items": [
                { "symbol": "SPY", "qty": "1" }
            ]}}
        });
        assert_eq!(
            per_symbol_rows(&alp).unwrap()[0].account,
            AccountTax::Unreported
        );
        assert!(per_symbol_capped(&alp));
        assert!(!per_symbol_capped(&unstamped));
    }

    #[test]
    fn key_figures_are_the_paydown_triple() {
        let snap = assemble(
            "nlnt",
            "2026-08-18",
            PositionKind::Debt,
            &[("loan-summary/v1", summary("31000.00", "412.55", "31412.55"))],
        );
        let figs = key_figures(&snap);
        assert_eq!(figs["principal_balance"]["amount"], "31000.00");
        assert_eq!(figs["accrued_interest"]["amount"], "412.55");
        assert_eq!(figs["payoff_amount"]["amount"], "31412.55");
    }

    #[test]
    fn paths_are_date_dir_then_provider() {
        assert_eq!(dir("2026-08-18"), "positions/2026-08-18");
        assert_eq!(rel("2026-08-18", "nlnt"), "positions/2026-08-18/nlnt.json");
    }

    #[test]
    fn read_picks_the_latest_snapshot_per_provider() {
        let tmp = tempfile::tempdir().unwrap();
        let store = store_at(tmp.path());
        // Written out of order: the older date must not win.
        let older = assemble(
            "nlnt",
            "2026-06-01",
            PositionKind::Debt,
            &[("loan-summary/v1", summary("32000.00", "300.00", "32300.00"))],
        );
        let newer = assemble(
            "nlnt",
            "2026-08-18",
            PositionKind::Debt,
            &[("loan-summary/v1", summary("31000.00", "412.55", "31412.55"))],
        );
        write(&store, &rel("2026-06-01", "nlnt"), &older).unwrap();
        write(&store, &rel("2026-08-18", "nlnt"), &newer).unwrap();

        let out = read_positions(&store, None).unwrap();
        assert_eq!(out["count"], 1);
        let p = &out["providers"][0];
        assert_eq!(p["provider"], "nlnt");
        assert_eq!(p["as_of"], "2026-08-18");
        assert_eq!(p["principal_balance"]["amount"], "31000.00");

        // A year filter narrows to that year's latest reading.
        let out = read_positions(&store, Some(2026)).unwrap();
        assert_eq!(out["providers"][0]["as_of"], "2026-08-18");
        let out = read_positions(&store, Some(2025)).unwrap();
        assert_eq!(out["count"], 0);
    }

    #[test]
    fn read_of_no_snapshots_is_empty_not_an_error() {
        let tmp = tempfile::tempdir().unwrap();
        let store = store_at(tmp.path());
        let out = read_positions(&store, None).unwrap();
        assert_eq!(out["count"], 0);
        assert!(out["providers"].as_array().unwrap().is_empty());
    }

    #[test]
    fn a_non_snapshot_json_is_skipped() {
        let tmp = tempfile::tempdir().unwrap();
        let store = store_at(tmp.path());
        // Valid JSON, wrong (or no) schema — must not become a provider row.
        store
            .backend()
            .write_file(
                &rel("2026-07-01", "bogus"),
                &json!({ "provider": "bogus", "note": "hi" }).to_string(),
            )
            .unwrap();
        let good = assemble(
            "nlnt",
            "2026-08-01",
            PositionKind::Debt,
            &[("loan-summary/v1", summary("10000.00", "5.00", "10005.00"))],
        );
        write(&store, &rel("2026-08-01", "nlnt"), &good).unwrap();

        let out = read_positions(&store, None).unwrap();
        assert_eq!(out["count"], 1);
        assert_eq!(out["providers"][0]["provider"], "nlnt");
    }

    // ------------------------------------------- the emptied-account signal

    fn balance(assets: &str) -> Value {
        json!({
            "schema": "net-worth/v1",
            "assets": { "amount": assets, "currency": "USD" },
            "total": { "amount": assets, "currency": "USD" }
        })
    }

    fn book(symbols: &[&str]) -> Value {
        let items: Vec<Value> = symbols
            .iter()
            .map(|s| {
                json!({ "symbol": s, "quantity": "1",
                             "market_value": { "amount": "10.00", "currency": "USD" } })
            })
            .collect();
        json!({ "schema": "position-list/v1", "items": items })
    }

    fn asset_snap(provider: &str, as_of: &str, sources: &[(&str, Value)]) -> Value {
        assemble(provider, as_of, PositionKind::Asset, sources)
    }

    #[test]
    fn holding_reads_a_paid_off_debt_as_empty_and_a_live_one_as_held() {
        let snap = |p: &str, payoff: &str| {
            assemble(
                "nlnt",
                "2026-08-01",
                PositionKind::Debt,
                &[("loan-summary/v1", summary(p, "0.00", payoff))],
            )
        };
        assert_eq!(holding(&snap("0.00", "0.00")), Holding::Empty);
        assert_eq!(holding(&snap("0.40", "0.41")), Holding::Empty, "dust");
        assert_eq!(
            holding(&snap("0.00", "12.00")),
            Holding::Held,
            "payoff owed"
        );
        assert_eq!(holding(&snap("15000.00", "15020.00")), Holding::Held);
        // A debt snapshot with no summary states no principal.
        let bare = assemble("pmac", "2026-08-01", PositionKind::Debt, &[]);
        assert_eq!(holding(&bare), Holding::Unknown);
    }

    #[test]
    fn holding_reads_an_asset_by_its_balance_and_its_book() {
        let at = "2026-08-01";
        assert_eq!(
            holding(&asset_snap("sfi", at, &[("net-worth/v1", balance("0.00"))])),
            Holding::Empty
        );
        assert_eq!(
            holding(&asset_snap("sfi", at, &[("net-worth/v1", balance("0.99"))])),
            Holding::Empty,
            "under a dollar is dust"
        );
        assert_eq!(
            holding(&asset_snap("sfi", at, &[("net-worth/v1", balance("1.00"))])),
            Holding::Held
        );
        assert_eq!(
            holding(&asset_snap(
                "m1f",
                at,
                &[("net-worth/v1", balance("-250.00"))]
            )),
            Holding::Held,
            "a negative balance is margin owed, not an empty account"
        );
        // A zero balance with a position still held is not empty.
        assert_eq!(
            holding(&asset_snap(
                "rhd",
                at,
                &[
                    ("net-worth/v1", balance("0.00")),
                    ("position-list/v1", book(&["XYZ"]))
                ]
            )),
            Holding::Held
        );
        assert_eq!(
            holding(&asset_snap(
                "rhd",
                at,
                &[
                    ("net-worth/v1", balance("0.00")),
                    ("position-list/v1", book(&[]))
                ]
            )),
            Holding::Empty
        );
        // An empty book with no balance feed says nothing about the cash.
        assert_eq!(
            holding(&asset_snap("alp", at, &[("position-list/v1", book(&[]))])),
            Holding::Unknown
        );
    }

    #[test]
    fn the_trailing_run_stops_at_the_first_reading_that_is_not_empty() {
        use Holding::*;
        let run = trailing_empty_run(
            "sfi",
            [
                ("2026-09-30", Empty),
                ("2026-09-01", Empty),
                ("2026-08-15", Empty),
                ("2026-08-01", Held),
                ("2026-07-01", Empty),
            ],
        )
        .unwrap();
        assert_eq!(
            (run.since.as_str(), run.latest.as_str(), run.readings),
            ("2026-08-15", "2026-09-30", 3)
        );
        assert_eq!(run.span_days(), 46);
        assert!(trailing_empty_run("sfi", [("2026-09-30", Held), ("2026-09-01", Empty)]).is_none());
        assert!(
            trailing_empty_run("alp", [("2026-09-30", Unknown), ("2026-09-01", Empty)]).is_none()
        );
        let one = trailing_empty_run("sfi", [("2026-01-01", Empty)]).unwrap();
        assert_eq!(one.span_days(), 0, "one reading spans no days, however old");
    }

    #[test]
    fn emptied_runs_walk_the_store_newest_first_and_note_later_trades() {
        let tmp = tempfile::tempdir().unwrap();
        let store = store_at(tmp.path());
        let put = |date: &str, snap: Value| {
            write(
                &store,
                &rel(date, snap["provider"].as_str().unwrap()),
                &snap,
            )
            .unwrap()
        };
        // sfi: held, then emptied across two readings 45 days apart.
        put(
            "2026-07-01",
            asset_snap("sfi", "2026-07-01", &[("net-worth/v1", balance("500.00"))]),
        );
        put(
            "2026-08-01",
            asset_snap("sfi", "2026-08-01", &[("net-worth/v1", balance("0.00"))]),
        );
        put(
            "2026-09-15",
            asset_snap("sfi", "2026-09-15", &[("net-worth/v1", balance("0.00"))]),
        );
        // m1f: emptied, then funded again — no run.
        put(
            "2026-08-01",
            asset_snap("m1f", "2026-08-01", &[("net-worth/v1", balance("0.00"))]),
        );
        put(
            "2026-09-15",
            asset_snap("m1f", "2026-09-15", &[("net-worth/v1", balance("90.00"))]),
        );
        // rhd: empty across both readings, but traded after it emptied.
        put(
            "2026-08-01",
            asset_snap("rhd", "2026-08-01", &[("net-worth/v1", balance("0.00"))]),
        );
        put(
            "2026-09-15",
            asset_snap("rhd", "2026-09-15", &[("net-worth/v1", balance("0.00"))]),
        );
        // wfr: the older reading is torn, so the run is the newest one only.
        store
            .backend()
            .write_file(&rel("2026-08-01", "wfr"), "{ torn")
            .unwrap();
        put(
            "2026-09-15",
            asset_snap("wfr", "2026-09-15", &[("net-worth/v1", balance("0.00"))]),
        );

        let trades = json!({ "schema": "transaction-list/v1", "items": [
            { "id": "t2", "date": "2026-08-20", "symbol": "XYZ", "side": "sell",
              "cumulative_quantity": "1.00000000",
              "executed_notional": { "amount": "10.00", "currency": "USD" },
              "fees": { "amount": "0.00", "currency": "USD" }, "state": "filled" },
            { "id": "t1", "date": "2026-08-01", "symbol": "XYZ", "side": "buy",
              "cumulative_quantity": "1.00000000",
              "executed_notional": { "amount": "10.00", "currency": "USD" },
              "fees": { "amount": "0.00", "currency": "USD" }, "state": "filled" }
        ]});
        let capture = crate::trades::assemble(
            "rhd",
            2026,
            "2026-09-15",
            &[("transaction-list/v1", trades)],
            &[],
        );
        crate::trades::write(&store, &crate::trades::rel(2026, "rhd"), &capture).unwrap();

        let runs = emptied_runs(&store, &dated(&store, None).unwrap(), "2026-10-01").unwrap();
        assert_eq!(runs.keys().collect::<Vec<_>>(), ["rhd", "sfi", "wfr"]);
        let sfi = &runs["sfi"];
        assert_eq!(
            (sfi.since.as_str(), sfi.readings, sfi.span_days()),
            ("2026-08-01", 2, 45)
        );
        assert_eq!(sfi.trade_after, None);
        assert_eq!(runs["rhd"].trade_after.as_deref(), Some("2026-08-20"));
        assert_eq!(
            (runs["wfr"].since.as_str(), runs["wfr"].readings),
            ("2026-09-15", 1)
        );

        // A year filter reads only that year's readings.
        assert!(
            emptied_runs(&store, &dated(&store, Some(2025)).unwrap(), "2026-10-01")
                .unwrap()
                .is_empty()
        );
    }

    /// The readings are read in rounds of 1, 2, 4, 8…: a run of ten empty
    /// readings ends in the fourth round at the held one before it; a run
    /// that is empty back to the first capture ends where the dates do; a
    /// run that ends at a round's edge, and a provider that holds
    /// something, read the same as a reading at a time.
    #[test]
    fn emptied_runs_read_in_growing_rounds_match_a_reading_at_a_time() {
        let tmp = tempfile::tempdir().unwrap();
        let store = store_at(tmp.path());
        let put = |provider: &str, day: u32, held: bool| {
            let date = format!("2026-03-{day:02}");
            let amount = if held { "500.00" } else { "0.00" };
            let snap = asset_snap(provider, &date, &[("net-worth/v1", balance(amount))]);
            write(&store, &rel(&date, provider), &snap).unwrap();
        };
        // sfi: held on the 1st, then empty for ten readings.
        put("sfi", 1, true);
        (2..=11).for_each(|day| put("sfi", day, false));
        // m1f: empty in all eight readings it has.
        (1..=8).for_each(|day| put("m1f", day, false));
        // rhd: held on the 1st, then three empty: the run ends exactly where
        // the second round does.
        put("rhd", 1, true);
        (2..=4).for_each(|day| put("rhd", day, false));
        // wfr: empty once, then held in the latest reading.
        put("wfr", 1, false);
        put("wfr", 2, true);

        let runs = emptied_runs(&store, &dated(&store, None).unwrap(), "2026-03-31").unwrap();
        let got: Vec<(&str, &str, usize)> = runs
            .values()
            .map(|r| (r.provider.as_str(), r.since.as_str(), r.readings))
            .collect();
        assert_eq!(
            got,
            [
                ("m1f", "2026-03-01", 8),
                ("rhd", "2026-03-02", 3),
                ("sfi", "2026-03-02", 10),
            ]
        );
        assert_eq!(runs["sfi"].latest, "2026-03-11");
    }

    /// A snapshot that does not parse, or that is under another version of
    /// the schema, is left out with a note on every read path; an absent one
    /// and an unrelated file are not noted.
    #[test]
    fn an_unreadable_snapshot_is_noted_on_every_read_path() {
        let tmp = tempfile::tempdir().unwrap();
        let store = store_at(tmp.path());
        let put = |rel: &str, text: &str| store.backend().write_file(rel, text).unwrap();
        put("positions/2026-08-18/nlnt.json", "{ torn");
        put(
            "positions/2026-08-18/pmac.json",
            &json!({ "schema": "tax-position/v2", "provider": "pmac" }).to_string(),
        );
        put(
            "positions/2026-08-18/m1f.json",
            &json!({ "schema": "rules/v1" }).to_string(),
        );
        let wanted: Vec<(String, String)> = ["nlnt", "pmac", "m1f", "sfi"]
            .iter()
            .map(|p| ("2026-08-18".to_string(), p.to_string()))
            .collect();
        let expect = |store: &Store| {
            let notes = store.take_notes();
            assert_eq!(notes.len(), 2, "{notes:?}");
            assert!(notes[0].starts_with("positions/2026-08-18/nlnt.json is not a readable"));
            assert!(notes[1].contains("is a tax-position/v2 snapshot"));
        };

        assert!(read_snapshots(&store, &wanted)
            .unwrap()
            .iter()
            .all(Option::is_none));
        expect(&store);
        for (date, p) in &wanted {
            assert!(read_snapshot(&store, date, p).unwrap().is_none());
        }
        expect(&store);
        let ahead = ReadAhead::read(&store, &wanted).unwrap();
        for (date, p) in &wanted {
            assert!(ahead.snapshot(&store, date, p).unwrap().is_none());
        }
        expect(&store);
        assert_eq!(read_positions(&store, None).unwrap()["count"], 0);
        expect(&store);
    }

    /// A mortgage is a rental's only when the household says so: its
    /// servicer's entity names a rental property. Otherwise it reads as
    /// non-deductible, the registry naming nothing for a servicer.
    #[test]
    fn a_mortgage_is_a_rental_s_when_its_entity_names_the_property() {
        let tmp = tempfile::tempdir().unwrap();
        let store = store_at(tmp.path());
        let snap = assemble(
            "pmac",
            "2026-08-18",
            PositionKind::Debt,
            &[("loan-summary/v1", mortgage_summary("200000.00"))],
        );
        write(&store, "positions/2026-08-18/pmac.json", &snap).unwrap();
        let read = |store: &Store| {
            let d = debts(store, None).unwrap();
            let view = read_positions(store, None).unwrap();
            (
                d[0].treatment,
                view["providers"][0]["interest_treatment"].clone(),
            )
        };
        let note = |store: &Store| debts(store, None).unwrap()[0].treatment_note.clone();
        assert_eq!(
            read(&store),
            (InterestTreatment::NonDeductible, Value::Null)
        );
        assert!(note(&store)
            .unwrap()
            .contains("set its entity's `property`"));

        let mut servicer = entity("servicer", "mortgage-servicer", "pmac", "active");
        store.save_entities(vec![servicer.clone()]).unwrap();
        assert_eq!(read(&store).0, InterestTreatment::NonDeductible);
        assert!(note(&store)
            .unwrap()
            .contains("set the entity `servicer`'s `property`"));

        servicer.property = Some("12 example".into());
        store.save_entities(vec![servicer.clone()]).unwrap();
        assert_eq!(
            read(&store),
            (InterestTreatment::RentalMortgage, json!("rental_mortgage"))
        );
        assert_eq!(note(&store), None, "keyed, no note");

        servicer.status = "closed".into();
        store.save_entities(vec![servicer]).unwrap();
        assert_eq!(read(&store).0, InterestTreatment::NonDeductible);
        assert!(note(&store).is_some());
        assert!(
            store.take_notes().is_empty(),
            "the note is the debt's, not the store's"
        );
    }

    // ------------------------------------------- the account-status policy

    fn entity(id: &str, kind: &str, cli: &str, status: &str) -> Entity {
        Entity {
            id: id.into(),
            name: format!("Test {id}"),
            kind: kind.into(),
            expected_forms: vec![],
            aliases: vec![],
            exclude_tokens: vec![],
            status: status.into(),
            years_seen: vec![],
            source_cli: Some(cli.into()),
            source_profile: None,
            former_source_profiles: Vec::new(),
            notes: None,
            ein: None,
            owner: None,
            taxpayer_share: None,
            property: None,
            account: None,
        }
    }

    #[test]
    fn the_age_threshold_follows_the_account_kind() {
        assert_eq!(age_threshold_days("brokerage"), Some(7));
        assert_eq!(age_threshold_days("retirement"), Some(7));
        assert_eq!(age_threshold_days("bank"), Some(14));
        assert_eq!(age_threshold_days("loan-servicer"), Some(35));
        assert_eq!(age_threshold_days("mortgage-servicer"), Some(35));
        assert_eq!(age_threshold_days("property"), Some(35));
        assert_eq!(age_threshold_days("utility"), None);
        let es = [
            entity("a", "bank", "sfi", "active"),
            entity("b", "brokerage", "sfi", "active"),
            entity("c", "brokerage", "wfr", "closed"),
            entity("d", "bank", "wfr", "active"),
            entity("e", "utility", "fpl", "active"),
        ];
        // The tightest cadence among the most-active linking entities.
        assert_eq!(age_threshold(&es, "sfi", "asset"), (7, "brokerage".into()));
        assert_eq!(age_threshold(&es, "wfr", "asset"), (14, "bank".into()));
        // No cadence kind, or no entity: the position-kind fallback.
        assert_eq!(age_threshold(&es, "fpl", "debt"), (35, "debt".into()));
        assert_eq!(age_threshold(&es, "alp", "asset"), (14, "asset".into()));
    }

    #[test]
    fn the_verdict_gates_on_status_then_trades_then_span() {
        let run = |provider: &str, since: &str, trade: Option<&str>| EmptiedRun {
            provider: provider.into(),
            since: since.into(),
            latest: "2026-09-15".into(),
            readings: 2,
            trade_after: trade.map(String::from),
        };
        let es = [
            entity("a-bank", "bank", "sfi", "active"),
            entity("joint", "bank", "sfi", "active"),
            entity("gone", "bank", "sfi", "closed"),
            entity("a-broker", "brokerage", "rhd", "active"),
            entity("c-broker", "brokerage", "schw", "winding-down"),
        ];
        let ids = |v: WindDown| match v {
            WindDown::Suggested(found) => found.into_iter().map(|e| e.id).collect::<Vec<_>>(),
            other => panic!("not suggested: {other:?}"),
        };
        assert_eq!(
            ids(verdict(&run("sfi", "2026-08-01", None), &es)),
            ["a-bank", "joint"]
        );
        // Exactly the sustain span qualifies; a day less does not.
        assert!(matches!(
            verdict(&run("sfi", "2026-08-16", None), &es),
            WindDown::Suggested(_)
        ));
        assert_eq!(
            verdict(&run("sfi", "2026-08-17", None), &es),
            WindDown::TooShort { span_days: 29 }
        );
        assert_eq!(
            verdict(&run("rhd", "2026-08-01", Some("2026-08-20")), &es),
            WindDown::TradeAfter("2026-08-20".into())
        );
        assert_eq!(
            verdict(&run("schw", "2026-01-01", None), &es),
            WindDown::Inactive(EntityStatus::WindingDown)
        );
        assert_eq!(
            verdict(&run("alp", "2026-01-01", None), &es),
            WindDown::Unlinked
        );
    }

    /// The holdings evidence a snapshot gives the realized engine: equities
    /// summed per symbol across rows, option positions only where a feed
    /// carries them and every option row has its contract identity, an
    /// unparseable quantity named unknown, and no evidence from a
    /// page-capped or net-worth-only capture.
    #[test]
    fn held_book_keeps_each_tagged_account_apart() {
        let row = |symbol: &str, qty: &str, account: Option<(&str, &str, bool)>| {
            let mut row = json!({ "symbol": symbol, "quantity": qty });
            if let Some((number, kind, default)) = account {
                row["account_number"] = json!(number);
                row["account_kind"] = json!(kind);
                if default {
                    row["account_default"] = json!(true);
                }
            }
            row
        };
        let snap = |items: Vec<Value>| {
            assemble(
                "rhd",
                "2026-10-01",
                PositionKind::Asset,
                &[("position-list/v1", json!({ "items": items }))],
            )
        };
        let book = held_book(
            &snap(vec![
                row("AAA", "5", Some(("SAMPLE01", "individual", true))),
                row("AAA", "3", Some(("SAMPLE02", "individual", false))),
                row("BBB", "2", Some(("SAMPLE03", "ira_roth", false))),
            ]),
            "2026-10-01",
        )
        .unwrap();
        assert!(book.tagged);
        assert!(book.default_accounts.contains("SAMPLE01"));
        assert_eq!(book.equities.get("AAA"), Some(&5_000_000));
        assert_eq!(
            book.accounts["SAMPLE02"].equities.get("AAA"),
            Some(&3_000_000)
        );
        assert_eq!(
            book.accounts["SAMPLE03"].equities.get("BBB"),
            Some(&2_000_000)
        );
        // A capture from before the tags is the default account's, untagged
        // — even when its rows name their account number.
        let legacy = held_book(
            &snap(vec![json!({ "symbol": "AAA", "quantity": "5",
                               "account_number": "SAMPLE01" })]),
            "2026-10-01",
        )
        .unwrap();
        assert!(!legacy.tagged);
        assert!(legacy.accounts.is_empty());
        assert_eq!(legacy.equities.get("AAA"), Some(&5_000_000));
        // The IRA row is stamped sheltered for the holdings join.
        let rows = per_symbol_rows(&snap(vec![row(
            "BBB",
            "2",
            Some(("SAMPLE03", "ira_roth", false)),
        )]))
        .unwrap();
        assert_eq!(rows[0].account, AccountTax::Retirement);
    }

    #[test]
    fn held_book_reads_signed_quantities_and_option_coverage() {
        use crate::estimate::realized::UnverifiedReason;
        let at = || "2026-10-01".to_string();
        let equities = json!({ "items": [
            { "symbol": "AAA", "quantity": "5" },
            { "symbol": "AAA", "quantity": "2.5" },
            { "symbol": "BBB", "quantity": "lots" },
            { "symbol": "CURRENCY_USD", "quantity": "100" },
            { "symbol": "DDD", "quantity": "-2" }
        ] });
        let options: Value = serde_json::from_str(include_str!(
            "../tests/fixtures/positions/rhd-option-positions.json"
        ))
        .unwrap();
        // rhd: the option feed captured → options covered, shorts negative.
        let snap = assemble(
            "rhd",
            "2026-10-01",
            PositionKind::Asset,
            &[
                ("position-list/v1", equities.clone()),
                (OPTION_POSITIONS_SCHEMA, options.clone()),
            ],
        );
        let book = held_book(&snap, "2026-10-01").unwrap();
        assert_eq!(book.equities.get("AAA"), Some(&7_500_000));
        assert_eq!(book.equities.get("DDD"), Some(&-2_000_000));
        assert!(book.unknown.contains("BBB"));
        assert!(!book.equities.contains_key("CURRENCY_USD"));
        let opts = book.options.expect("the option feed is evidence");
        assert!(!opts.is_empty());
        assert!(opts.keys().all(|k| k.contains(' ')));
        // An option row with no contract identity (no expiry, type, strike
        // or OCC symbol) could be any carried contract: no option lot is
        // checked against this capture.
        let mut unkeyed = options;
        let row = unkeyed["items"][0].as_object_mut().unwrap();
        for key in [
            "expiration_date",
            "option_type",
            "strike_price",
            "occ_symbol",
        ] {
            row.remove(key);
        }
        let snap = assemble(
            "rhd",
            "2026-10-01",
            PositionKind::Asset,
            &[
                ("position-list/v1", equities.clone()),
                (OPTION_POSITIONS_SCHEMA, unkeyed),
            ],
        );
        assert_eq!(
            held_book(&snap, "2026-10-01").unwrap().options,
            Err(UnverifiedReason::UnkeyedOptionRow { as_of: at() })
        );
        // rhd without its option feed: options unknown, not zero.
        let snap = assemble(
            "rhd",
            "2026-10-01",
            PositionKind::Asset,
            &[("position-list/v1", equities.clone())],
        );
        assert_eq!(
            held_book(&snap, "2026-10-01").unwrap().options,
            Err(UnverifiedReason::NoOptionFeed { as_of: at() })
        );
        // schw marks option rows in its per-symbol feed: covered, even empty.
        let snap = assemble(
            "schw",
            "2026-10-01",
            PositionKind::Asset,
            &[("position-list/v1", equities.clone())],
        );
        assert_eq!(
            held_book(&snap, "2026-10-01").unwrap().options,
            Ok(BTreeMap::new())
        );
        // A marked option row whose OCC symbol does not parse is unkeyed.
        let marked = json!({ "items": [
            { "symbol": "NOTOCC", "quantity": "1", "asset_type": "OPTION" }
        ] });
        let snap = assemble(
            "schw",
            "2026-10-01",
            PositionKind::Asset,
            &[("position-list/v1", marked)],
        );
        let book = held_book(&snap, "2026-10-01").unwrap();
        assert_eq!(
            book.options,
            Err(UnverifiedReason::UnkeyedOptionRow { as_of: at() })
        );
        assert!(book.equities.is_empty(), "never filed as an equity");
        // A page-capped feed would read unlisted symbols as sold.
        let mut capped = equities;
        capped["truncated"] = json!(true);
        let snap = assemble(
            "schw",
            "2026-10-01",
            PositionKind::Asset,
            &[("position-list/v1", capped)],
        );
        assert_eq!(
            held_book(&snap, "2026-10-01").unwrap_err(),
            UnverifiedReason::PageCapped { as_of: at() }
        );
        let snap = assemble(
            "wfr",
            "2026-10-01",
            PositionKind::Asset,
            &[("net-worth/v1", json!({ "items": [] }))],
        );
        assert_eq!(
            held_book(&snap, "2026-10-01").unwrap_err(),
            UnverifiedReason::NoPerSymbolFeed { as_of: at() }
        );
    }

    /// A feed that states a short's side apart from its quantity (alp's
    /// `side: short`) reads negative for every per-symbol consumer; a
    /// quantity the feed already signed stays as it is.
    #[test]
    fn a_short_stated_by_side_reads_negative() {
        let snap = assemble(
            "alp",
            "2026-10-01",
            PositionKind::Asset,
            &[(
                "position-list/v1",
                json!({ "items": [
                    { "symbol": "CCC", "qty": "3", "side": "short",
                      "average_entry_price": { "amount": "10.00", "currency": "USD" } },
                    { "symbol": "EEE", "qty": "-4", "side": "short" },
                    { "symbol": "FFF", "qty": "2", "side": "long" }
                ] }),
            )],
        );
        let rows = per_symbol_rows(&snap).unwrap();
        let qty = |s: &str| {
            rows.iter()
                .find(|r| r.symbol == s)
                .and_then(|r| r.quantity.clone())
        };
        assert_eq!(qty("CCC").as_deref(), Some("-3"));
        assert_eq!(qty("EEE").as_deref(), Some("-4"));
        assert_eq!(qty("FFF").as_deref(), Some("2"));
        // The holdings join's derived basis carries the same sign.
        let ccc = rows.iter().find(|r| r.symbol == "CCC").unwrap();
        assert_eq!(ccc.cost_basis, Some(Amount::parse("-30.00").unwrap()));
        let book = held_book(&snap, "2026-10-01").unwrap();
        assert_eq!(book.equities.get("CCC"), Some(&-3_000_000));
    }
}
