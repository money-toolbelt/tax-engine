//! The **trades** store — the third output of `tax pull`, feeding realized
//! capital gains.
//!
//! Where the pull registry lifts one or two published *figures* into the
//! scenario and `positions.rs` snapshots a provider's balance-sheet *position*,
//! this module captures a brokerage's full **transaction feed** for a tax year
//! — the raw material realized P/L is computed from (`estimate::realized`).
//! Registry-shaped like its siblings: what a provider contributes is declared
//! once in [`TRADE_SOURCES`], entity-gated by `source_cli` exactly like
//! positions, and the provider DTO is stored **verbatim** under its schema.
//!
//! **Layout: one file per provider per YEAR, overwritten on each pull** —
//! `trades/<year>/<provider>.json`. Unlike positions (a point-in-time reading
//! worth a dated series), a year's transaction list is a superset of every
//! earlier pull of the same year, and a high-frequency year is tens of
//! thousands of rows (megabytes); dated
//! dailies would multiply that for no information gain.
//!
//! **How the fresh months are fetched is a per-source capability**
//! ([`FetchStrategy`]): schwab-cli shards internally and its API's
//! per-request latency doesn't shrink with the window, so `schw` reads the
//! whole fresh span in ONE spawn under the capture budget; month windows
//! with adaptive splitting remain for future cheap-window providers. How
//! many reads run at once is a per-source capability too
//! (`window_concurrency`); every current source is sequential. Months
//! completed before the previous month are REUSED from the stored capture
//! ([`reusable_rows`]), so a steady-state pull is one short read. A failed
//! read refuses the whole capture loudly, naming the window/span: a partial
//! year stored as complete would silently understate realized gains.
//!
//! This module parses the provider schema into the engine's typed
//! [`realized::Trade`] rows (mechanical lifting, counted when a row can't be
//! lifted); ALL arithmetic and judgement — pairing, sign validation,
//! exclusions — live in the pure `estimate::realized`, offline-tested.

use std::collections::BTreeMap;

use crate::error::CliError;
use serde_json::{json, Map, Value};

use crate::capture_store::{self, CaptureFile};
use crate::estimate::account_tax::{AccountTax, WashOwner};
use crate::estimate::realized::{
    FeedGap, HistoryGap, Holdings, LotHistory, NextYear, ProviderTrades, Trade, UnverifiedReason,
    WashOnlyTrade,
};

use crate::store::Store;

// The lift layer — decoding each provider's row dialect into the engine's
// typed [`realized::Trade`]s — lives in its own submodule: how spans are
// FETCHED and how a provider's JSON is DECODED change for different reasons,
// and the queued work (rhd events, m1f lots) all lands on the decoding side.
mod lift;
pub use lift::Lifted;
use lift::{
    legacy_lift, lift_alp_activity_row, lift_brokerage_row, lift_rhd_acats_row,
    lift_rhd_equity_row, lift_rhd_option_event_row, lift_rhd_option_row,
};

/// The schema a trades capture is tagged with — self-describing, like every
/// persisted artifact here, so a stray JSON in the tree is never mistaken for
/// a capture and the reader has a defined skip when the shape changes.
pub const TRADES_SCHEMA: &str = "tax-trades/v1";

/// The schema `rhd transfers acats` answers: Robinhood's ACATS transfers,
/// one item per transfer with its asset legs (robinhood-cli docs/api.md).
pub const RHD_ACATS_SCHEMA: &str = "acats-transfer-list/v1";

/// The root of the year-scoped trades store, under the data root.
pub const DIR: &str = "trades";

/// One capture window with its fetch provenance: the inclusive ISO bounds and
/// the date the window's rows were **actually read from the provider** (a
/// reused month carries its original fetch date forward, so the stored
/// artifact never overstates freshness). Named fields, deliberately — three
/// same-typed ISO strings in a tuple would let a swapped `until`/`fetched`
/// compile into an envelope that silently misstates freshness. On disk it is
/// the 3-element array `[since, until, fetched]`, and a fourth element, the
/// list of `{code, message}` warnings, when the read of that month carried
/// any.
pub struct WindowSpan {
    pub since: String,
    pub until: String,
    pub fetched: String,
    /// The provider CLI's warnings that this month's rows may be incomplete
    /// ([`crate::feed_warning::taints`] places each one): a warned month is
    /// never reused, so the next pull reads it again, while the months its
    /// warnings do not reach reuse as usual.
    pub warnings: Vec<crate::feed_warning::FeedWarning>,
}

// The whole-capture time budget lives in `provider::capture_budget()` —
// shared with the income capture, since it parameterizes the same bounded
// subprocess call and nothing about it is trades-specific.

// --------------------------------------------------------- the source registry

/// One provider whose year of transactions `tax pull` captures, keyed by the
/// entity registry's `source_cli`. BOTH sides are registry-driven: each
/// [`TradeCommand`] carries the data command to run AND the reader that
/// decodes its rows (`lift` — family schema names are not provider-unique,
/// so the reader rides the row, resolved per provider + schema; a
/// de-registered provider's stored history falls back to
/// [`lift::legacy_lift`]'s provider-qualified pairs). A payload with no
/// reader reads back LOUD (`unreadable_sources` → a
/// `realized_unreadable_capture` warning), never as a silently-empty figure.
pub struct TradeSource {
    pub source_cli: &'static str,
    /// The data command(s) the capture runs over each fetched span — a
    /// provider that splits its feeds (Robinhood: equities and options are
    /// separate endpoints) contributes one [`TradeCommand`] per feed, each
    /// stored verbatim under its own schema in the envelope's `sources`.
    pub commands: &'static [TradeCommand],
    /// How this provider's fresh span is fetched — a per-source capability,
    /// because it depends on how the provider CLI and its API behave (see
    /// [`FetchStrategy`]).
    pub fetch: FetchStrategy,
    /// How many of this provider's fetches may run at once (month windows
    /// under [`FetchStrategy::WindowedAdaptive`], feeds under
    /// [`FetchStrategy::SingleRead`]), capped at [`MAX_WINDOW_CONCURRENCY`].
    /// A per-provider capability, because whether parallel spawns are safe
    /// depends on the provider's auth and rate limits, not on this code: each
    /// spawn is a separate process with its own request pacing and its own
    /// token refresh. `1` is sequential.
    pub window_concurrency: usize,
    /// The provider's account reading, when it reads every account of a
    /// login and tags each row: the tag puts the row in its account's
    /// book, and the account-tax stamp leaves a tax-advantaged or
    /// other-registration account's rows out of realized gains
    /// ([`provider_trades`]). `None` for a provider whose rows name no
    /// account.
    pub account: Option<crate::stamps::AccountStamp>,
    /// The command listing the accounts whose `id` each row's `account_id`
    /// names, for a CLI whose ids can change between pulls (fid derives them
    /// from the imported account numbers): before reusing stored months,
    /// the capture checks that every account the stored rows name is still
    /// listed ([`stored_accounts_listed`]), and pulls fresh when one is not,
    /// so one account never books as two. `None` skips the check.
    pub account_list: Option<&'static [&'static str]>,
}

/// The ceiling on a provider's concurrent fetches, for the registry value and
/// the `TAX_TRADES_CONCURRENCY` override alike. Small on purpose: provider
/// CLIs pace requests per process, so every extra spawn multiplies the
/// request rate the provider sees.
pub const MAX_WINDOW_CONCURRENCY: usize = 3;

/// One data command a trade source runs per fetched span.
pub struct TradeCommand {
    pub command: fn(since: &str, until: &str) -> Vec<String>,
    /// The schema the payload must be tagged with — and the key it is stored
    /// under in the envelope's `sources`.
    pub schema: &'static str,
    /// The row reader for this feed. It rides ON the registry row because
    /// family schema names are NOT provider-unique (`transaction-list/v1` is
    /// the generic family list name — sfi/m1f emit it too), so dispatching a
    /// stored payload by schema alone would silently mis-read the next
    /// provider's rows under this one's contract. A registry row carrying
    /// its reader also can't drift from the dispatch table — there isn't one.
    pub lift: fn(&Value) -> Lifted,
    /// A provider-specific sentence for the engine's unresolved-options
    /// warning (e.g. which upstream feed is missing) — declared HERE, beside
    /// the reader whose gap it names, and resolved the same provider-
    /// qualified way; the pure engine never learns a provider's name.
    pub caveat: Option<&'static str>,
    /// The row fields carrying the trade's day, the first present wins —
    /// registry-owned, because the completed-month reuse VERIFIES stored rows
    /// by date and the field names are per-provider knowledge (`date` for
    /// schw/rhd; alp's verbatim fills carry `transaction_time`, its
    /// non-trade activities `date`): schema-agnostic code must never guess
    /// them.
    pub day_keys: &'static [&'static str],
    /// Fields of this schema that describe ONE response rather than the data
    /// (pagination facts like a cursor or a per-response total) — removed
    /// when the fetched spans are folded into the union DTO, because a
    /// single response's value would lie about the whole year. Declared HERE,
    /// beside the schema, so per-schema knowledge never leaks into the
    /// schema-agnostic fold.
    pub per_response_fields: &'static [&'static str],
    /// The shape revision of this feed's rows: bumped when the command's
    /// arguments change what each row carries (rhd's options feed gained
    /// per-leg `executions` at 1). The envelope records every nonzero
    /// revision under `revisions`, and [`reusable_rows`] never reuses a
    /// stored month taken at another revision, so a store from before the
    /// change is pulled fresh once instead of keeping the old rows.
    pub revision: u32,
    /// The reader's sentence on how it apportions a multi-leg order its
    /// fills cannot price, and the remedy — for the engine's estimate
    /// warning, declared beside the reader whose rule it names (like
    /// `caveat`).
    pub leg_estimate_note: Option<&'static str>,
}

/// How a source's fresh months are fetched. The right answer depends on where
/// the cost lives, which is a property of the PROVIDER, so it is a registry
/// capability — not a global policy.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FetchStrategy {
    /// ONE spawn over the whole fresh span, bounded by the capture budget.
    /// For a provider CLI that already shards internally — schwab-cli passes
    /// server-side `startDate`/`endDate`, walks its own month windows,
    /// bisects the 3,000-row response cap, and paces requests, all in one
    /// process — and whose API's per-request latency is high and largely
    /// window-width-independent (measured: one full-month request
    /// exceeded the 300s bulk bound, and later a SINGLE-day window did too,
    /// while the whole year completes in ~10–15 min as one process). Outer
    /// month-sharding there MULTIPLIES slow requests — every spawn re-pays
    /// auth/setup, every timeout abandons a request the server was still
    /// serving — instead of dividing work.
    SingleRead,
    /// Month windows (up to the source's `window_concurrency` at once) with
    /// adaptive timeout splitting down to
    /// single days — for a future provider whose server-side windows cost
    /// proportionally less as they narrow. No current source uses it; the
    /// splitting mechanics are unit-tested, and
    /// `TAX_TRADES_FETCH=windowed-adaptive` forces it for a source (an
    /// ops/test escape hatch, e.g. to crawl past a provider that hangs on
    /// wide spans).
    WindowedAdaptive,
}

/// The family brokerage profile's trade feed (`crate::brokerage`): `<cli>
/// transactions list --type TRADE` over the span. `--type TRADE` is schw's
/// and etrd's default and fid's narrowing (fid lists every type unasked).
const BROKERAGE_COMMANDS: &[TradeCommand] = &[TradeCommand {
    command: |since, until| {
        vec![
            "transactions".into(),
            "list".into(),
            "--since".into(),
            since.into(),
            "--until".into(),
            until.into(),
            "--type".into(),
            "TRADE".into(),
            "--json".into(),
        ]
    },
    schema: crate::brokerage::TRANSACTIONS_SCHEMA,
    day_keys: &["date"],
    // The family `Paged` envelope's pagination facts — true of one
    // response, a lie about a twelve-window union.
    per_response_fields: &["next_cursor", "total"],
    revision: 0,
    leg_estimate_note: None,
    lift: lift_brokerage_row,
    // The profile reports expirations and assignments as RECEIVE_AND_DELIVER
    // transactions, and the capture fetches type TRADE only — so an
    // expired or assigned option is an open lot past expiry here.
    caveat: Some(
        "the brokerage profile's expirations/assignments arrive as RECEIVE_AND_DELIVER \
         rows, which the TRADE-typed capture does not fetch yet",
    ),
}];

/// The brokerage profile's trade feed with its deliveries
/// (`crate::brokerage::TransactionFeed::TradesAndDeliveries`): the
/// `TRADE` rows and the `RECEIVE_AND_DELIVER` ones in one read, so an
/// option's expiry, exercise or assignment and a split's rows reach the
/// replay (`lift::lift_brokerage_row`). Revision 1: a month stored from
/// the TRADE-only read lacks those rows, so it is read again.
const DELIVERY_COMMANDS: &[TradeCommand] = &[TradeCommand {
    command: |since, until| {
        vec![
            "transactions".into(),
            "list".into(),
            "--since".into(),
            since.into(),
            "--until".into(),
            until.into(),
            "--type".into(),
            "TRADE".into(),
            "--type".into(),
            "RECEIVE_AND_DELIVER".into(),
            "--json".into(),
        ]
    },
    schema: crate::brokerage::TRANSACTIONS_SCHEMA,
    day_keys: &["date"],
    per_response_fields: &["next_cursor", "total"],
    revision: 1,
    leg_estimate_note: None,
    lift: lift_brokerage_row,
    caveat: None,
}];

/// A 529 plan's transaction feed (`crate::brokerage::TransactionFeed::Every`):
/// `<cli> transactions list` over the span with no `--type`, so every row
/// is kept — the plan's contributions and withdrawals are what tax-cli reads
/// from it (the gift ledger, `crate::gifts`; the Form 1099-Q expectation in
/// `tax checklist`). Its rows carry the 529 tag, so none is a trade of the
/// household's ([`provider_trades`]).
const EVERY_ROW_COMMANDS: &[TradeCommand] = &[TradeCommand {
    command: |since, until| {
        vec![
            "transactions".into(),
            "list".into(),
            "--since".into(),
            since.into(),
            "--until".into(),
            until.into(),
            "--json".into(),
        ]
    },
    schema: crate::brokerage::TRANSACTIONS_SCHEMA,
    day_keys: &["date"],
    per_response_fields: &["next_cursor", "total"],
    revision: 0,
    leg_estimate_note: None,
    lift: lift_brokerage_row,
    caveat: None,
}];

/// The trade source of a broker on the family brokerage profile: every
/// field but the account reading and which rows it keeps is the profile's.
///
/// One read over the fresh span, sequential: schwab-cli shards internally
/// and Schwab's per-request latency does not shrink with the window (see
/// the [`FetchStrategy`] doc for the live evidence), and its app-wide limit
/// (~120 requests/minute, schwab-cli docs/api.md §8) is one a single paced
/// process can already reach, so parallel spawns would multiply the request
/// rate and a 429 refuses the whole capture (P41). etrade-cli pages its own
/// windows the same way, and fidelity-cli reads a local store.
pub const fn brokerage_source(b: &crate::brokerage::Brokerage) -> TradeSource {
    TradeSource {
        source_cli: b.cli,
        commands: match b.transactions {
            crate::brokerage::TransactionFeed::Trades => BROKERAGE_COMMANDS,
            crate::brokerage::TransactionFeed::TradesAndDeliveries => DELIVERY_COMMANDS,
            crate::brokerage::TransactionFeed::Every => EVERY_ROW_COMMANDS,
        },
        fetch: FetchStrategy::SingleRead,
        window_concurrency: 1,
        account: b.account,
        account_list: if b.account.is_some() {
            Some(&["accounts", "list", "--json"])
        } else {
            None
        },
    }
}

/// The trades registry. The brokerage profile: `<cli> transactions list`
/// answers `brokerage-transaction-list/v1` (rows: date, symbol, signed
/// quantity, net_amount as signed cash flow, position_effect
/// OPENING/CLOSING, status) — Schwab's live-verified 2026-08, including its
/// silent-truncation defenses (the CLI bisects windows past the 3,000-row
/// response cap); E*TRADE and Fidelity conform to it, each row naming its
/// account. Robinhood joined 2026-08-24 (robinhood-cli PRs #9/#10,
/// LIVE-VERIFIED): equities and options are separate endpoints, so `rhd`
/// carries two commands, each stored under its own schema in one capture
/// file. Windows are pinned on BOTH ends so a capture cannot bleed outside
/// its tax year.
pub const TRADE_SOURCES: &[TradeSource] = &[
    // The family brokerage profile ([`brokerage_source`]).
    brokerage_source(&crate::brokerage::SCHW),
    brokerage_source(&crate::brokerage::ETRD),
    brokerage_source(&crate::brokerage::FID),
    brokerage_source(&crate::brokerage::VGD),
    brokerage_source(&crate::brokerage::LNC),
    // The Florida 529 plan (fpp): every row, for its cash flows; none is a
    // trade of the household's.
    brokerage_source(&crate::brokerage::FPP),
    // Robinhood — TWO feeds (the provider splits equities from options; for
    // an options-heavy account the options feed is most of the realized
    // P/L). Both live-verified 2026-08-24 (robinhood-cli docs/api.md
    // §3.4/§3.4.1): equities answer quickly; a full-year options pull pages
    // at the client's 250ms request floor and takes MINUTES — a single read
    // under the capture budget, like schw (narrow windows would multiply the
    // pagination cost, not divide it). Captures once a Robinhood entity with
    // `source_cli: rhd` exists.
    TradeSource {
        source_cli: "rhd",
        commands: &[
            TradeCommand {
                command: |since, until| {
                    vec![
                        "transactions".into(),
                        "list".into(),
                        "--since".into(),
                        since.into(),
                        "--until".into(),
                        until.into(),
                        // Every account of the login, each row tagged with
                        // its account (robinhood-cli `--all-accounts`): an
                        // unscoped read answers the default account only.
                        "--all-accounts".into(),
                        "--json".into(),
                    ]
                },
                schema: "transaction-list/v1",
                day_keys: &["date"],
                per_response_fields: &["next_cursor", "total"],
                revision: 1,
                leg_estimate_note: None,
                lift: lift_rhd_equity_row,
                caveat: None,
            },
            TradeCommand {
                command: |since, until| {
                    vec![
                        "transactions".into(),
                        "options".into(),
                        "--since".into(),
                        since.into(),
                        "--until".into(),
                        until.into(),
                        // Each leg's own fills (robinhood-cli docs/api.md
                        // §3.4.1): a multi-leg order's net premium splits
                        // into its legs' cash by them.
                        "--executions".into(),
                        "--all-accounts".into(),
                        "--json".into(),
                    ]
                },
                schema: "option-order-list/v1",
                day_keys: &["date"],
                per_response_fields: &["next_cursor", "total"],
                revision: 2,
                leg_estimate_note: Some(lift::RHD_LEG_ESTIMATE_NOTE),
                lift: lift_rhd_option_row,
                caveat: None,
            },
            // Exercises, assignments and expirations (robinhood-cli
            // docs/api.md §3.10, live-verified 2026-10-02): the events
            // neither order feed records. Each closes the contract's lots,
            // and an exercise or assignment moves its shares at the strike
            // with the premium folded in (Pub 550, "Options"). One
            // unparameterized endpoint, filtered client-side, so the read is
            // quick. Within a day the engine replays option events after
            // orders (`Trade::is_option_event`), whatever the feed order.
            TradeCommand {
                command: |since, until| {
                    vec![
                        "transactions".into(),
                        "option-events".into(),
                        "--since".into(),
                        since.into(),
                        "--until".into(),
                        until.into(),
                        "--all-accounts".into(),
                        "--json".into(),
                    ]
                },
                schema: "option-event-list/v1",
                day_keys: &["date"],
                per_response_fields: &["next_cursor", "total"],
                revision: 1,
                leg_estimate_note: None,
                lift: lift_rhd_option_event_row,
                caveat: None,
            },
            // ACATS transfers in and out (robinhood-cli `transfers acats`,
            // live-verified 2026-10-05): shares moved in kind, which the
            // engine links to the other broker's side and never books as a
            // sale. Robinhood lists no transfer into an account its listing
            // does not cover, so such a receipt is inferred from the
            // receiving account's sales and positions.
            // Since robinhood-cli #18 its rows mark the default account
            // (`account_default`); revision 1 re-reads stored months taken
            // without the mark. A row without it is still placed right: the
            // default account is resolved across every capture and the
            // positions evidence (`default_accounts`, `split_accounts`).
            TradeCommand {
                command: |since, until| {
                    vec![
                        "transfers".into(),
                        "acats".into(),
                        "--since".into(),
                        since.into(),
                        "--until".into(),
                        until.into(),
                        "--json".into(),
                    ]
                },
                schema: RHD_ACATS_SCHEMA,
                day_keys: &["date"],
                per_response_fields: &["next_cursor", "total"],
                revision: 1,
                leg_estimate_note: None,
                lift: lift_rhd_acats_row,
                caveat: None,
            },
        ],
        fetch: FetchStrategy::SingleRead,
        // Sequential, feeds included (P41): Robinhood refresh tokens ROTATE
        // on every use and rhd refreshes-then-writes-back with no
        // cross-process lock (robinhood-cli docs/api.md §2.5). Two spawns
        // that both find the access token expired both refresh; the loser
        // presents a consumed token and the session dies, so the owner must
        // log in again — and retried logins risk a lockout (§4.2). The 250ms
        // pace is also per process, and a 429 there can mean a 12-hour block.
        window_concurrency: 1,
        account: Some(crate::stamps::RHD),
        // rhd books by the full account number, which does not change.
        account_list: None,
    },
    // Alpaca (alpaca-cli, 2026-08-27): the activities feed, its FILL slice
    // plus the ACATS transfer legs and fees (--type narrows server-side;
    // revision 1 added the transfers, 2026-10-05). Rows are VERBATIM Alpaca activities
    // — same family schema tag as rhd's transaction-list/v1 with a different
    // row shape, which is why lifts key on (provider, schema).
    TradeSource {
        source_cli: "alp",
        commands: &[TradeCommand {
            command: |since, until| {
                vec![
                    "transactions".into(),
                    "list".into(),
                    "--since".into(),
                    since.into(),
                    "--until".into(),
                    until.into(),
                    "--type".into(),
                    "FILL".into(),
                    // Transfers in kind (ACATS share and cash legs) and
                    // fees, the outgoing-transfer fee among them.
                    "--type".into(),
                    "ACATS".into(),
                    "--type".into(),
                    "ACATC".into(),
                    "--type".into(),
                    "FEE".into(),
                    "--json".into(),
                ]
            },
            schema: "transaction-list/v1",
            day_keys: &["transaction_time", "date"],
            per_response_fields: &["count"],
            revision: 1,
            leg_estimate_note: None,
            lift: lift_alp_activity_row,
            caveat: Some(
                "alp option-event activities (OPEXP/OPASN/OPEXC) are not fetched — an \
                 expired-unclosed alp option cannot be resolved without them",
            ),
        }],
        fetch: FetchStrategy::SingleRead,
        // Sequential (P41): no token to race (a static key pair), but the
        // limit is 200 requests/minute per key and each alp process paces
        // alone at 250ms — 240/minute — so a second concurrent spawn can
        // cross it, and a 429 refuses the capture (alpaca-cli docs/api.md §4).
        window_concurrency: 1,
        account: None,
        account_list: None,
    },
];

/// The registry entry for a `source_cli`, or `None` when it publishes no
/// transaction feed.
pub fn source_for(cli: &str) -> Option<&'static TradeSource> {
    TRADE_SOURCES.iter().find(|s| s.source_cli == cli)
}

/// The provider CLIs this registry serves (the pull filter's vocabulary).
pub fn source_clis() -> Vec<&'static str> {
    TRADE_SOURCES.iter().map(|s| s.source_cli).collect()
}

// ------------------------------------------------------- on-disk layout + write

/// The file a provider's capture for `year` lands in (overwritten per pull).
pub fn rel(year: u16, provider: &str) -> String {
    format!("{DIR}/{year}/{provider}.json")
}

/// Tests only: put an assembled capture in the data root, returning its
/// display path. Writing captures is the collector's.
#[cfg(test)]
pub fn write(store: &Store, rel: &str, capture: &Value) -> Result<String, CliError> {
    capture_store::write(store, rel, capture, "trades capture")
}

// ----------------------------------------------------------- capture assembly

/// Assemble a `tax-trades/v1` capture: each provider DTO under its own schema
/// key (a split-feed provider like Robinhood stores one entry per feed), plus
/// the self-describing envelope. The rows are the provider's
/// verbatim (never reshaped, Money never parsed); since the month-sharded
/// capture, the `items` list is the **union of the year's month windows**
/// (newest-first, deduplicated by id) rather than one wire response, and the
/// envelope records the `windows` the union was assembled from — each as
/// `[since, until, fetched]`, where `fetched` is the date that window's rows
/// were actually read from the provider (a reused month keeps its original
/// date, so a mostly-reused capture written today does NOT claim today's
/// freshness for months last read weeks ago). Omitted when empty — a
/// hand-assembled capture simply has none. The top-level `as_of` remains the
/// assembly date. A feed the registry takes at a nonzero shape revision
/// ([`TradeCommand::revision`]) is recorded under `revisions`. Pure/IO-free.
pub fn assemble(
    provider: &str,
    year: u16,
    as_of: &str,
    sources: &[(&str, Value)],
    windows: &[WindowSpan],
) -> Value {
    let mut src = Map::new();
    for (schema, dto) in sources {
        src.insert((*schema).to_string(), dto.clone());
    }
    let mut envelope = json!({
        "schema": TRADES_SCHEMA,
        "provider": provider,
        "year": year,
        "as_of": as_of,
        "sources": Value::Object(src),
    });
    if !windows.is_empty() {
        envelope["windows"] = windows
            .iter()
            .map(|w| {
                if w.warnings.is_empty() {
                    json!([w.since, w.until, w.fetched])
                } else {
                    let warnings: Vec<Value> = w.warnings.iter().map(|x| x.to_value()).collect();
                    json!([w.since, w.until, w.fetched, warnings])
                }
            })
            .collect::<Vec<_>>()
            .into();
    }
    // The shape revision each feed was taken at (nonzero ones), from the
    // registry row whose command produced it — the other fact
    // `reusable_rows` checks, written by the one builder of the envelope.
    let revisions: Map<String, Value> = source_for(provider)
        .map(|source| source.commands)
        .unwrap_or_default()
        .iter()
        .filter(|c| c.revision > 0 && sources.iter().any(|(schema, _)| *schema == c.schema))
        .map(|c| (c.schema.to_string(), json!(c.revision)))
        .collect();
    if !revisions.is_empty() {
        envelope["revisions"] = Value::Object(revisions);
    }
    envelope
}

/// The date a capture is current through: the envelope's `as_of`, the day
/// it was assembled. It is the date the capture itself carries, so a figure
/// derived from captures never names a date no capture has.
///
/// A reused month does not age the capture. [`reusable_rows`] reuses a month
/// only when it was fetched after its last day and lies at least two months
/// back; the current and previous months are read fresh at `as_of`. Every
/// window of an assembled capture is therefore complete through `as_of`, and
/// a window's `fetched` date records when it was read, not how stale the
/// union is. (Reading the oldest `fetched` here pinned the trades stamp to
/// the first full capture's date for as long as its months were reused.)
/// Only a capture with no envelope `as_of` (hand-assembled) falls back to
/// its oldest window read.
pub fn capture_as_of(snapshot: &Value) -> Option<String> {
    snapshot
        .get("as_of")
        .and_then(Value::as_str)
        .map(str::to_string)
        .or_else(|| {
            snapshot
                .get("windows")
                .and_then(Value::as_array)
                .and_then(|ws| {
                    ws.iter()
                        .filter_map(|w| w.get(2).and_then(Value::as_str))
                        .min()
                        .map(str::to_string)
                })
        })
}

/// The months of a stored capture whose read the provider CLI warned may be
/// incomplete, in window order: each warned window's `since` with the
/// warnings its record carries (the fourth element [`assemble`] writes).
/// These are the months the next pull reads again rather than reuse; a
/// capture with no window records has none.
pub fn warned_months(snapshot: &Value) -> Vec<(String, Vec<crate::feed_warning::FeedWarning>)> {
    snapshot
        .get("windows")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(|w| {
            let since = w.get(0)?.as_str()?;
            let warnings = crate::feed_warning::list(w.get(3).filter(|list| list.is_array())?);
            (!warnings.is_empty()).then(|| (since.to_string(), warnings))
        })
        .collect()
}

// ------------------------------------------------------------- month windows

/// The year's capture windows: one `(since, until)` per calendar month,
/// inclusive ISO bounds, skipping months that start after `as_of` (a month
/// that hasn't begun has no trades to fetch — and probing December in August
/// would be four pointless spawns). Pure, so the boundary dates — including
/// February in a leap year — are testable without a subprocess.
///
/// Why months at all: a measurement showed a whole
/// high-frequency YEAR (tens of thousands of rows, tens of MB) blowing past
/// even the 300s bulk bound — one window per month keeps every subprocess
/// bounded (a heavy month is minutes at worst, a light one seconds), and it
/// aligns with the provider CLI's own internal month-window + bisection
/// pagination, so each spawn does about one month of work.
pub fn month_windows(year: u16, as_of: &str) -> Vec<(String, String)> {
    (1u8..=12)
        .filter_map(|m| {
            let since = format!("{year}-{m:02}-01");
            if since.as_str() > as_of {
                return None;
            }
            let until = format!(
                "{year}-{m:02}-{:02}",
                crate::core::time::days_in_month(year, m)
            );
            Some((since, until))
        })
        .collect()
}

// -------------------------------------------------------------- reading back

/// The year's capture files — the ONE walk of the store both [`read_trades`]
/// (typed rows for the engine) and [`read_captures`] (raw snapshots for the
/// pull's fill) share, so the torn-file and impostor rules cannot drift
/// between them (the walk itself is the shared `capture_store` mechanism).
fn capture_files(store: &Store, year: u16) -> Result<Vec<CaptureFile>, CliError> {
    capture_store::read_year(store, DIR, year, TRADES_SCHEMA)
}

/// Read every provider's trades capture for a tax year into typed
/// [`ProviderTrades`] for the engine. A missing store/year is an **empty**
/// result (no realized analysis runs), not an error.
///
/// A capture file that exists but cannot be READ is a whole brokerage
/// silently vanishing from the realized figure — and the derived fill would
/// then write the understated aggregate into the scenario, which the
/// divergence rail cannot catch (it compares against the same number). So it
/// reads back LOUD: the filename names the provider, and a torn file becomes
/// a `ProviderTrades` whose `unreadable_sources` count fires the engine's
/// `realized_unreadable_capture` warning.
pub fn read_trades(store: &Store, year: u16) -> Result<Vec<ProviderTrades>, CliError> {
    Ok(lift_files(capture_files(store, year)?))
}

/// One year's capture files as typed [`ProviderTrades`], in provider order:
/// the body of [`read_trades`], for files read in a batch with other years
/// ([`read_years`]).
fn lift_files(files: Vec<CaptureFile>) -> Vec<ProviderTrades> {
    let mut out = Vec::new();
    for file in files {
        match file {
            CaptureFile::Snapshot(snap) => {
                if let Some(pt) = provider_trades(&snap) {
                    out.push(pt);
                }
            }
            CaptureFile::Torn { provider } | CaptureFile::OtherLogin { provider, .. } => {
                out.push(ProviderTrades {
                    provider,
                    unreadable_sources: 1,
                    ..ProviderTrades::default()
                })
            }
        }
    }
    // Stable provider order for a deterministic bundle.
    out.sort_by(|a, b| a.provider.cmp(&b.provider));
    out
}

/// [`read_trades`] for every year `keep` admits, keyed by year: ONE listing
/// of the trades store and ONE batched read, where a read per year lists and
/// reads each year on its own. A year with no capture is absent.
pub fn read_years(
    store: &Store,
    keep: impl Fn(u16) -> bool,
) -> Result<BTreeMap<u16, Vec<ProviderTrades>>, CliError> {
    years_of(store, &capture_store::list_years(store, DIR)?, keep)
}

fn years_of(
    store: &Store,
    listing: &capture_store::YearListing,
    keep: impl Fn(u16) -> bool,
) -> Result<BTreeMap<u16, Vec<ProviderTrades>>, CliError> {
    Ok(listing
        .read(store, keep, TRADES_SCHEMA)?
        .into_iter()
        .map(|(year, files)| (year, lift_files(files)))
        .collect())
}

/// [`read_trades`] with each provider's lot history attached
/// ([`attach_history`]): what every realized FIGURE is computed from. A
/// reader that only scans trades (the harvest look-back) keeps
/// [`read_trades`]. The year and its history come from one listing and one
/// batched read of every year up to the next, so a ten-year history costs
/// two remote calls rather than two per year; the batch includes years
/// behind a gap the walk back will not reach. A year with no capture reads
/// nothing beyond the listing.
pub fn read_with_history(store: &Store, year: u16) -> Result<Vec<ProviderTrades>, CliError> {
    let listing = capture_store::list_years(store, DIR)?;
    if !listing.has(year) {
        return Ok(Vec::new());
    }
    let next = year.saturating_add(1);
    let mut years = years_of(store, &listing, |y| y <= next)?;
    let mut current = years.remove(&year).unwrap_or_default();
    attach_history_from(store, year, &mut current, years)?;
    Ok(current)
}

/// Attach the adjacent years' captures to each provider's trades for
/// `year` as one [`LotHistory`], so the engine can replay a lot opened
/// before the year (its basis and holding period: IRC § 1222, Pub 550) and
/// a wash across the year boundary (§ 1091, § 1223(3)):
///
/// - **Earlier**: `trades/<year−1>/<provider>.json`, then the year before,
///   and so on, until the first year whose capture is missing or
///   unreadable. That year is the provider's [`LotHistory::gap`]: a gap
///   breaks the FIFO chain, so nothing before it is read, and the engine
///   names the year when a close goes unmatched.
/// - **Next**: `trades/<year+1>/<provider>.json`, read, missing or
///   unreadable ([`NextYear`]; the engine names an unreadable one). The
///   engine reads only the openings in its first 30 days, as replacements
///   for a December loss.
/// - **Holdings**: one `positions/<date>/<provider>.json` capture, the
///   evidence the lots carried in from Earlier are reconciled against
///   ([`Holdings`]). [`holdings_candidates`] orders the captures that can
///   serve, and the first one with a per-symbol feed is read. The positions
///   store is listed once, for every provider (one recursive listing,
///   whatever years it is filtered to). A listing or read failure
///   propagates, as a trades read failure does: a figure computed around
///   an unread store would silently skip the check.
///
/// A provider with no capture for `year` gets nothing here (its earlier
/// sales are not this year's figure). A provider whose history is already
/// attached is left as it is, so a second call cannot replay a year twice.
/// Every other year up to the next is read in one listing and one batch
/// ([`read_years`]), and the positions captures the history reads in one
/// more, plus a few growing batches for a provider whose first candidates
/// cannot serve ([`holdings_evidence`]).
pub fn attach_history(
    store: &Store,
    year: u16,
    current: &mut [ProviderTrades],
) -> Result<(), CliError> {
    if current.iter().all(|pt| pt.history.is_some()) {
        return Ok(());
    }
    let next = year.saturating_add(1);
    let years = read_years(store, |y| y != year && y <= next)?;
    attach_history_from(store, year, current, years)
}

/// [`attach_history`] over the other years' captures already read, keyed by
/// year (a year absent from `years` has no capture).
fn attach_history_from(
    store: &Store,
    year: u16,
    current: &mut [ProviderTrades],
    mut years: BTreeMap<u16, Vec<ProviderTrades>>,
) -> Result<(), CliError> {
    let todo: Vec<usize> = (0..current.len())
        .filter(|&i| current[i].history.is_none())
        .collect();
    if todo.is_empty() {
        return Ok(());
    }
    // Per provider: the earlier years' trades, newest year first, and the
    // year the walk stopped at.
    let mut chunks: Vec<Vec<Vec<Trade>>> = vec![Vec::new(); current.len()];
    // Per provider, the same years' rows kept off the taxable books, newest
    // year first: a retirement purchase there still replaces a loss.
    let mut wash_chunks: Vec<Vec<Vec<WashOnlyTrade>>> = vec![Vec::new(); current.len()];
    let mut gaps: Vec<Option<HistoryGap>> = vec![None; current.len()];
    // Per provider, the default-account numbers its earlier captures mark.
    let mut defaults: Vec<std::collections::BTreeSet<String>> =
        vec![Default::default(); current.len()];
    // Per provider, what its earlier captures' tags say of its accounts.
    let mut facts: Vec<BTreeMap<String, crate::accounts::AccountFacts>> =
        vec![BTreeMap::new(); current.len()];
    // Per provider, the earlier years whose capture predates a feed, newest
    // year first.
    let mut feed_gaps: Vec<Vec<FeedGap>> = vec![Vec::new(); current.len()];
    let mut walking = todo.clone();
    let mut y = year;
    while !walking.is_empty() && y > 0 {
        y -= 1;
        let mut prior = years.remove(&y).unwrap_or_default();
        walking.retain(|&i| {
            let found = prior.iter().position(|p| p.provider == current[i].provider);
            match found.map(|at| prior.swap_remove(at)) {
                Some(p) if p.unreadable_sources == 0 => {
                    defaults[i].extend(p.default_accounts);
                    merge_facts(&mut facts[i], &p.account_facts);
                    if !p.missing_feeds.is_empty() {
                        feed_gaps[i].push(FeedGap {
                            year: y,
                            feeds: p.missing_feeds,
                        });
                    }
                    chunks[i].push(p.trades);
                    wash_chunks[i].push(p.wash_only);
                    true
                }
                found => {
                    gaps[i] = Some(HistoryGap {
                        year: y,
                        unreadable: found.is_some(),
                    });
                    false
                }
            }
        });
    }
    let mut next = years.remove(&year.saturating_add(1)).unwrap_or_default();
    let positions = crate::positions::dated(store, None)?;
    // Each walking provider's holdings candidates, best first. The next
    // year's capture bounds them only when it reads.
    let candidates: Vec<Vec<String>> = todo
        .iter()
        .map(|&i| {
            let pt = &current[i];
            let next_as_of = next
                .iter()
                .find(|n| n.provider == pt.provider)
                .filter(|n| n.unreadable_sources == 0)
                .and_then(|n| n.as_of.as_deref());
            // The walk always ends at a gap; year 0 only at the very worst.
            let gap_year = gaps[i].map_or(0, |g| g.year);
            holdings_candidates(
                positions.dates(&pt.provider),
                year,
                pt.as_of.as_deref(),
                next_as_of,
                gap_year,
            )
        })
        .collect();
    let walking: Vec<&str> = todo.iter().map(|&i| current[i].provider.as_str()).collect();
    let ahead = read_ahead(store, &walking, &candidates, current, &positions);
    let holdings = holdings_evidence(store, &walking, &candidates, &positions, &ahead)?;
    for (i, holdings) in todo.into_iter().zip(holdings) {
        let pt = &mut current[i];
        let (later, later_wash_only, next_year) =
            match next.iter().position(|n| n.provider == pt.provider) {
                Some(at) => {
                    let n = next.swap_remove(at);
                    if n.unreadable_sources == 0 {
                        pt.default_accounts.extend(n.default_accounts);
                        merge_facts(&mut pt.account_facts, &n.account_facts);
                        (n.trades, n.wash_only, NextYear::Read)
                    } else {
                        (Vec::new(), Vec::new(), NextYear::Unreadable)
                    }
                }
                None => (Vec::new(), Vec::new(), NextYear::Missing),
            };
        let earlier = std::mem::take(&mut chunks[i])
            .into_iter()
            .rev()
            .flatten()
            .collect();
        let earlier_wash_only = std::mem::take(&mut wash_chunks[i])
            .into_iter()
            .rev()
            .flatten()
            .collect();
        let gap = gaps[i].unwrap_or(HistoryGap {
            year: 0,
            unreadable: false,
        });
        // The default account, as every trades capture read here marks it;
        // `split_accounts` adds the positions evidence and assigns the books.
        pt.default_accounts.extend(std::mem::take(&mut defaults[i]));
        merge_facts(&mut pt.account_facts, &facts[i]);
        let mut gaps = std::mem::take(&mut feed_gaps[i]);
        gaps.reverse();
        if !pt.missing_feeds.is_empty() {
            gaps.push(FeedGap {
                year,
                feeds: pt.missing_feeds.clone(),
            });
        }
        pt.history = Some(LotHistory {
            year,
            earlier,
            gap,
            later,
            earlier_wash_only,
            later_wash_only,
            next_year,
            holdings,
            feed_gaps: gaps,
        });
    }
    crate::books::attach(store, &positions, current, &ahead)
}

/// The positions captures [`attach_history_from`] reads, read ahead in one
/// batch: each walking provider's best holdings candidate (the first entry
/// of its `candidates`, the one that serves almost always) and every
/// provider's latest capture (its books' labels). Only a prefetch: a
/// snapshot the readers ask for that is not here is read then, and a failed
/// batch reads nothing ahead, so every read keeps its own error rule.
fn read_ahead(
    store: &Store,
    walking: &[&str],
    candidates: &[Vec<String>],
    current: &[ProviderTrades],
    positions: &crate::positions::Dated,
) -> crate::positions::ReadAhead {
    let mut wanted: Vec<(String, String)> = Vec::new();
    for (provider, dates) in walking.iter().zip(candidates) {
        let first = dates.first();
        wanted.extend(first.map(|date| (date.clone(), provider.to_string())));
    }
    for pt in current {
        let latest = positions.dates(&pt.provider).first();
        wanted.extend(latest.map(|date| (date.clone(), pt.provider.clone())));
    }
    crate::positions::ReadAhead::read(store, &wanted).unwrap_or_default()
}

/// Add what `from` says of each account to `into`, keeping what `into`
/// already knows.
fn merge_facts(
    into: &mut BTreeMap<String, crate::accounts::AccountFacts>,
    from: &BTreeMap<String, crate::accounts::AccountFacts>,
) {
    for (number, f) in from {
        into.entry(number.clone()).or_default().merge(f);
    }
}

/// The positions captures that can bound a provider's carried lots, best
/// first. A capture serves only where every trade between the year start
/// and its day sits in a capture the engine reads, so the quantity held at
/// the year start follows from it exactly:
///
/// 1. inside the year, on or before the year's trades capture is current
///    through — the earliest first (the fewest trades between);
/// 2. else in the next year, on or before the next year's capture is
///    current through — the earliest first;
/// 3. else before the year, after the last year the lot history could not
///    read — the latest first.
///
/// `dates` is newest first ([`crate::positions::Dated::dates`]). A capture
/// with no `as_of` is taken as current through any day of its year.
fn holdings_candidates(
    dates: &[String],
    year: u16,
    trades_as_of: Option<&str>,
    next_as_of: Option<&str>,
    gap_year: u16,
) -> Vec<String> {
    let year_of = |d: &str| d.get(..4).and_then(|y| y.parse::<u16>().ok());
    let covered = |d: &str, through: Option<&str>| through.is_none_or(|t| d <= t);
    let mut oldest_first: Vec<&String> = dates.iter().rev().collect();
    oldest_first.retain(|d| year_of(d).is_some());
    let inside = oldest_first
        .iter()
        .filter(|d| year_of(d) == Some(year) && covered(d, trades_as_of));
    let next = oldest_first.iter().filter(|d| {
        next_as_of.is_some() && year_of(d) == Some(year.saturating_add(1)) && covered(d, next_as_of)
    });
    let before = oldest_first
        .iter()
        .rev()
        .filter(|d| year_of(d).is_some_and(|y| y < year && y > gap_year));
    inside
        .chain(next)
        .chain(before)
        .map(|d| (*d).clone())
        .collect()
}

/// Each walking provider's holdings evidence, in `providers` order: the
/// first of its `candidates` that can serve
/// ([`crate::positions::held_book`]), otherwise why none could.
///
/// The providers' candidates are read together, in rounds. The first round
/// takes each provider's first candidate, which `ahead` holds. Each later
/// round reads, in one batch, the next candidates of every provider still
/// without evidence, twice as many as the round before, so a provider whose
/// captures cannot serve for a stretch (no per-symbol feed, a page-capped
/// book) costs a few batches rather than a read per capture. A candidate
/// past a provider's serving one may be read in its round but is not used.
fn holdings_evidence(
    store: &Store,
    providers: &[&str],
    candidates: &[Vec<String>],
    positions: &crate::positions::Dated,
    ahead: &crate::positions::ReadAhead,
) -> Result<Vec<Holdings>, CliError> {
    let mut found: Vec<Option<Holdings>> = providers.iter().map(|_| None).collect();
    let mut why: Vec<Option<UnverifiedReason>> = vec![None; providers.len()];
    let (mut done, mut take) = (0usize, 1usize);
    loop {
        let open: Vec<usize> = (0..providers.len())
            .filter(|&k| found[k].is_none() && candidates[k].len() > done)
            .collect();
        if open.is_empty() {
            break;
        }
        let window = |k: usize| &candidates[k][done..candidates[k].len().min(done + take)];
        let wanted: Vec<(String, String)> = open
            .iter()
            .flat_map(|&k| window(k).iter().map(move |date| (k, date)))
            .filter(|(k, date)| !ahead.holds(date, providers[*k]))
            .map(|(k, date)| (date.clone(), providers[k].to_string()))
            .collect();
        let round = if wanted.is_empty() {
            crate::positions::ReadAhead::default()
        } else {
            crate::positions::ReadAhead::read(store, &wanted)?
        };
        for &k in &open {
            let provider = providers[k];
            for date in window(k) {
                let from = if ahead.holds(date, provider) {
                    ahead
                } else {
                    &round
                };
                let Some(snap) = from.snapshot(store, date, provider)? else {
                    why[k] = Some(UnverifiedReason::Unreadable {
                        as_of: date.clone(),
                    });
                    continue;
                };
                match crate::positions::held_book(&snap, date) {
                    Ok(book) => {
                        found[k] = Some(Holdings::Snapshot(book));
                        break;
                    }
                    Err(reason) => why[k] = Some(reason),
                }
            }
        }
        done += take;
        take *= 2;
    }
    Ok(found
        .into_iter()
        .zip(why)
        .zip(providers)
        .map(|((found, why), provider)| {
            found.unwrap_or_else(|| {
                Holdings::Unverified(why.unwrap_or(if positions.dates(provider).is_empty() {
                    UnverifiedReason::NoCapture
                } else {
                    UnverifiedReason::OutsideCoverage
                }))
            })
        })
        .collect())
}

/// The year's stored capture snapshots, RAW (`tax-trades/v1` envelopes), plus
/// the providers whose stored file is TORN (exists but unreadable) — for the
/// pull's derived fill, which needs the envelope itself (its `as_of` for
/// provenance, the whole snapshot for the aggregate reader) rather than
/// pre-lifted rows. The torn list is returned, not dropped: a torn provider
/// silently missing from the fill set would let the fill write an understated
/// household aggregate — the same hazard the capture's refuse-on-partial rule
/// exists to prevent, one level up ([`fill_sources`] applies the refusal).
pub fn read_captures(
    store: &Store,
    year: u16,
) -> Result<(Vec<Value>, Vec<capture_store::Unread>), CliError> {
    capture_store::read_year_split(store, DIR, year, TRADES_SCHEMA)
}

/// The stored capture for one provider, from a [`read_captures`] result — the
/// envelope's keys stay THIS module's knowledge; the command layer picks a
/// capture through this accessor rather than reaching into the JSON.
pub fn stored_for<'a>(stored: &'a [Value], provider: &str) -> Option<&'a Value> {
    capture_store::stored_for(stored, provider)
}

/// The date a provider's stored capture is current through
/// ([`capture_as_of`]) — what `tax pull --dry-run` shows as the stored `as_of`.
pub fn stored_as_of(stored: &[Value], provider: &str) -> Option<String> {
    stored_for(stored, provider).and_then(capture_as_of)
}

/// The shape revision a stored capture took a feed at (its envelope's
/// `revisions`; 0 when absent, the shape every feed started at).
fn stored_revision(stored: &Value, schema: &str) -> u32 {
    stored
        .get("revisions")
        .and_then(|r| r.get(schema))
        .and_then(Value::as_u64)
        .and_then(|r| u32::try_from(r).ok())
        .unwrap_or(0)
}

/// Lift a stored `tax-trades/v1` capture into the engine's typed rows.
/// `None` only when the JSON is not a correctly-tagged capture at all (an
/// impostor file). A *tagged* capture always lifts to a `ProviderTrades`: the
/// reader dispatches on each stored source's **own schema key** (the capture
/// is self-describing, so this works even for a provider no longer in the
/// registry), and a payload under a schema it has no lift for is COUNTED in
/// `unreadable_sources` — which the engine turns into a
/// `realized_unreadable_capture` warning — never a silent skip that would let
/// a new registry row's captures quietly vanish from the figure. Row lifting
/// is mechanical: a row that can't be lifted is counted
/// (`malformed_rows`/`non_trade_rows`) for the engine to name. The provider
/// emits newest-first; rows are reversed so the engine sees best-effort
/// chronological order.
pub fn provider_trades(snapshot: &Value) -> Option<ProviderTrades> {
    if snapshot.get("schema").and_then(Value::as_str) != Some(TRADES_SCHEMA) {
        return None;
    }
    let provider = snapshot
        .get("provider")
        .and_then(Value::as_str)?
        .to_string();
    let sources = snapshot.get("sources").and_then(Value::as_object)?;
    let mut pt = ProviderTrades {
        provider,
        as_of: capture_as_of(snapshot),
        ..ProviderTrades::default()
    };
    // The provider's account-tax stamp, shared with its positions capture.
    let accounts = source_for(&pt.provider).and_then(|s| s.account);
    // The default account's numbers, from any row of any feed that marks it.
    // A feed whose rows do not carry the mark (rhd's ACATS listing before
    // robinhood-cli #18) still names the number; the engine's
    // `split_accounts` alone decides that such a row is the default book's.
    let defaults: std::collections::BTreeSet<String> = accounts
        .map(|a| {
            sources
                .values()
                .filter_map(|dto| dto.get("items").and_then(Value::as_array))
                .flatten()
                .filter_map(|row| a.tag_of(row))
                .filter(|tag| tag.default)
                .filter_map(|tag| tag.number)
                .collect()
        })
        .unwrap_or_default();
    pt.default_accounts = defaults.clone();
    // What the rows' tags say of each account, for its book's label.
    if let Some(a) = accounts {
        for tag in sources
            .values()
            .filter_map(|dto| dto.get("items").and_then(Value::as_array))
            .flatten()
            .filter_map(|row| a.tag_of(row))
        {
            if let Some(number) = tag.number {
                pt.account_facts
                    .entry(number)
                    .or_default()
                    .merge(&crate::accounts::AccountFacts {
                        kind: Some(tag.kind),
                        default: tag.default,
                        ..Default::default()
                    });
            }
        }
    }
    let mut caveats: Vec<String> = Vec::new();
    // The option legs of exercises and assignments, and the share legs a
    // feed posts for them as trades of their own: joined once every row
    // is read.
    let mut events: Vec<usize> = Vec::new();
    let mut share_legs: Vec<usize> = Vec::new();
    let mut unclassed_deliveries = 0usize;
    // A feed the registry declares that the capture lacks was registered
    // after the capture was taken: its rows are absent from the figure, so
    // the gap is named rather than read as "nothing happened".
    if let Some(src) = source_for(&pt.provider) {
        for command in src.commands {
            if !sources.contains_key(command.schema) {
                pt.missing_feeds.push(command.schema.to_string());
                caveats.push(format!(
                    "the stored capture predates its {} feed — re-run `tax pull` with a \
                     current `{}` to fetch it",
                    command.schema, pt.provider
                ));
            } else if stored_revision(snapshot, command.schema) < command.revision {
                // Taken at an older shape of the feed: rows the current read
                // asks for (fid's deliveries) are absent, not "none happened".
                pt.missing_feeds.push(format!(
                    "{} (revision {})",
                    command.schema, command.revision
                ));
                caveats.push(format!(
                    "the stored capture took its {} feed at an older shape (before revision \
                     {}), so rows the current read carries are absent — re-run `tax pull \
                     --force` for that year with a current `{}`",
                    command.schema, command.revision, pt.provider
                ));
            }
        }
        pt.missing_feeds.sort();
    }
    for (schema, dto) in sources {
        // The CLI's own word that this feed may be incomplete (a short
        // transaction walk): carried to every screen reading these rows.
        pt.feed_warnings.extend(crate::feed_warning::of(dto));
        let rows = dto.get("items").and_then(Value::as_array);
        // The reader comes from the REGISTRY row (provider + schema) — family
        // schema names are not provider-unique, so a schema-only table would
        // mis-read the next provider's rows under this one's contract. A
        // capture from a provider no longer registered falls back to the
        // provider-QUALIFIED legacy pairs below (still unambiguous), and a
        // payload with no reader stays a loud unreadable_sources count.
        let command = source_for(&pt.provider)
            .and_then(|src| src.commands.iter().find(|c| c.schema == schema.as_str()));
        let lift: Option<fn(&Value) -> Lifted> = command
            .map(|c| c.lift)
            .or_else(|| legacy_lift(&pt.provider, schema));
        let Some(lift) = lift else {
            pt.unreadable_sources += 1;
            continue;
        };
        // Whether this feed's read asks for deliveries: a delivery row it
        // serves with no `activity_type` then comes from a CLI that predates
        // the family's corporate-action words, and could be a split or an
        // expiry the figure cannot see.
        let asks_deliveries = command.is_some_and(|c| {
            (c.command)("", "")
                .iter()
                .any(|a| a == "RECEIVE_AND_DELIVER")
        });
        // The feed's registry-declared caveat rides with its reader — the
        // adapter that owns a gap names it; the engine stays agnostic.
        if let Some(c) = command.and_then(|c| c.caveat) {
            caveats.push(c.to_string());
        }
        for row in rows.into_iter().flatten().rev() {
            // The row's account, by its tag, and the account's tax status,
            // by the provider's stamp: a tax-advantaged, unstamped or
            // other-registration account's rows are no taxable trade of
            // the household's, and every other account keeps its own book.
            let tag = accounts.and_then(|a| a.tag_of(row));
            let kind = || {
                tag.as_ref()
                    .map_or_else(|| "unknown".to_string(), |t| t.kind.clone())
            };
            let book = tag.as_ref().and_then(|t| t.book());
            let tagged = |mut t: Trade| {
                t.account = book.clone();
                t
            };
            // A retirement or unstamped account's purchase can still wash a
            // taxable account's loss (Rev. Rul. 2008-5; an unstamped one may
            // be the household's), so its trades are kept off the books for
            // the harvest look-back and the realized wash pass. Whose
            // acquisition a retirement account's purchase is comes from its
            // registration (a minor's IRA is the child's): the pass applies
            // the household's and names the rest.
            //
            // A 529's rows are neither: its trades realize nothing (§ 529(c)(1))
            // and its purchases are no acquisition of the owner's of stock or
            // securities for § 1091 — the owner holds an interest in the
            // state's trust (a municipal fund security), the trust holds the
            // fund shares, and the owner cannot direct its investments more
            // than twice a year (§ 529(b)(4)). tax-cli's call, made because no
            // ruling extends Rev. Rul. 2008-5 past an IRA the taxpayer owns
            // and directs; docs/estimation.md "529 plans" has the reasoning.
            // They are counted, and never a wash replacement.
            let wash_only = match accounts.map(|a| ((a.tax)(row), a.owner)) {
                Some((AccountTax::Education529, _)) => {
                    *pt.education_rows.entry(kind()).or_default() += 1;
                    continue;
                }
                Some((AccountTax::Retirement, owner)) => {
                    *pt.sheltered_rows.entry(kind()).or_default() += 1;
                    Some((true, owner(row)))
                }
                Some((AccountTax::Unstamped, _)) => {
                    *pt.unstamped_rows.entry(kind()).or_default() += 1;
                    Some((false, WashOwner::Unknown(kind())))
                }
                Some((AccountTax::NotHousehold(registration), _)) => {
                    *pt.other_registration_rows.entry(registration).or_default() += 1;
                    continue;
                }
                _ => None,
            };
            if let Some((retirement, owner)) = wash_only {
                let kept = |t: Trade| WashOnlyTrade {
                    trade: tagged(t),
                    retirement,
                    owner: owner.clone(),
                };
                match lift(row) {
                    Lifted::Trade(t) | Lifted::OptionEvent(t) | Lifted::ShareLeg(t) => {
                        pt.wash_only.push(kept(t))
                    }
                    Lifted::Legs { trades, .. } => {
                        pt.wash_only.extend(trades.into_iter().map(kept))
                    }
                    _ => {}
                }
                continue;
            }
            match lift(row) {
                Lifted::Trade(t) => pt.trades.push(tagged(t)),
                Lifted::OptionEvent(t) => {
                    events.push(pt.trades.len());
                    pt.trades.push(tagged(t));
                }
                Lifted::ShareLeg(t) => {
                    share_legs.push(pt.trades.len());
                    pt.trades.push(tagged(t));
                }
                Lifted::TransferFee {
                    date,
                    amount,
                    reference,
                } => pt
                    .transfer_fees
                    .push(crate::estimate::realized::TransferFee {
                        provider: pt.provider.clone(),
                        date,
                        amount,
                        reference,
                    }),
                Lifted::NonTrade => {
                    let unclassed = asks_deliveries
                        && row.get("type").and_then(Value::as_str) == Some("RECEIVE_AND_DELIVER")
                        && row.get("activity_type").and_then(Value::as_str).is_none();
                    if unclassed {
                        unclassed_deliveries += 1;
                    }
                    pt.non_trade_rows += 1;
                    pt.section_1256_non_trade
                        .extend(lift::non_trade_section_1256(row));
                }
                Lifted::Malformed => pt.malformed_rows += 1,
                Lifted::Unexecuted => pt.unexecuted_rows += 1,
                Lifted::UnknownState => pt.unknown_state_rows += 1,
                Lifted::Unidentified(cash) => {
                    pt.unidentified.rows += 1;
                    pt.unidentified.cash += cash;
                }
                Lifted::Legs { trades, estimated } => {
                    pt.trades.extend(trades.into_iter().map(tagged));
                    if let Some(estimate) = estimated {
                        let tally = pt.leg_estimates.entry(estimate.cause).or_default();
                        tally.orders += 1;
                        tally.premium += estimate.premium.abs();
                        // The adapter that owns the rule names it.
                        pt.leg_estimate_note = command
                            .and_then(|c| c.leg_estimate_note)
                            .map(str::to_string);
                    }
                }
            }
        }
    }
    if unclassed_deliveries > 0 {
        caveats.push(format!(
            "{unclassed_deliveries} delivery row(s) carry no `activity_type`, so a split or \
             option expiry among them is not applied — update `{}` and re-run `tax pull \
             --force` for that year",
            pt.provider
        ));
    }
    let unjoined = join_option_events(&mut pt.trades, &events, &share_legs);
    if unjoined > 0 {
        caveats.push(format!(
            "{unjoined} exercise or assignment row(s) matched no single share leg of the same \
             day (none, or several alike), so each closed its option at its own cash and any \
             share leg stayed a plain trade: the premium is an option gain or loss rather than \
             part of the shares' basis or proceeds — check them against the broker's records \
             (a cash-settled contract has no share leg)"
        ));
    }
    if !caveats.is_empty() {
        pt.caveat = Some(caveats.join("; "));
    }
    Some(pt)
}

/// Join each exercise or assignment's option leg (`events`) to its share
/// leg (`share_legs`), both indices into `trades`: the share leg of the
/// same day and account, in the contract's underlying, the one moving the
/// contracts' standard 100 shares each first. The share leg becomes the
/// event's [`Delivery`] (Pub 550, "Options": the premium moves into the
/// shares' basis or the amount realized on them) and leaves the list. A
/// share leg with no option leg stays a plain trade; an option leg with no
/// share leg closes at its own cash, as a cash-settled event does. Returns
/// the events left unjoined, which the reader names.
///
/// [`Delivery`]: crate::estimate::realized::Delivery
pub(crate) fn join_option_events(
    trades: &mut Vec<Trade>,
    events: &[usize],
    share_legs: &[usize],
) -> usize {
    let mut free: Vec<usize> = share_legs.to_vec();
    let mut joined: Vec<usize> = Vec::new();
    let mut unjoined = 0usize;
    for &e in events {
        let event = &trades[e];
        let root = event.symbol.split_whitespace().next().unwrap_or_default();
        // The way the shares move: a call assigned or a put exercised
        // delivers them (a sale), a put assigned or a call exercised takes
        // them in (a purchase). An assignment closes a written contract,
        // whose closing quantity is positive.
        let assigned = event.quantity > 0;
        let shares_in = occ_put_call(&event.symbol).map(|call| call != assigned);
        let candidates: Vec<usize> = free
            .iter()
            .copied()
            .filter(|&l| {
                let leg = &trades[l];
                leg.date == event.date
                    && leg.account == event.account
                    && leg.symbol == root
                    && shares_in.is_none_or(|inward| (leg.quantity > 0) == inward)
            })
            .collect();
        let standard = event.quantity.saturating_abs().saturating_mul(100);
        let exact: Vec<usize> = candidates
            .iter()
            .copied()
            .filter(|&l| trades[l].quantity.saturating_abs() == standard)
            .collect();
        let chosen = match exact.as_slice() {
            // The one leg moving 100 shares a contract.
            [l] => Some(*l),
            // Several: the one priced at the strike, within 1%, and strictly
            // nearer than the next; else none.
            [_, _, ..] => occ_strike_cents(&event.symbol).and_then(|cents| {
                let off = |l: usize| {
                    let shares = i128::from(trades[l].quantity.saturating_abs());
                    let expected = i128::from(cents) * shares / 1_000_000;
                    let cash = i128::from(trades[l].net_amount.cents().saturating_abs());
                    ((cash - expected).abs(), expected)
                };
                let mut ranked: Vec<(i128, i128, usize)> = exact
                    .iter()
                    .map(|&l| {
                        let (gap, expected) = off(l);
                        (gap, expected, l)
                    })
                    .collect();
                ranked.sort();
                let (gap, expected, l) = ranked[0];
                let close = gap * 100 <= expected;
                let alone = ranked[1].0 > gap;
                (close && alone).then_some(l)
            }),
            // None moves 100 a contract (an adjusted contract): the day's
            // only candidate.
            [] => (candidates.len() == 1).then(|| candidates[0]),
        };
        // Never a guess: an unjoined event closes at its own cash, its share
        // leg stays a plain trade, and the capture's caveat counts it.
        let Some(l) = chosen else {
            unjoined += 1;
            continue;
        };
        free.retain(|&x| x != l);
        let leg = &trades[l];
        let delivery = crate::estimate::realized::Delivery {
            symbol: leg.symbol.clone(),
            quantity: leg.quantity,
            net_amount: leg.net_amount,
        };
        trades[e].delivery = Some(delivery);
        joined.push(l);
    }
    joined.sort_unstable();
    for l in joined.into_iter().rev() {
        trades.remove(l);
    }
    unjoined
}

/// Whether an OCC symbol is a call (`true`) or a put, from the letter
/// before its eight strike digits.
fn occ_put_call(symbol: &str) -> Option<bool> {
    match symbol
        .len()
        .checked_sub(9)
        .and_then(|i| symbol.get(i..i + 1))
    {
        Some("C") => Some(true),
        Some("P") => Some(false),
        _ => None,
    }
}

/// An OCC symbol's strike in cents (its last eight digits are thousandths
/// of a dollar).
fn occ_strike_cents(symbol: &str) -> Option<i64> {
    let tail = symbol.get(symbol.len().checked_sub(8)?..)?;
    let thousandths: i64 = tail.parse().ok()?;
    Some(thousandths / 10)
}

#[cfg(test)]
mod tests {

    use super::*;
    use crate::drive::Backend;
    use crate::estimate::amount::Amount;
    use crate::estimate::realized::Effect;

    fn store_at(dir: &std::path::Path) -> Store {
        Store::new(Backend::Mount(dir.to_path_buf()))
    }

    /// A synthetic `brokerage-transaction-list/v1` — the shape `schw
    /// transactions list --json` answers (newest first), every value an
    /// obvious dummy.
    fn txn_list() -> Value {
        json!({
            "schema": "brokerage-transaction-list/v1",
            "items": [
                { "id": "222", "date": "2026-08-19", "type": "TRADE",
                  "symbol": "QQQ  260819C00500000", "quantity": "-400", "price": "101.0000",
                  "net_amount": { "amount": "40400.00", "currency": "USD" },
                  "position_effect": "CLOSING", "status": "VALID", "order_id": "9002",
                  "items": [ { "amount": "-400", "asset_type": "OPTION", "cost": "40400.00" } ] },
                { "id": "221", "date": "2026-08-19", "type": "TRADE",
                  "symbol": "QQQ  260819C00500000", "quantity": "400", "price": "100.0000",
                  "net_amount": { "amount": "-40000.00", "currency": "USD" },
                  "position_effect": "OPENING", "status": "VALID", "order_id": "9001",
                  "items": [] },
                { "id": "150", "date": "2026-07-01", "type": "DIVIDEND_OR_INTEREST",
                  "net_amount": { "amount": "12.34", "currency": "USD" } },
                { "id": "149", "date": "2026-06-30", "type": "TRADE",
                  "symbol": "XYZ", "quantity": "5",
                  "net_amount": { "amount": "-500.00", "currency": "USD" },
                  "position_effect": "SOMETHING_ELSE", "status": "VALID" }
            ]
        })
    }

    #[test]
    fn schwab_is_registered_with_a_window_pinned_command() {
        // Every broker on the brokerage profile reads the one TRADE-typed
        // feed, sequentially; only the account reading differs.
        for cli in ["schw", "etrd", "fid"] {
            let deliveries = cli == "fid";
            let s = source_for(cli).unwrap_or_else(|| panic!("{cli} is in the registry"));
            assert_eq!(s.commands.len(), 1, "{cli}");
            assert_eq!(s.commands[0].schema, "brokerage-transaction-list/v1");
            // The response-scoped fields the union fold removes are declared
            // on the registry row (per-schema knowledge lives with the schema).
            assert_eq!(s.commands[0].per_response_fields, ["next_cursor", "total"]);
            assert_eq!(s.fetch, FetchStrategy::SingleRead);
            assert_eq!(s.window_concurrency, 1);
            // The window is pinned on BOTH ends, so a capture cannot bleed
            // outside its tax year.
            assert_eq!(
                (s.commands[0].command)("2026-03-01", "2026-03-31"),
                vec![
                    "transactions",
                    "list",
                    "--since",
                    "2026-03-01",
                    "--until",
                    "2026-03-31",
                    "--type",
                    "TRADE",
                ]
                .into_iter()
                .chain(if deliveries {
                    vec!["--type", "RECEIVE_AND_DELIVER"]
                } else {
                    vec![]
                })
                .chain(["--json"])
                .collect::<Vec<_>>()
            );
            // fid's feed took its deliveries at revision 1, so a month stored
            // from the TRADE-only read is read again.
            assert_eq!(s.commands[0].revision, u32::from(deliveries), "{cli}");
        }
        // schw's rows name no account; etrd's and fid's tag every row.
        assert!(source_for("schw").unwrap().account.is_none());
        assert!(source_for("etrd").unwrap().account.is_some());
        assert!(source_for("fid").unwrap().account.is_some());
        // A provider with no transaction feed is simply not a source.
        assert!(source_for("nlnt").is_none());
        // Robinhood joined once its feeds carried realized data (robinhood-cli
        // PRs #9/#10): TWO commands — equities and options are separate
        // endpoints — each stored under its own schema, single-read (the
        // options feed pages for minutes on a heavy account).
        let rhd = source_for("rhd").expect("rhd is in the registry");
        assert_eq!(rhd.fetch, FetchStrategy::SingleRead);
        assert_eq!(rhd.commands.len(), 4);
        assert_eq!(rhd.commands[0].schema, "transaction-list/v1");
        assert_eq!(
            (rhd.commands[0].command)("2026-01-01", "2026-08-31"),
            vec![
                "transactions",
                "list",
                "--since",
                "2026-01-01",
                "--until",
                "2026-08-31",
                "--all-accounts",
                "--json"
            ]
        );
        assert_eq!(rhd.commands[1].schema, "option-order-list/v1");
        assert_eq!(
            (rhd.commands[1].command)("2026-01-01", "2026-08-31"),
            vec![
                "transactions",
                "options",
                "--since",
                "2026-01-01",
                "--until",
                "2026-08-31",
                "--executions",
                "--all-accounts",
                "--json"
            ]
        );
        // The option-events feed (P61).
        assert_eq!(rhd.commands[2].schema, "option-event-list/v1");
        assert_eq!(
            (rhd.commands[2].command)("2026-01-01", "2026-08-31"),
            vec![
                "transactions",
                "option-events",
                "--since",
                "2026-01-01",
                "--until",
                "2026-08-31",
                "--all-accounts",
                "--json"
            ]
        );
        // Every account: the rows carry their tag, read through the stamp.
        assert!(
            rhd.account.is_some(),
            "rhd tags its rows with their account"
        );
        assert!(source_for("schw").unwrap().account.is_none());
        // The trades and positions registries read a provider's accounts the
        // same way: a provider tagging one feed and not the other would
        // check every account's lots against the default account's holdings.
        for trade in TRADE_SOURCES {
            let position = crate::positions::source_for(trade.source_cli).and_then(|p| p.account);
            let tagging = |s: Option<crate::stamps::AccountStamp>| s.and_then(|s| s.tag);
            assert_eq!(
                tagging(trade.account).is_some(),
                tagging(position).is_some(),
                "{}: account tags",
                trade.source_cli
            );
            if let (Some(t), Some(p)) = (trade.account, position) {
                if let (Some(tt), Some(pt)) = (t.tag, p.tag) {
                    assert!(
                        std::ptr::fn_addr_eq(tt, pt),
                        "{}: one account-tag reader",
                        trade.source_cli
                    );
                }
                assert!(
                    std::ptr::fn_addr_eq(t.tax, p.tax),
                    "{}: one account-tax stamp",
                    trade.source_cli
                );
            }
        }
        // The ACATS transfers feed: linked to the other broker's side.
        assert_eq!(rhd.commands[3].schema, RHD_ACATS_SCHEMA);
        assert_eq!(
            (rhd.commands[3].command)("2026-01-01", "2026-08-31"),
            vec![
                "transfers",
                "acats",
                "--since",
                "2026-01-01",
                "--until",
                "2026-08-31",
                "--json"
            ]
        );
    }

    /// The month windows: inclusive calendar-month bounds — including a leap
    /// February — with months that start after `as_of` skipped (nothing to
    /// fetch from a month that hasn't begun).
    #[test]
    fn month_windows_have_calendar_bounds_and_stop_at_as_of() {
        // A completed year seen from the next: all 12 windows, exact bounds.
        let full = month_windows(2026, "2027-04-15");
        assert_eq!(full.len(), 12);
        assert_eq!(full[0], ("2026-01-01".into(), "2026-01-31".into()));
        assert_eq!(full[1], ("2026-02-01".into(), "2026-02-28".into()));
        assert_eq!(full[3], ("2026-04-01".into(), "2026-04-30".into()));
        assert_eq!(full[11], ("2026-12-01".into(), "2026-12-31".into()));
        // A leap-year February runs through the 29th.
        let leap = month_windows(2024, "2025-01-01");
        assert_eq!(leap[1], ("2024-02-01".into(), "2024-02-29".into()));
        // Mid-year: months that haven't started are skipped; the month
        // containing as_of still runs to its calendar end (a future `until`
        // is harmless — there is nothing there yet).
        let ytd = month_windows(2026, "2026-08-24");
        assert_eq!(ytd.len(), 8);
        assert_eq!(ytd[7], ("2026-08-01".into(), "2026-08-31".into()));
        // A month boundary: on the 1st the new month's window runs.
        assert_eq!(month_windows(2026, "2026-02-01").len(), 2);
        // A future year has no windows at all.
        assert!(month_windows(2027, "2026-08-24").is_empty());
    }

    #[test]
    fn paths_are_year_dir_then_provider() {
        assert_eq!(rel(2026, "schw"), "trades/2026/schw.json");
    }

    #[test]
    fn assemble_stores_the_provider_dto_verbatim_under_its_schema() {
        let snap = assemble(
            "schw",
            2026,
            "2026-08-24",
            &[("brokerage-transaction-list/v1", txn_list())],
            &[],
        );
        assert_eq!(snap["schema"], TRADES_SCHEMA);
        assert_eq!(snap["provider"], "schw");
        assert_eq!(snap["year"], 2026);
        assert_eq!(snap["as_of"], "2026-08-24");
        assert_eq!(
            snap["sources"]["brokerage-transaction-list/v1"]["items"][0]["id"],
            "222"
        );
        // Money survives verbatim as string-decimal — never a float.
        assert_eq!(
            snap["sources"]["brokerage-transaction-list/v1"]["items"][0]["net_amount"]["amount"],
            "40400.00"
        );
    }

    #[test]
    fn provider_trades_lifts_rows_reversed_and_counts_the_rest() {
        let snap = assemble(
            "schw",
            2026,
            "2026-08-24",
            &[("brokerage-transaction-list/v1", txn_list())],
            &[],
        );
        let pt = provider_trades(&snap).expect("a tagged capture lifts");
        assert_eq!(pt.provider, "schw");
        // Two TRADE rows lift; the newest-first feed is reversed so the
        // OPENING (older id) comes first.
        assert_eq!(pt.trades.len(), 2);
        assert_eq!(pt.trades[0].effect, Effect::Opening);
        assert_eq!(pt.trades[0].quantity, 400_000_000);
        assert_eq!(pt.trades[1].effect, Effect::Closing);
        assert_eq!(pt.trades[1].net_amount, Amount::parse("40400.00").unwrap());
        assert!(pt.trades[1].valid);
        // The dividend is a non-trade; the unknown position_effect is malformed.
        assert_eq!(pt.non_trade_rows, 1);
        assert_eq!(pt.malformed_rows, 1);
    }

    #[test]
    fn a_non_capture_json_is_not_lifted() {
        assert!(provider_trades(&json!({ "provider": "schw", "note": "hi" })).is_none());
        assert!(
            provider_trades(&json!({ "schema": "tax-position/v1", "provider": "x" })).is_none()
        );
    }

    /// A correctly-tagged capture whose payload sits under a schema this build
    /// has no lift for (a future provider, a newer capture shape) must read
    /// back LOUD — counted as an unreadable source, not dropped like an
    /// impostor file. This is what keeps "add a registry row" from silently
    /// zeroing that provider out of the realized figure.
    #[test]
    fn an_unknown_source_schema_is_counted_not_silently_dropped() {
        let snap = assemble(
            "futurebroker",
            2026,
            "2026-08-24",
            &[(
                "some-newer-transactions/v2",
                json!({ "schema": "some-newer-transactions/v2", "rows": [] }),
            )],
            &[],
        );
        let pt = provider_trades(&snap).expect("a tagged capture always lifts");
        assert_eq!(pt.provider, "futurebroker");
        assert!(pt.trades.is_empty());
        assert_eq!(pt.unreadable_sources, 1);
        // …and the engine names it.
        let r = crate::estimate::realized::compute(&[pt], "2026-12-31");
        assert!(r
            .warnings
            .iter()
            .any(|w| w.code == "realized_unreadable_capture"));
    }

    /// § 1256 detection end to end over stored captures: a schw OCC index
    /// option (padded root) lifts to the canonical key the engine
    /// recognizes, an ETF option does not, and NON-trade expiry rows on index
    /// options (a schw RECEIVE_AND_DELIVER, an alp OPEXP activity) still
    /// reach the detection through the lift's non-trade path.
    #[test]
    fn section_1256_instruments_are_detected_from_trade_and_non_trade_rows() {
        let schw_row = |symbol: &str, qty: &str, net: &str, effect: &str| {
            json!({ "date": "2026-03-02", "type": "TRADE", "status": "VALID",
                    "symbol": symbol, "quantity": qty, "position_effect": effect,
                    "net_amount": { "amount": net, "currency": "USD" } })
        };
        let schw = assemble(
            "schw",
            2026,
            "2026-08-24",
            &[(
                "brokerage-transaction-list/v1",
                json!({ "schema": "brokerage-transaction-list/v1", "items": [
                    schw_row("SPXW  261218C05000000", "-1", "900.00", "CLOSING"),
                    schw_row("SPXW  261218C05000000", "1", "-400.00", "OPENING"),
                    schw_row("SPY   261218C00500000", "1", "-100.00", "OPENING"),
                    { "date": "2026-02-20", "type": "RECEIVE_AND_DELIVER",
                      "symbol": "XSP   260220P00400000" },
                ] }),
            )],
            &[],
        );
        let alp = assemble(
            "alp",
            2026,
            "2026-08-24",
            &[(
                "transaction-list/v1",
                json!({ "schema": "transaction-list/v1", "items": [
                    { "id": "a9", "activity_type": "OPEXP", "date": "2026-01-16",
                      "symbol": "SPX260116C05000000", "qty": "1" },
                    { "id": "a10", "activity_type": "OPEXP", "date": "2026-01-16",
                      "symbol": "SPXL260116C00100000", "qty": "1" },
                ] }),
            )],
            &[],
        );
        let all: Vec<_> = [alp, schw].iter().filter_map(provider_trades).collect();
        let r = crate::estimate::realized::compute(&all, "2026-09-01");
        let got: Vec<(&str, &str, usize, usize)> = r
            .section_1256
            .instruments
            .iter()
            .map(|i| {
                (
                    i.provider.as_str(),
                    i.root.as_str(),
                    i.trade_rows,
                    i.non_trade_rows,
                )
            })
            .collect();
        assert_eq!(
            got,
            vec![
                ("alp", "SPX", 0, 1),
                ("schw", "SPXW", 2, 0),
                ("schw", "XSP", 0, 1)
            ]
        );
        assert_eq!(
            r.section_1256.matched_pl,
            crate::estimate::amount::Amount::parse("500.00").unwrap()
        );
        assert_eq!(
            r.section_1256.open_lots, 0,
            "the SPY lot is an equity option, not § 1256"
        );
        assert!(r.warnings.iter().any(|w| w.code == "realized_section_1256"));
    }

    /// The wash identities end to end over a stored capture: the lifts'
    /// canonical option keys (`ROOT YYYY-MM-DD call|put STRIKE`) are what the
    /// engine's identity classes parse. A stock loss followed by a call on
    /// it washes under the default reading (Pub 550: "a contract or option
    /// to buy"); a call loss followed by another strike's call washes only
    /// under the broad one.
    #[test]
    fn lifted_option_keys_drive_both_wash_identities() {
        use crate::estimate::amount::Amount;
        use crate::estimate::realized::{compute, compute_with, WashIdentity};
        let row = |date: &str, symbol: &str, qty: &str, net: &str, effect: &str| {
            json!({ "date": date, "type": "TRADE", "status": "VALID",
                    "symbol": symbol, "quantity": qty, "position_effect": effect,
                    "net_amount": { "amount": net, "currency": "USD" } })
        };
        // The feed is newest-first; the lift reverses it.
        let schw = assemble(
            "schw",
            2026,
            "2026-06-30",
            &[(
                "brokerage-transaction-list/v1",
                json!({ "schema": "brokerage-transaction-list/v1", "items": [
                    row("2026-05-20", "WSHX  261218C00025000", "1", "-90.00", "OPENING"),
                    row("2026-05-11", "WSHX", "-100", "2000.00", "CLOSING"),
                    row("2026-05-01", "WSHX", "100", "-2300.00", "OPENING"),
                    row("2026-04-20", "WSHY  261218C00055000", "1", "-150.00", "OPENING"),
                    row("2026-04-10", "WSHY  261218C00050000", "-1", "120.00", "CLOSING"),
                    row("2026-04-01", "WSHY  261218C00050000", "1", "-320.00", "OPENING"),
                ] }),
            )],
            &[],
        );
        let all: Vec<_> = [schw].iter().filter_map(provider_trades).collect();
        let money = |s: &str| Amount::parse(s).unwrap();
        // Default: the WSHX stock loss (300) rides into the WSHX call; the
        // WSHY 50-strike loss (200) has no exact replacement.
        let exact = compute(&all, "2026-06-30");
        assert_eq!(exact.wash_sales.disallowed_total, money("300.00"));
        assert_eq!(exact.wash_sales.broad.disallowed_total, money("500.00"));
        // Broad: the 55-strike call replaces the 50-strike one too.
        let broad = compute_with(&all, "2026-06-30", WashIdentity::Broad);
        assert_eq!(broad.wash_sales.disallowed_total, money("500.00"));
        assert_eq!(broad.short_term, Amount::ZERO);
    }

    /// Month windows lifted into assembly `WindowSpan`s (each fetched on
    /// `fetched`) — the shape a real capture records.
    fn spans(year: u16, through: &str, fetched: &str) -> Vec<WindowSpan> {
        month_windows(year, through)
            .into_iter()
            .map(|(since, until)| WindowSpan {
                since,
                until,
                fetched: fetched.to_string(),
                warnings: Vec::new(),
            })
            .collect()
    }

    /// `capture_as_of` is the envelope `as_of` even when completed months
    /// were reused from an older read; only a capture with no envelope date
    /// falls back to its oldest window read.
    #[test]
    fn capture_as_of_is_the_envelope_date_not_a_reused_window_read() {
        let source = source_for("schw").unwrap();
        let mut spans = spans(2026, "2026-02-28", "2026-08-24");
        spans[0].fetched = "2026-07-01".into(); // January last fetched weeks ago
        let snap = assemble(
            "schw",
            2026,
            "2026-08-24",
            &[(
                source.commands[0].schema,
                json!({ "schema": source.commands[0].schema, "items": [] }),
            )],
            &spans,
        );
        assert_eq!(
            capture_as_of(&snap).as_deref(),
            Some("2026-08-24"),
            "a reused completed month does not age the capture"
        );
        assert_eq!(
            provider_trades(&snap).unwrap().as_of.as_deref(),
            Some("2026-08-24"),
            "the lifted trades carry their capture's date"
        );
        let mut no_envelope = snap.clone();
        no_envelope.as_object_mut().unwrap().remove("as_of");
        assert_eq!(capture_as_of(&no_envelope).as_deref(), Some("2026-07-01"));
        // No window record (hand-assembled): the envelope as_of.
        let plain = assemble(
            "schw",
            2026,
            "2026-08-01",
            &[(
                source.commands[0].schema,
                json!({ "schema": source.commands[0].schema, "items": [] }),
            )],
            &[],
        );
        assert_eq!(capture_as_of(&plain).as_deref(), Some("2026-08-01"));
    }

    /// A synthetic rhd two-feed capture: an equity round trip (+248 after
    /// fees), a single-leg option round trip (+300), an expired-unclosed
    /// short call (+150 unresolved), a roll with no executions (+25 on its
    /// new short call, which expires unresolved), a cancelled
    /// equity order and a stateless one. All values obvious dummies.
    fn rhd_capture() -> Value {
        let equities = json!({
            "schema": "transaction-list/v1",
            "items": [
                { "id": "e3", "date": "2026-03-09T14:00:00Z", "symbol": "XYZR",
                  "side": "sell", "cumulative_quantity": "10.00000000",
                  "executed_notional": { "amount": "1250.00", "currency": "USD" },
                  "fees": { "amount": "1.00", "currency": "USD" }, "state": "filled" },
                { "id": "e2", "date": "2026-03-05", "symbol": "XYZR", "side": "sell",
                  "quantity": "5.00000000", "state": "cancelled" },
                { "id": "e1", "date": "2026-03-02", "symbol": "XYZR", "side": "buy",
                  "cumulative_quantity": "10.00000000",
                  "executed_notional": { "amount": "1000.00", "currency": "USD" },
                  "fees": { "amount": "1.00", "currency": "USD" }, "state": "filled" },
                { "id": "e0", "date": "2026-02-27", "symbol": "XYZR", "side": "buy",
                  "cumulative_quantity": "1.00000000",
                  "executed_notional": { "amount": "100.00", "currency": "USD" } }
            ]
        });
        let options = json!({
            "schema": "option-order-list/v1",
            "items": [
                { "id": "o4", "date": "2026-06-15T10:00:00Z", "symbol": "UND",
                  "state": "filled", "direction": "credit", "quantity": "1.00000",
                  "processed_premium": { "amount": "25.00", "currency": "USD" },
                  "legs": [
                    { "side": "buy", "position_effect": "close", "option_type": "call",
                      "strike_price": { "amount": "55.00", "currency": "USD" },
                      "expiration_date": "2026-07-17", "ratio_quantity": 1 },
                    { "side": "sell", "position_effect": "open", "option_type": "call",
                      "strike_price": { "amount": "60.00", "currency": "USD" },
                      "expiration_date": "2026-08-21", "ratio_quantity": 1 }
                  ] },
                { "id": "o3", "date": "2026-05-10", "symbol": "UND", "state": "filled",
                  "direction": "debit", "quantity": "2.00000",
                  "processed_premium": { "amount": "-200.00", "currency": "USD" },
                  "closing_strategy": "short_call",
                  "legs": [
                    { "side": "buy", "position_effect": "close", "option_type": "call",
                      "strike_price": { "amount": "100.00", "currency": "USD" },
                      "expiration_date": "2026-09-18", "ratio_quantity": 1 }
                  ] },
                { "id": "o2", "date": "2026-05-01", "symbol": "UND", "state": "filled",
                  "direction": "credit", "quantity": "2.00000",
                  "processed_premium": { "amount": "500.00", "currency": "USD" },
                  "opening_strategy": "short_call",
                  "legs": [
                    { "side": "sell", "position_effect": "open", "option_type": "call",
                      "strike_price": { "amount": "100.00", "currency": "USD" },
                      "expiration_date": "2026-09-18", "ratio_quantity": 1 }
                  ] },
                { "id": "o1", "date": "2026-02-01", "symbol": "UND", "state": "filled",
                  "direction": "credit", "quantity": "1.00000",
                  "processed_premium": { "amount": "150.00", "currency": "USD" },
                  "opening_strategy": "short_call",
                  "legs": [
                    { "side": "sell", "position_effect": "open", "option_type": "call",
                      "strike_price": { "amount": "50.00", "currency": "USD" },
                      "expiration_date": "2026-02-20", "ratio_quantity": 1 }
                  ] }
            ]
        });
        assemble(
            "rhd",
            2026,
            "2026-08-24",
            &[
                ("transaction-list/v1", equities),
                ("option-order-list/v1", options),
            ],
            &[],
        )
    }

    /// Executed equity rows the CLI could not resolve a symbol for are left
    /// out of the pairing but never silently: the warning names the
    /// provider, their count and their net cash. A cancelled row with no
    /// symbol executed nothing and is not counted.
    #[test]
    fn rhd_rows_without_a_symbol_are_named_with_their_cash() {
        let id = "00000000-0000-4000-8000-000000000001";
        let equities = json!({
            "schema": "transaction-list/v1",
            "items": [
                { "id": "e3", "date": "2026-07-09", "instrument_id": id, "side": "sell",
                  "cumulative_quantity": "10.00000000", "state": "filled",
                  "executed_notional": { "amount": "1250.00", "currency": "USD" },
                  "fees": { "amount": "0.50", "currency": "USD" } },
                { "id": "e2", "date": "2026-07-09", "instrument_id": id, "side": "sell",
                  "quantity": "0", "state": "cancelled" },
                { "id": "e1", "date": "2026-07-09", "instrument_id": id, "side": "buy",
                  "cumulative_quantity": "10.00000000", "state": "filled",
                  "executed_notional": { "amount": "1000.00", "currency": "USD" } },
                { "id": "e0", "date": "2026-03-02", "symbol": "XYZR", "side": "buy",
                  "cumulative_quantity": "1.00000000", "state": "filled",
                  "executed_notional": { "amount": "100.00", "currency": "USD" } }
            ]
        });
        let snap = assemble(
            "rhd",
            2026,
            "2026-08-24",
            &[("transaction-list/v1", equities)],
            &[],
        );
        let pt = provider_trades(&snap).expect("a tagged capture lifts");
        assert_eq!(pt.trades.len(), 1);
        assert_eq!((pt.malformed_rows, pt.unexecuted_rows), (0, 1));
        assert_eq!(pt.unidentified.rows, 2);
        assert_eq!(pt.unidentified.cash, Amount::parse("249.50").unwrap());
        let r = crate::estimate::realized::compute(&[pt], "2026-08-24");
        let w = r
            .warnings
            .iter()
            .find(|w| w.code == "realized_unidentified_rows")
            .expect("the rows are named");
        assert!(
            w.message.contains("rhd: 2 row(s), net cash $249.50"),
            "{}",
            w.message
        );
        assert!(r
            .warnings
            .iter()
            .all(|w| w.code != "realized_malformed_rows"));
    }

    /// The rhd equity lift derives its cash flow (unsigned notional signed by
    /// side, fees subtracted), applies the state gate, and hands the engine
    /// inferable rows — the whole path through `provider_trades` + `compute`.
    #[test]
    fn rhd_capture_lifts_both_feeds_and_computes_hand_checked_figures() {
        let pt = provider_trades(&rhd_capture()).expect("a tagged capture lifts");
        assert_eq!(pt.provider, "rhd");
        // 2 filled equity rows + 4 option rows, the roll lifting as its two
        // legs: 2 equity + 5 option trades.
        assert_eq!(pt.trades.len(), 7);
        assert_eq!(pt.unexecuted_rows, 1, "the cancelled sell");
        assert_eq!(
            pt.unknown_state_rows, 1,
            "the stateless buy is NOT dropped silently"
        );
        // The roll carries no executions: its premium is apportioned by rule.
        let tally = pt.leg_estimates[&crate::estimate::realized::LegEstimateCause::NoFills];
        assert_eq!(tally.orders, 1, "the roll");
        assert_eq!(tally.premium, Amount::parse("25.00").unwrap());
        assert!(pt.leg_estimate_note.is_some(), "the adapter names its rule");

        let r = crate::estimate::realized::compute(&[pt], "2026-08-24");
        // Equities: −1001 + 1249 = 248; options round trip: +500 − 200 = 300.
        assert_eq!(r.short_term, Amount::parse("548.00").unwrap());
        // The expired short call (+150), and the roll's new short call, which
        // carries the roll's credit (+25) and expired with no event.
        assert_eq!(r.unresolved_options, Amount::parse("175.00").unwrap());
        assert_eq!(r.unresolved_option_lots, 2);
        // The roll's closing leg names a contract this capture never opened:
        // an unmatched close at no cash.
        assert_eq!(r.unmatched_closes, 1);
        assert_eq!(r.excluded_cash_flow, Amount::ZERO);
        assert_eq!(r.open_cost_basis, Amount::ZERO);
        assert_eq!(
            r.sign_violations, 0,
            "derived cash is lift-validated instead"
        );
        let codes: Vec<&str> = r.warnings.iter().map(|w| w.code.as_str()).collect();
        assert!(codes.contains(&"realized_unresolved_options"));
        assert!(codes.contains(&"realized_unknown_state"));
        assert!(codes.contains(&"realized_option_legs_estimated"));
        // The ADAPTER names the provider-specific gap; it rides the engine's
        // data-worded warning through the caveat channel.
        let unresolved = r
            .warnings
            .iter()
            .find(|w| w.code == "realized_unresolved_options")
            .unwrap();
        assert!(
            unresolved
                .message
                .contains("predates its option-event-list/v1 feed"),
            "{}",
            unresolved.message
        );
    }

    /// The three rhd feeds end to end (P61): a covered call written against
    /// shares bought through the equity feed, then assigned, and a long put
    /// that expired — both seen only by the events feed. 100 shares for
    /// 4,000; a call written for 150; assigned at 45 for 4,499.95 (net of
    /// fees) → +649.95. A put bought for 60 and expired → −60. Total
    /// +589.95, nothing open, nothing unresolved, and the Form 8949 rows
    /// reconcile with the engine to the cent.
    #[test]
    fn rhd_option_events_resolve_through_the_capture_and_the_8949_rows() {
        let money = |a: &str| json!({ "amount": a, "currency": "USD" });
        let equities = json!({ "schema": "transaction-list/v1", "items": [
            { "id": "e1", "date": "2026-01-10", "symbol": "UND", "side": "buy",
              "state": "filled", "cumulative_quantity": "100.00000000",
              "executed_notional": money("4000.00") }
        ] });
        let leg = |side: &str, opt_type: &str, strike: &str| {
            json!({ "side": side, "position_effect": "open", "option_type": opt_type,
                    "strike_price": money(strike), "expiration_date": "2026-04-17",
                    "ratio_quantity": 1 })
        };
        let options = json!({ "schema": "option-order-list/v1", "items": [
            { "id": "o2", "date": "2026-02-03", "symbol": "UND", "state": "filled",
              "direction": "debit", "quantity": "1", "processed_premium": money("-60.00"),
              "legs": [leg("buy", "put", "25.00")] },
            { "id": "o1", "date": "2026-02-02", "symbol": "UND", "state": "filled",
              "direction": "credit", "quantity": "1", "processed_premium": money("150.00"),
              "legs": [leg("sell", "call", "45.00")] }
        ] });
        let event = |id: &str, kind: &str, opt_type: &str, strike: &str| {
            json!({ "id": id, "date": "2026-04-17", "event_type": kind,
                    "state": "confirmed", "symbol": "UND", "option_type": opt_type,
                    "strike_price": money(strike), "expiration_date": "2026-04-17",
                    "quantity": "1", "deliveries": [] })
        };
        let mut assignment = event("v2", "assignment", "call", "45.00");
        assignment["direction"] = json!("credit");
        assignment["cash_amount"] = money("4499.95");
        assignment["deliveries"] = json!([
            { "symbol": "UND", "side": "sell", "quantity": "100", "price": money("45.00") }
        ]);
        let mut expiration = event("v1", "expiration", "put", "25.00");
        expiration["cash_amount"] = money("0.00");
        let events = json!({ "schema": "option-event-list/v1",
                             "items": [assignment, expiration] });
        let capture = assemble(
            "rhd",
            2026,
            "2026-08-24",
            &[
                ("transaction-list/v1", equities),
                ("option-order-list/v1", options),
                ("option-event-list/v1", events),
                (
                    RHD_ACATS_SCHEMA,
                    json!({ "schema": RHD_ACATS_SCHEMA, "items": [] }),
                ),
            ],
            &[],
        );
        let pt = provider_trades(&capture).expect("a tagged capture lifts");
        assert_eq!(pt.malformed_rows, 0);
        assert_eq!(pt.trades.len(), 5);
        assert!(pt.caveat.is_none(), "every registered feed is present");
        let book = crate::export::rows::build(&[pt], "2026-08-24");
        let r = &book.realized;
        assert_eq!(r.short_term, Amount::parse("589.95").unwrap());
        assert_eq!(r.unresolved_option_lots, 0);
        assert!(r.open_lots.is_empty(), "{:?}", r.open_lots);
        assert!(book.agrees(), "{}", book.reconciliation());
        assert_eq!(book.rows.len(), 2);
        assert_eq!(book.rows_gain, Amount::parse("589.95").unwrap());
        let shares = book.rows.iter().find(|row| row.symbol == "UND").unwrap();
        assert_eq!(shares.proceeds, Amount::parse("4649.95").unwrap());
        assert_eq!(shares.basis, Amount::parse("4000.00").unwrap());
        let put = book.rows.iter().find(|row| row.symbol != "UND").unwrap();
        assert_eq!(put.sold, "2026-04-17", "expired on its expiry date");
        assert_eq!(put.proceeds, Amount::ZERO);
        assert_eq!(put.basis, Amount::parse("60.00").unwrap());
    }

    /// Same-day round trips whose feed lists the close as the older row
    /// (rhd rows are date-only): each close waits for its opening, so the
    /// written call and the stock leave no lot open and no close unmatched.
    #[test]
    fn rhd_same_day_closes_listed_first_still_pair() {
        let leg = |side: &str, effect: &str| {
            json!([{ "side": side, "position_effect": effect, "option_type": "call",
                     "strike_price": { "amount": "10.00", "currency": "USD" },
                     "expiration_date": "2026-12-18", "ratio_quantity": 1 }])
        };
        // Newest first, so the reversed feed replays the close first.
        let options = json!({ "schema": "option-order-list/v1", "items": [
            { "id": "o1", "date": "2026-05-01", "symbol": "UND", "state": "filled",
              "direction": "credit", "quantity": "1.00000",
              "processed_premium": { "amount": "90.00", "currency": "USD" },
              "legs": leg("sell", "open") },
            { "id": "o2", "date": "2026-05-01", "symbol": "UND", "state": "filled",
              "direction": "debit", "quantity": "1.00000",
              "processed_premium": { "amount": "-30.00", "currency": "USD" },
              "legs": leg("buy", "close") }
        ] });
        let equities = json!({ "schema": "transaction-list/v1", "items": [
            { "id": "e1", "date": "2026-05-01", "symbol": "XYZR", "side": "buy",
              "cumulative_quantity": "10.00000000", "state": "filled",
              "executed_notional": { "amount": "1000.00", "currency": "USD" } },
            { "id": "e2", "date": "2026-05-01", "symbol": "XYZR", "side": "sell",
              "cumulative_quantity": "10.00000000", "state": "filled",
              "executed_notional": { "amount": "1040.00", "currency": "USD" } }
        ] });
        let snap = assemble(
            "rhd",
            2026,
            "2026-08-24",
            &[
                ("transaction-list/v1", equities),
                ("option-order-list/v1", options),
            ],
            &[],
        );
        let pt = provider_trades(&snap).expect("a tagged capture lifts");
        let r = crate::estimate::realized::compute(&[pt], "2026-08-24");
        assert_eq!(r.unmatched_closes, 0);
        assert!(r.open_lots.is_empty(), "{:?}", r.open_lots);
        assert_eq!(r.short_term, Amount::parse("100.00").unwrap(), "60 + 40");
        let shorts: Vec<bool> = r.pairs.iter().map(|p| p.short_sale).collect();
        assert_eq!(shorts.iter().filter(|s| **s).count(), 1, "only the call");
    }

    /// A covered call rolled out a month and then assigned, end to end
    /// through all three rhd feeds: 100 shares for 4,000; a call written for
    /// 150; rolled by one order that buys it back at 0.90 (−90) and writes
    /// the next month's at 2.10 (+210); the new call assigned for 4,499.95.
    /// Old call +60; the new call's 210 joins the shares' amount realized,
    /// +709.95. The year realizes +769.95, exactly its net trading cash, so
    /// the flat-account check is silent, and the Form 8949 rows reconcile to
    /// the cent. Without the executions the rule splits the roll differently
    /// (the old call closes at no cash, the new one carries the +120), the
    /// year's total is the same, and the estimate is named.
    #[test]
    fn an_rhd_roll_resolves_per_leg_through_the_8949_rows() {
        use crate::estimate::realized::{
            HistoryGap, Holdings, LotHistory, NextYear, UnverifiedReason,
        };
        let money = |a: &str| json!({ "amount": a, "currency": "USD" });
        let leg = |side: &str, effect: &str, expiry: &str, fill: Option<&str>| {
            let mut leg = json!({ "side": side, "position_effect": effect,
                "option_type": "call", "strike_price": money("45.00"),
                "expiration_date": expiry, "ratio_quantity": 1 });
            if let Some(price) = fill {
                leg["executions"] = json!([{ "price": money(price), "quantity": "1",
                    "settlement_date": "2026-04-13", "timestamp": "2026-04-10T15:00:00Z" }]);
            }
            leg
        };
        let capture = |executions: bool| {
            let fill = |p: &'static str| executions.then_some(p);
            let options = json!({ "schema": "option-order-list/v1", "items": [
                { "id": "o2", "date": "2026-04-10T15:00:00Z", "symbol": "UND",
                  "state": "filled", "direction": "credit", "quantity": "1",
                  "processed_premium": money("120.00"),
                  "legs": [leg("buy", "close", "2026-04-17", fill("0.90")),
                           leg("sell", "open", "2026-05-15", fill("2.10"))] },
                { "id": "o1", "date": "2026-02-02", "symbol": "UND", "state": "filled",
                  "direction": "credit", "quantity": "1", "processed_premium": money("150.00"),
                  "legs": [leg("sell", "open", "2026-04-17", None)] }
            ] });
            let equities = json!({ "schema": "transaction-list/v1", "items": [
                { "id": "e1", "date": "2026-01-10", "symbol": "UND", "side": "buy",
                  "state": "filled", "cumulative_quantity": "100.00000000",
                  "executed_notional": money("4000.00") }
            ] });
            let events = json!({ "schema": "option-event-list/v1", "items": [
                { "id": "v1", "date": "2026-05-15", "event_type": "assignment",
                  "state": "confirmed", "symbol": "UND", "option_type": "call",
                  "strike_price": money("45.00"), "expiration_date": "2026-05-15",
                  "quantity": "1", "direction": "credit", "cash_amount": money("4499.95"),
                  "deliveries": [{ "symbol": "UND", "side": "sell", "quantity": "100",
                                   "price": money("45.00") }] }
            ] });
            let snap = assemble(
                "rhd",
                2026,
                "2026-08-24",
                &[
                    ("transaction-list/v1", equities),
                    ("option-order-list/v1", options),
                    ("option-event-list/v1", events),
                ],
                &[],
            );
            let mut pt = provider_trades(&snap).expect("a tagged capture lifts");
            // The first capture this provider has: nothing to carry in.
            pt.history = Some(LotHistory {
                year: 2026,
                earlier: Vec::new(),
                gap: HistoryGap {
                    year: 2025,
                    unreadable: false,
                },
                later: Vec::new(),
                next_year: NextYear::Missing,
                holdings: Holdings::Unverified(UnverifiedReason::NoCapture),
                feed_gaps: Vec::new(),
                earlier_wash_only: Vec::new(),
                later_wash_only: Vec::new(),
            });
            pt
        };
        let book = crate::export::rows::build(&[capture(true)], "2026-08-24");
        let r = &book.realized;
        assert!(book.agrees(), "{}", book.reconciliation());
        assert_eq!(r.short_term, Amount::parse("769.95").unwrap());
        assert_eq!(book.rows_gain, r.short_term, "the rows sum to the cent");
        assert_eq!((r.unresolved_option_lots, r.unmatched_closes), (0, 0));
        assert!(r.open_lots.is_empty(), "{:?}", r.open_lots);
        let check = r.history[0].cash_check.expect("flat at both ends");
        assert_eq!(check.net_cash, Amount::parse("769.95").unwrap());
        assert_eq!(check.difference(), Amount::ZERO);
        let codes: Vec<&str> = r.warnings.iter().map(|w| w.code.as_str()).collect();
        assert!(!codes.contains(&"realized_cash_check"), "{codes:?}");
        assert!(!codes.contains(&"realized_option_legs_estimated"));
        assert_eq!(book.rows.len(), 2);
        let old = book
            .rows
            .iter()
            .find(|row| row.symbol != "UND")
            .expect("the rolled-from call");
        assert_eq!(
            (old.proceeds, old.basis),
            (
                Amount::parse("150.00").unwrap(),
                Amount::parse("90.00").unwrap()
            ),
            "a short sale: written for 150, bought back for 90"
        );
        let shares = book.rows.iter().find(|row| row.symbol == "UND").unwrap();
        assert_eq!(shares.proceeds, Amount::parse("4709.95").unwrap());

        let book = crate::export::rows::build(&[capture(false)], "2026-08-24");
        let r = &book.realized;
        assert!(book.agrees(), "{}", book.reconciliation());
        assert_eq!(r.short_term, Amount::parse("769.95").unwrap());
        assert_eq!(book.rows_gain, r.short_term);
        let old = book.rows.iter().find(|row| row.symbol != "UND").unwrap();
        assert_eq!(old.basis, Amount::ZERO, "the rule closes it at no cash");
        let shares = book.rows.iter().find(|row| row.symbol == "UND").unwrap();
        assert_eq!(shares.proceeds, Amount::parse("4619.95").unwrap());
        let codes: Vec<&str> = r.warnings.iter().map(|w| w.code.as_str()).collect();
        assert!(codes.contains(&"realized_option_legs_estimated"));
        assert!(!codes.contains(&"realized_cash_check"));
    }

    /// The ACATS round trip through both captures: alp's activities hold
    /// the buy, the ACATS share leg out, its cash leg and the outgoing
    /// fee; rhd's every-account read holds the sale in a second individual
    /// account (no ACATS record on the Robinhood side) and an IRA's trades.
    /// The sale pairs against alp's basis and date, the fee is named and in
    /// no figure, the IRA rows are left out, and the Form 8949 rows
    /// reconcile.
    #[test]
    fn an_acats_move_from_alp_to_a_second_rhd_account_keeps_its_basis() {
        let money = |a: &str| json!({ "amount": a, "currency": "USD" });
        let alp = assemble(
            "alp",
            2026,
            "2026-10-01",
            &[(
                "transaction-list/v1",
                json!({ "schema": "transaction-list/v1", "items": [
                    { "id": "a4", "activity_type": "FEE", "activity_sub_type": "ACATSOUT",
                      "date": "2026-09-18", "net_amount": "-25", "status": "executed" },
                    { "id": "a3", "activity_type": "ACATC", "date": "2026-09-18",
                      "net_amount": "-10.00", "status": "executed" },
                    { "id": "a2", "activity_type": "ACATS", "date": "2026-09-18",
                      "symbol": "SAMPL", "qty": "-10", "price": "130.00",
                      "net_amount": "0", "status": "executed" },
                    { "id": "a1", "activity_type": "FILL", "transaction_time":
                      "2026-08-03T14:30:00Z", "type": "fill", "symbol": "SAMPL",
                      "side": "buy", "qty": "10", "price": "100.00" }
                ]}),
            )],
            &[],
        );
        let tagged = |row: Value, number: &str, kind: &str, default: bool| {
            let mut row = row;
            row["account_number"] = json!(number);
            row["account_kind"] = json!(kind);
            if default {
                row["account_default"] = json!(true);
            }
            row
        };
        let order = |id: &str, date: &str, symbol: &str, side: &str, notional: &str| {
            json!({ "id": id, "date": date, "symbol": symbol, "side": side,
                    "quantity": "10", "state": "filled",
                    "executed_notional": money(notional), "fees": money("0.00") })
        };
        let rhd = assemble(
            "rhd",
            2026,
            "2026-10-01",
            &[
                (
                    "transaction-list/v1",
                    json!({ "schema": "transaction-list/v1", "items": [
                        tagged(order("r3", "2026-09-21", "SAMPL", "sell", "1500.00"),
                               "SAMPLE02", "individual", false),
                        tagged(order("r2", "2026-07-02", "OTHER", "sell", "900.00"),
                               "SAMPLE03", "ira_roth", false),
                        tagged(order("r1", "2026-07-01", "OTHER", "buy", "800.00"),
                               "SAMPLE03", "ira_roth", false)
                    ]}),
                ),
                (
                    "option-order-list/v1",
                    json!({ "schema": "option-order-list/v1", "items": [] }),
                ),
                (
                    "option-event-list/v1",
                    json!({ "schema": "option-event-list/v1", "items": [] }),
                ),
                (
                    RHD_ACATS_SCHEMA,
                    json!({ "schema": RHD_ACATS_SCHEMA, "items": [] }),
                ),
            ],
            &[],
        );
        let alp = provider_trades(&alp).expect("lifts");
        assert_eq!(alp.transfer_fees.len(), 1);
        assert_eq!(alp.transfer_fees[0].amount, Amount::parse("25.00").unwrap());
        let rhd = provider_trades(&rhd).expect("lifts");
        assert_eq!(rhd.sheltered_rows.get("ira_roth"), Some(&2));
        assert_eq!(rhd.trades.len(), 1);
        assert_eq!(rhd.trades[0].account.as_deref(), Some("SAMPLE02"));
        // The IRA's trades realize nothing here but stay for the wash-sale
        // look-back (Rev. Rul. 2008-5).
        let kept: Vec<(&str, bool)> = rhd
            .wash_only
            .iter()
            .map(|w| (w.trade.symbol.as_str(), w.retirement))
            .collect();
        assert_eq!(kept, [("OTHER", true), ("OTHER", true)]);
        let sources = [alp, rhd];
        let book = crate::export::rows::build(&sources, "2026-10-01");
        let r = &book.realized;
        assert_eq!(r.pairs.len(), 1, "{:?}", r.pairs);
        assert_eq!(r.pairs[0].provider, "rhd:SAMPLE02");
        assert_eq!(r.pairs[0].opened, "2026-08-03");
        assert_eq!(r.short_term, Amount::parse("500.00").unwrap());
        assert_eq!(r.unmatched_closes, 0);
        assert_eq!(
            r.transfers[0].found,
            crate::estimate::realized::TransferFound::Inferred
        );
        let codes: Vec<&str> = r.warnings.iter().map(|w| w.code.as_str()).collect();
        assert!(codes.contains(&"realized_transfer_fees"), "{codes:?}");
        // The IRA's rows are applied to the wash pass, so they are named in
        // its warning, not as rows it could not apply.
        assert!(!codes.contains(&"realized_sheltered_accounts"), "{codes:?}");
        let wash = r
            .warnings
            .iter()
            .find(|w| w.code == "realized_wash_sales")
            .expect("the wash scope");
        assert!(wash.message.contains("ira_roth: 2"), "{}", wash.message);
        assert!(!codes.contains(&"realized_cash_check"), "{:?}", r.warnings);
        assert!(book.agrees(), "{}", book.reconciliation());
        assert_eq!(book.rows.len(), 1);
        assert_eq!(book.rows[0].basis, Amount::parse("1000.00").unwrap());
    }

    /// The 529 plan's capture (tests/fixtures/brokerage/fpp-transactions.json)
    /// keeps every row and books none: its trades realize nothing
    /// (§ 529(c)(1)) and its purchases are no wash replacement. With the
    /// plan's monthly buys retargeted to the symbol a taxable account sells
    /// at a loss, inside the 61-day window, the loss stands.
    #[test]
    fn a_529_purchase_books_nothing_and_washes_no_taxable_loss() {
        let capture = |provider: &str, dto: Value| {
            assemble(
                provider,
                2026,
                "2026-10-01",
                &[("brokerage-transaction-list/v1", dto)],
                &[],
            )
        };
        let src = source_for("fpp").expect("fpp is a trade source");
        let argv = (src.commands[0].command)("2026-01-01", "2026-10-01").join(" ");
        assert_eq!(
            argv, "transactions list --since 2026-01-01 --until 2026-10-01 --json",
            "every row: fpp's --type vocabulary is its own"
        );
        let mut plan: Value = serde_json::from_str(include_str!(
            "../tests/fixtures/brokerage/fpp-transactions.json"
        ))
        .unwrap();
        let rows = plan["items"].as_array().unwrap().len();
        for row in plan["items"].as_array_mut().unwrap() {
            if row["type"] == "TRADE" {
                row["symbol"] = json!("SAMPL");
                row["items"][0]["symbol"] = json!("SAMPL");
            }
        }
        let fpp = provider_trades(&capture("fpp", plan)).expect("lifts");
        assert!(fpp.trades.is_empty() && fpp.wash_only.is_empty());
        assert_eq!(fpp.education_rows.get("529"), Some(&rows));
        assert!(fpp.sheltered_rows.is_empty() && fpp.unstamped_rows.is_empty());

        // fid's taxable SAMPL lot (10 @ 60, 2026-03-02) sold at 45 on
        // 2026-08-20, a 150.00 loss, with the plan buying "SAMPL" on
        // 2026-08-08 and 2026-09-08. fid's own Roth buy of SAMPL is dropped,
        // so only the 529's purchases sit in the window.
        let mut taxable: Value =
            serde_json::from_str(include_str!("../tests/fixtures/brokerage/fid-trades.json"))
                .unwrap();
        let items = taxable["items"].as_array_mut().unwrap();
        items.retain(|r| r["id"] != "fid-t4");
        let mut sale = items.iter().find(|r| r["id"] == "fid-t3").cloned().unwrap();
        sale["id"] = json!("fid-t5");
        sale["date"] = json!("2026-08-20");
        sale["symbol"] = json!("SAMPL");
        sale["quantity"] = json!("-10");
        sale["price"] = json!("45");
        sale["net_amount"]["amount"] = json!("450.00");
        sale["items"][0]["symbol"] = json!("SAMPL");
        sale["items"][0]["amount"] = json!("-10");
        sale["items"][0]["price"] = json!("45");
        items.insert(0, sale);
        let fid = provider_trades(&capture("fid", taxable)).expect("lifts");

        let book = crate::export::rows::build(&[fid, fpp], "2026-10-01");
        let r = &book.realized;
        // EXAMP's 50.00 gain and SAMPL's 150.00 loss, nothing disallowed.
        assert_eq!(r.short_term, Amount::parse("-100.00").unwrap());
        assert_eq!(r.wash_sales.disallowed_total, Amount::ZERO);
        assert_eq!(r.education_rows.get("529"), Some(&rows));
        let education = r
            .warnings
            .iter()
            .find(|w| w.code == "realized_education_accounts")
            .expect("the 529 rows are named");
        assert!(
            education.message.contains("529: 20"),
            "{}",
            education.message
        );
        assert!(
            education.message.contains("§ 529(c)(1)"),
            "{}",
            education.message
        );
    }

    /// An option event joins the share leg that moved 100 shares a
    /// contract; with one candidate that day it joins that one (an adjusted
    /// contract delivers another number); among several it joins none, so
    /// the event closes at its own cash and each leg stays a plain trade.
    #[test]
    fn an_option_event_joins_its_share_leg_only_when_it_is_unambiguous() {
        use crate::estimate::realized::{parse_qty, CashSigning, Trade};
        let trade = |date: &str, symbol: &str, qty: &str, net: &str, effect: Effect| Trade {
            date: date.into(),
            time: None,
            symbol: symbol.into(),
            quantity: parse_qty(qty).unwrap(),
            net_amount: Amount::parse(net).unwrap(),
            effect,
            valid: true,
            expires: None,
            signing: CashSigning::Raw,
            delivery: None,
            account: None,
            transfer: None,
            split: None,
            restated: None,
        };
        let event = || {
            let mut t = trade(
                "2026-03-20",
                "SAMPL 260320C00055000",
                "1",
                "0",
                Effect::Closing,
            );
            t.account = Some("1111".into());
            t
        };
        let leg = |qty: &str, cash: &str| {
            let mut t = trade("2026-03-20", "SAMPL", qty, cash, Effect::Closing);
            t.account = Some("1111".into());
            t
        };
        let join = |legs: &[(&str, &str)]| {
            let mut rows = vec![event()];
            rows.extend(legs.iter().map(|(q, c)| leg(q, c)));
            let share_legs: Vec<usize> = (1..rows.len()).collect();
            let unjoined = join_option_events(&mut rows, &[0], &share_legs);
            (rows, unjoined)
        };
        let (rows, unjoined) = join(&[("-50", "2750.00"), ("-100", "5500.00")]);
        assert_eq!((rows.len(), unjoined), (2, 0), "the 100-share leg joined");
        assert_eq!(rows[0].delivery.as_ref().unwrap().quantity, -100_000_000);
        let (rows, _) = join(&[("-120", "6600.00")]);
        assert_eq!(rows[0].delivery.as_ref().unwrap().quantity, -120_000_000);
        let (rows, unjoined) = join(&[("-50", "2750.00"), ("-70", "3850.00")]);
        assert_eq!((rows.len(), unjoined), (3, 1), "no pick among several");
        assert!(rows[0].delivery.is_none());
        let (rows, unjoined) = join(&[]);
        assert!(rows[0].delivery.is_none(), "no share leg: the event alone");
        assert_eq!(unjoined, 1);
        // Two 100-share legs that day (another series assigned too): the one
        // priced at this contract's 55 strike, wherever it sits in the feed.
        let (rows, _) = join(&[("-100", "6000.00"), ("-100", "5499.90")]);
        let joined = rows[0].delivery.as_ref().unwrap();
        assert_eq!(joined.net_amount, Amount::parse("5499.90").unwrap());
        // A call assigned delivers shares: a purchase of 100 that day (a put
        // assigned on the same underlying) is not its leg.
        let (rows, unjoined) = join(&[("100", "-5000.00"), ("-100", "5500.00")]);
        assert_eq!(unjoined, 0);
        assert_eq!(rows[0].delivery.as_ref().unwrap().quantity, -100_000_000);
        let (rows, unjoined) = join(&[("100", "-5500.00")]);
        assert!(rows[0].delivery.is_none(), "the wrong way: none");
        assert_eq!(unjoined, 1);
        // Several alike with none near the strike, or two equally near: none.
        let (_, unjoined) = join(&[("-100", "7000.00"), ("-100", "8000.00")]);
        assert_eq!(unjoined, 1, "none within 1% of 5,500.00");
        let (_, unjoined) = join(&[("-100", "5500.00"), ("-100", "5500.00")]);
        assert_eq!(unjoined, 1, "a tie is no pick");
    }

    /// A capture taken at an older shape of a feed (fid's TRADE-only read,
    /// before revision 1 added its deliveries) is named, not read as a year
    /// in which nothing was delivered; and delivery rows a CLI did not class
    /// are named.
    #[test]
    fn a_capture_from_before_the_deliveries_read_says_so() {
        let mut snap = assemble(
            "fid",
            2026,
            "2026-12-01",
            &[(
                "brokerage-transaction-list/v1",
                serde_json::from_str(include_str!(
                    "../tests/fixtures/brokerage/fid-trades-reverse-split.json"
                ))
                .unwrap(),
            )],
            &[],
        );
        let current = provider_trades(&snap).unwrap();
        assert!(
            current.missing_feeds.is_empty(),
            "{:?}",
            current.missing_feeds
        );
        snap.as_object_mut().unwrap().remove("revisions");
        let old = provider_trades(&snap).unwrap();
        assert_eq!(
            old.missing_feeds,
            ["brokerage-transaction-list/v1 (revision 1)"]
        );
        assert!(
            old.caveat
                .as_deref()
                .is_some_and(|c| c.contains("older shape")),
            "{:?}",
            old.caveat
        );
        // A fid from before the corporate-action words: its delivery rows
        // carry no `activity_type`, and the capture says so.
        let mut items: Vec<Value> = snap["sources"]["brokerage-transaction-list/v1"]["items"]
            .as_array()
            .unwrap()
            .clone();
        for row in &mut items {
            if row["type"] == "RECEIVE_AND_DELIVER" {
                row.as_object_mut().unwrap().remove("activity_type");
            }
        }
        snap["sources"]["brokerage-transaction-list/v1"]["items"] = Value::Array(items);
        let skewed = provider_trades(&snap).unwrap();
        assert!(
            skewed
                .caveat
                .as_deref()
                .is_some_and(|c| c.contains("carry no `activity_type`")),
            "{:?}",
            skewed.caveat
        );
    }

    /// A fid account whose year holds a reverse split, two short calls that
    /// expired and an assigned call (tests/fixtures/brokerage/
    /// fid-trades-reverse-split.json): the split rescales the lots and sells
    /// the half share for its cash, the expiries keep their premium as gain,
    /// the assignment moves its premium into the shares' sale, and the
    /// figure equals the account's net trading cash, so neither the cash
    /// check nor the unresolved-options warning has anything to say.
    #[test]
    fn a_reverse_split_expiries_and_an_assignment_reconcile_to_the_trading_cash() {
        use crate::estimate::realized::{
            compute, HeldBook, HistoryGap, Holdings, LotHistory, NextYear,
        };
        use std::collections::{BTreeMap, BTreeSet};
        let snap = assemble(
            "fid",
            2026,
            "2026-12-01",
            &[(
                "brokerage-transaction-list/v1",
                serde_json::from_str(include_str!(
                    "../tests/fixtures/brokerage/fid-trades-reverse-split.json"
                ))
                .unwrap(),
            )],
            &[],
        );
        let mut fid = provider_trades(&snap).expect("lifts");
        assert_eq!(fid.malformed_rows, 0);
        // The share leg joined its assignment: one event, no separate trade.
        let events: Vec<&Trade> = fid.trades.iter().filter(|t| t.delivery.is_some()).collect();
        assert_eq!(events.len(), 1);
        assert_eq!(events[0].delivery.as_ref().unwrap().quantity, -100_000_000);
        assert_eq!(fid.trades.len(), 13);
        // Nothing held at the year's last positions export.
        let held = HeldBook {
            as_of: "2026-12-01".into(),
            equities: BTreeMap::new(),
            options: Ok(BTreeMap::new()),
            unknown: BTreeSet::new(),
            accounts: BTreeMap::from([(
                "1111".to_string(),
                HeldBook {
                    as_of: "2026-12-01".into(),
                    equities: BTreeMap::new(),
                    options: Ok(BTreeMap::new()),
                    unknown: BTreeSet::new(),
                    accounts: BTreeMap::new(),
                    tagged: true,
                    default_accounts: BTreeSet::new(),
                },
            )]),
            tagged: true,
            default_accounts: BTreeSet::new(),
        };
        fid.history = Some(LotHistory {
            year: 2026,
            earlier: Vec::new(),
            gap: HistoryGap {
                year: 2025,
                unreadable: false,
            },
            later: Vec::new(),
            next_year: NextYear::Missing,
            holdings: Holdings::Snapshot(held),
            feed_gaps: Vec::new(),
            earlier_wash_only: Vec::new(),
            later_wash_only: Vec::new(),
        });
        let r = compute(&[fid], "2026-12-31");
        // EXLEV: 1,122.00 + 5.50 − 2,550.00; the calls: 150.00 + 60.00;
        // SAMPL: 5,500.00 + 120.00 − 5,000.00.
        assert_eq!(r.short_term, Amount::parse("-592.50").unwrap());
        assert_eq!(r.long_term, Amount::ZERO);
        assert_eq!(r.unresolved_options, Amount::ZERO);
        assert_eq!(r.unresolved_option_lots, 0);
        assert!(r.open_lots.is_empty(), "{:?}", r.open_lots);
        assert!(r.phantom_lots.is_empty(), "{:?}", r.phantom_lots);
        let codes: Vec<&str> = r.warnings.iter().map(|w| w.code.as_str()).collect();
        for quiet in [
            "realized_cash_check",
            "realized_unresolved_options",
            "realized_phantom_lots",
            "realized_splits",
            "realized_unmatched_closes",
            "realized_flat_open_lots",
        ] {
            assert!(!codes.contains(&quiet), "{quiet}: {:?}", r.warnings);
        }
        // The account's own book (the default book holds no row).
        let book = r
            .history
            .iter()
            .find(|h| h.provider != "fid")
            .expect("the account's book");
        let check = book.cash_check.as_ref().expect("checked");
        assert_eq!(check.realized, check.net_cash);
        assert_eq!(check.net_cash, Amount::parse("-592.50").unwrap());
    }

    /// The brokerage profile's account-tagged trades (tests/fixtures/
    /// brokerage/): fid stamps every row, so its taxable account keeps its
    /// own book and its Roth IRA's purchase is held for the wash-sale
    /// look-back alone; etrd's rows name their account but not its tax
    /// status (etrade-cli 0.1.0), so none is a realized trade, each is held
    /// for the look-back, and they are counted and named.
    #[test]
    fn brokerage_rows_book_by_account_and_hold_sheltered_and_unstamped_ones_for_the_look_back() {
        let capture = |provider: &str, text: &str| {
            assemble(
                provider,
                2026,
                "2026-09-20",
                &[(
                    "brokerage-transaction-list/v1",
                    serde_json::from_str(text).unwrap(),
                )],
                &[],
            )
        };
        let fid = provider_trades(&capture(
            "fid",
            include_str!("../tests/fixtures/brokerage/fid-trades.json"),
        ))
        .expect("lifts");
        let books: Vec<Option<&str>> = fid.trades.iter().map(|t| t.account.as_deref()).collect();
        assert_eq!(books, [Some("1111"); 3]);
        assert_eq!(fid.sheltered_rows.get("ira_roth"), Some(&1));
        assert_eq!(fid.wash_only.len(), 1);
        assert!(fid.wash_only[0].retirement);
        assert_eq!(fid.wash_only[0].trade.symbol, "SAMPL");
        assert_eq!(fid.wash_only[0].trade.date, "2026-09-10");
        assert_eq!(fid.wash_only[0].trade.account.as_deref(), Some("2222"));

        let etrd = provider_trades(&capture(
            "etrd",
            include_str!("../tests/fixtures/brokerage/etrd-trades.json"),
        ))
        .expect("lifts");
        // etrd stamps its rows from the account list: the margin account's
        // buys book there, the Roth buy is sheltered, and the row naming an
        // account the list does not describe is unstated. The last two stay
        // for the wash look-back.
        let books: Vec<(&str, Option<&str>)> = etrd
            .trades
            .iter()
            .map(|t| (t.date.as_str(), t.account.as_deref()))
            .collect();
        assert_eq!(
            books,
            [
                ("2026-08-03", Some("dummyKey1111")),
                ("2026-09-01", Some("dummyKey1111"))
            ]
        );
        assert_eq!(etrd.sheltered_rows.get("rothira"), Some(&1));
        assert_eq!(etrd.unstamped_rows.get("unknown"), Some(&1));
        let kept: Vec<(&str, &str, bool)> = etrd
            .wash_only
            .iter()
            .map(|w| (w.trade.date.as_str(), w.trade.symbol.as_str(), w.retirement))
            .collect();
        assert_eq!(
            kept,
            [
                ("2026-04-06", "DUMMY", false),
                ("2026-05-04", "SAMPLE", true)
            ]
        );
        let codes: Vec<&str> = etrd.feed_warnings.iter().map(|w| w.code.as_str()).collect();
        assert_eq!(codes, ["account-unstamped"]);

        let book = crate::export::rows::build(&[fid, etrd], "2026-09-20");
        let r = &book.realized;
        // fid's EXAMP round trip, in its account's book: 150 − 100.
        assert_eq!(r.short_term, Amount::parse("50.00").unwrap());
        assert_eq!(r.pairs.len(), 1, "{:?}", r.pairs);
        assert_eq!(r.pairs[0].provider, "fid:1111");
        assert_eq!(r.unstamped_rows.get("unknown"), Some(&1));
        let codes: Vec<&str> = r.warnings.iter().map(|w| w.code.as_str()).collect();
        // No loss sits near the unstated DUMMY buy, so no purchase is named
        // as unapplied; the Roth rows are applied and the wash warning
        // names them.
        assert!(!codes.contains(&"realized_sheltered_accounts"), "{codes:?}");
        assert!(codes.contains(&"realized_unstamped_accounts"), "{codes:?}");
        assert!(codes.contains(&"realized_feed_warnings"), "{codes:?}");
        assert_eq!(r.wash_sales.disallowed_total, Amount::ZERO);

        // A short walk (tests/fixtures/brokerage/etrd-trades-short-read.json):
        // the rows read as before, and the figure names the CLI's warning.
        let short = provider_trades(&capture(
            "etrd",
            include_str!("../tests/fixtures/brokerage/etrd-trades-short-read.json"),
        ))
        .expect("lifts");
        assert_eq!(short.trades.len(), 1);
        let codes: Vec<String> = short.feed_warnings.iter().map(|w| w.code.clone()).collect();
        assert_eq!(codes, ["short-read"]);
        let r = crate::export::rows::build(&[short], "2026-09-20").realized;
        let warned = r
            .warnings
            .iter()
            .find(|w| w.code == "realized_feed_warnings")
            .expect("the warning is named");
        assert!(
            warned.message.contains(
                "etrd transactions (short-read: E*TRADE reported 4 transactions for account \
                 …1111 and served 1) — a trade it missed is not in this figure"
            ),
            "{}",
            warned.message
        );
    }

    /// rhd's ACATS rows name their account's number but not whether it is
    /// the default: a recorded incoming leg into the default account must
    /// land in the default book beside that account's orders, so the sale
    /// there pairs against the transferred lot instead of the leg opening
    /// a book of its own.
    #[test]
    fn a_default_account_acats_leg_joins_the_default_book() {
        let money = |a: &str| json!({ "amount": a, "currency": "USD" });
        let rhd = assemble(
            "rhd",
            2026,
            "2026-10-01",
            &[
                (
                    "transaction-list/v1",
                    json!({ "schema": "transaction-list/v1", "items": [
                        { "id": "r1", "date": "2026-03-09", "symbol": "SAMPL",
                          "side": "sell", "quantity": "10", "state": "filled",
                          "executed_notional": money("1500.00"), "fees": money("0.00"),
                          "account_number": "SAMPLE01", "account_kind": "individual",
                          "account_default": true }
                    ]}),
                ),
                (
                    "option-order-list/v1",
                    json!({ "schema": "option-order-list/v1", "items": [] }),
                ),
                (
                    "option-event-list/v1",
                    json!({ "schema": "option-event-list/v1", "items": [] }),
                ),
                (
                    RHD_ACATS_SCHEMA,
                    json!({ "schema": RHD_ACATS_SCHEMA, "items": [
                        { "id": "t1", "date": "2026-03-04", "state": "settled",
                          "direction": "incoming", "account_number": "SAMPLE01",
                          "account_kind": "individual",
                          "assets": [{ "asset_type": "equity", "symbol": "SAMPL",
                                       "quantity": "10", "direction": "long" }] }
                    ]}),
                ),
            ],
            &[],
        );
        let rhd = provider_trades(&rhd).expect("lifts");
        assert_eq!(rhd.trades.len(), 2);
        assert!(rhd.default_accounts.contains("SAMPLE01"));
        let alp = assemble(
            "alp",
            2026,
            "2026-10-01",
            &[(
                "transaction-list/v1",
                json!({ "schema": "transaction-list/v1", "items": [
                    { "id": "a2", "activity_type": "ACATS", "date": "2026-03-02",
                      "symbol": "SAMPL", "qty": "-10", "net_amount": "0" },
                    { "id": "a1", "activity_type": "FILL", "transaction_time":
                      "2026-02-03T14:30:00Z", "type": "fill", "symbol": "SAMPL",
                      "side": "buy", "qty": "10", "price": "100.00" }
                ]}),
            )],
            &[],
        );
        let alp = provider_trades(&alp).expect("lifts");
        let r = crate::estimate::realized::compute(&[alp, rhd], "2026-10-01");
        assert_eq!(r.providers, ["alp", "rhd"]);
        assert_eq!(r.pairs.len(), 1, "{:?}", r.pairs);
        assert_eq!(r.pairs[0].provider, "rhd");
        assert_eq!(r.short_term, Amount::parse("500.00").unwrap());
        assert_eq!(
            r.transfers[0].found,
            crate::estimate::realized::TransferFound::Recorded
        );
    }

    /// alp fills carry their execution time: a day replays by it, whatever
    /// the feed's order, so the buy precedes the sell that closes it. A
    /// short sale with no buy that day still opens a short.
    #[test]
    fn alp_fills_replay_by_execution_time() {
        let fill = |id: &str, time: &str, symbol: &str, side: &str, price: &str| {
            json!({ "id": id, "activity_type": "FILL", "transaction_time": time,
                    "type": "fill", "symbol": symbol, "side": side, "qty": "2",
                    "price": price })
        };
        let snap = assemble(
            "alp",
            2026,
            "2026-08-24",
            &[(
                "transaction-list/v1",
                json!({ "schema": "transaction-list/v1", "items": [
                    fill("a1", "2026-04-01T13:00:00Z", "XYZ", "buy", "50.00"),
                    fill("a2", "2026-04-01T15:00:00Z", "XYZ", "sell", "55.00"),
                    fill("a3", "2026-04-02T15:00:00Z", "QRS", "sell_short", "20.00"),
                    fill("a4", "2026-04-01T14:00:00Z", "XYZ", "buy", "52.00")
                ] }),
            )],
            &[],
        );
        let pt = provider_trades(&snap).expect("a tagged capture lifts");
        let r = crate::estimate::realized::compute(&[pt], "2026-08-24");
        assert_eq!(r.unmatched_closes, 0);
        // The sale takes the 13:00 lot (100.00): +10.00; the 14:00 lot stays.
        assert_eq!(r.short_term, Amount::parse("10.00").unwrap());
        let open: Vec<(&str, bool)> = r
            .open_lots
            .iter()
            .map(|l| (l.symbol.as_str(), l.short))
            .collect();
        assert_eq!(open, vec![("QRS", true), ("XYZ", false)]);
        assert_eq!(r.open_lots[1].cost, Amount::parse("104.00").unwrap());
    }

    /// The dispatch is provider-QUALIFIED: a capture from an unregistered
    /// provider whose feed happens to reuse a family-generic schema name
    /// (`transaction-list/v1` — sfi/m1f emit it too) is unreadable-LOUD,
    /// never mis-read under another provider's contract.
    #[test]
    fn a_foreign_providers_generic_schema_is_not_misread() {
        let snap = assemble(
            "someotherbank",
            2026,
            "2026-08-24",
            &[(
                "transaction-list/v1",
                json!({ "schema": "transaction-list/v1", "items": [
                    { "id": "1", "date": "2026-03-01", "state": "filled" }
                ] }),
            )],
            &[],
        );
        let pt = provider_trades(&snap).expect("tagged capture lifts");
        assert_eq!(pt.unreadable_sources, 1, "no reader claimed the payload");
        assert!(pt.trades.is_empty());
        assert_eq!(pt.malformed_rows, 0, "not misread as malformed rhd rows");
    }

    /// The envelope records the windows the union was assembled from — each
    /// with the date its rows were actually FETCHED (reuse carries old dates
    /// forward) — and omits the key entirely for a windowless
    /// (hand-assembled/test) capture.
    #[test]
    fn assemble_records_the_capture_windows() {
        let windows = vec![
            WindowSpan {
                since: "2026-01-01".to_string(),
                until: "2026-01-31".to_string(),
                fetched: "2026-07-01".to_string(),
                warnings: Vec::new(),
            },
            WindowSpan {
                since: "2026-02-01".to_string(),
                until: "2026-02-28".to_string(),
                fetched: "2026-08-24".to_string(),
                warnings: vec![crate::feed_warning::FeedWarning {
                    code: "short-read".into(),
                    message: "reported 2 rows and served 1".into(),
                }],
            },
        ];
        let snap = assemble(
            "schw",
            2026,
            "2026-08-24",
            &[(
                "brokerage-transaction-list/v1",
                json!({ "schema": "brokerage-transaction-list/v1", "items": [] }),
            )],
            &windows,
        );
        assert_eq!(snap["windows"][0][0], "2026-01-01");
        assert_eq!(snap["windows"][0][2], "2026-07-01", "per-window fetch date");
        assert_eq!(snap["windows"][1][1], "2026-02-28");
        // A clean month stays three elements; a warned one carries its
        // warnings fourth.
        assert_eq!(snap["windows"][0].as_array().unwrap().len(), 3);
        assert_eq!(
            snap["windows"][1][3],
            json!([{ "code": "short-read", "message": "reported 2 rows and served 1" }])
        );
        let plain = assemble(
            "schw",
            2026,
            "2026-08-24",
            &[(
                "brokerage-transaction-list/v1",
                json!({ "schema": "brokerage-transaction-list/v1", "items": [] }),
            )],
            &[],
        );
        assert!(plain.get("windows").is_none());
    }

    #[test]
    fn read_trades_round_trips_through_the_store_and_skips_impostors() {
        let tmp = tempfile::tempdir().unwrap();
        let store = store_at(tmp.path());
        let snap = assemble(
            "schw",
            2026,
            "2026-08-24",
            &[("brokerage-transaction-list/v1", txn_list())],
            &[],
        );
        write(&store, &rel(2026, "schw"), &snap).unwrap();
        // Valid JSON, wrong schema — must not become a provider's trades.
        store
            .backend()
            .write_file(
                &rel(2026, "bogus"),
                &json!({ "provider": "bogus" }).to_string(),
            )
            .unwrap();

        let all = read_trades(&store, 2026).unwrap();
        assert_eq!(all.len(), 1);
        assert_eq!(all[0].provider, "schw");
        assert_eq!(all[0].trades.len(), 2);

        // The RAW read (the pull's fill path) walks the same files under the
        // same rules and hands back the envelope itself — as_of included, the
        // provenance the fill stamps.
        let (raw, torn) = read_captures(&store, 2026).unwrap();
        assert!(torn.is_empty());
        assert_eq!(raw.len(), 1);
        assert_eq!(raw[0]["provider"], "schw");
        assert_eq!(raw[0]["as_of"], "2026-08-24");

        // Another year is a separate store: nothing there.
        assert!(read_trades(&store, 2025).unwrap().is_empty());
    }

    /// A one-row schw capture for `year`: (date, symbol, quantity, net,
    /// position effect), synthetic.
    fn one_trade(year: u16, date: &str, symbol: &str, qty: &str, net: &str, effect: &str) -> Value {
        let list = json!({
            "schema": "brokerage-transaction-list/v1",
            "items": [ { "id": format!("{date}-{symbol}"), "date": date, "type": "TRADE",
                "symbol": symbol, "quantity": qty,
                "net_amount": { "amount": net, "currency": "USD" },
                "position_effect": effect, "status": "VALID" } ]
        });
        assemble(
            "schw",
            year,
            &format!("{year}-12-31"),
            &[("brokerage-transaction-list/v1", list)],
            &[],
        )
    }

    /// The history reader walks back year by year until a capture is
    /// missing, and reads the next year's capture: the engine then closes
    /// last year's lot this year, long-term (IRC § 1222).
    #[test]
    fn read_with_history_attaches_the_adjacent_years() {
        let tmp = tempfile::tempdir().unwrap();
        let store = store_at(tmp.path());
        let captures = [
            (2025, "2025-03-02", "10", "-1000.00", "OPENING"),
            (2026, "2026-06-01", "-10", "1500.00", "CLOSING"),
            (2027, "2027-01-04", "5", "-600.00", "OPENING"),
        ];
        for (year, date, qty, net, effect) in captures {
            let snap = one_trade(year, date, "XYZ", qty, net, effect);
            write(&store, &rel(year, "schw"), &snap).unwrap();
        }
        let mut all = read_with_history(&store, 2026).unwrap();
        assert_eq!(all.len(), 1);
        let shape = |pt: &ProviderTrades| {
            let h = pt.history.as_ref().expect("attached");
            (
                h.year,
                h.earlier.len(),
                pt.trades.len(),
                h.later.len(),
                h.gap,
                h.next_year,
            )
        };
        let gap = HistoryGap {
            year: 2024,
            unreadable: false,
        };
        assert_eq!(shape(&all[0]), (2026, 1, 1, 1, gap, NextYear::Read));
        let r = crate::estimate::realized::compute(&all, "2026-12-31");
        assert_eq!(r.long_term.money().amount, "500.00");
        assert_eq!(r.unmatched_closes, 0);
        // A second attach leaves the history as it was: no year replayed twice.
        attach_history(&store, 2026, &mut all).unwrap();
        assert_eq!(shape(&all[0]), (2026, 1, 1, 1, gap, NextYear::Read));
        // The plain reader is unchanged: one year, no history.
        let plain = read_trades(&store, 2026).unwrap();
        assert!(plain[0].history.is_none());
    }

    /// Whose acquisition a retirement row's purchase is comes from its
    /// registration at capture. A child's Roth IRA (etrd `ROTH_IRA_MINORS`)
    /// under the parent's login is someone else's: its buy inside the
    /// parent's loss window leaves the loss standing and is named. An
    /// inherited IRA (fid `INHERITED_IRA`) under the household's login is
    /// the household's: its buy washes the loss for good.
    #[test]
    fn a_retirement_rows_owner_is_read_from_its_registration() {
        let row = |date: &str, symbol: &str, qty: &str, net: &str, effect: &str, reg: &str| {
            let retirement = reg != "INDIVIDUAL";
            let id = if retirement {
                "dummyKey2222"
            } else {
                "dummyKey1111"
            };
            json!({ "id": format!("{date}-{symbol}"), "date": date, "type": "TRADE",
                "symbol": symbol, "quantity": qty,
                "net_amount": { "amount": net, "currency": "USD" },
                "position_effect": effect, "account_id": id,
                "registration": reg, "is_retirement": retirement })
        };
        let capture = |provider: &str, rows: Vec<Value>| {
            let list = json!({ "schema": "brokerage-transaction-list/v1", "items": rows });
            provider_trades(&assemble(
                provider,
                2026,
                "2026-12-31",
                &[("brokerage-transaction-list/v1", list)],
                &[],
            ))
            .expect("lifts")
        };
        // Newest first, as the CLIs serve them.
        let etrd = capture(
            "etrd",
            vec![
                row(
                    "2026-03-20",
                    "KID",
                    "10",
                    "-650.00",
                    "OPENING",
                    "ROTH_IRA_MINORS",
                ),
                row(
                    "2026-03-10",
                    "KID",
                    "-10",
                    "600.00",
                    "CLOSING",
                    "INDIVIDUAL",
                ),
                row(
                    "2026-03-02",
                    "KID",
                    "10",
                    "-1000.00",
                    "OPENING",
                    "INDIVIDUAL",
                ),
            ],
        );
        assert_eq!(etrd.wash_only.len(), 1);
        assert_eq!(
            etrd.wash_only[0].owner,
            WashOwner::Other("ROTH_IRA_MINORS".into())
        );
        let r = crate::estimate::realized::compute(&[etrd], "2026-12-31");
        assert_eq!(r.wash_sales.disallowed_total, Amount::ZERO);
        assert_eq!(r.short_term, Amount::parse("-400.00").unwrap());
        let named = r
            .warnings
            .iter()
            .find(|w| w.code == "realized_sheltered_accounts")
            .expect("the child's purchase is named");
        assert!(
            named.message.contains("10 KID on 2026-03-20")
                && named.message.contains("ROTH_IRA_MINORS"),
            "{}",
            named.message
        );

        let fid = capture(
            "fid",
            vec![
                row(
                    "2026-05-20",
                    "HEIR",
                    "10",
                    "-650.00",
                    "OPENING",
                    "INHERITED_IRA",
                ),
                row(
                    "2026-05-10",
                    "HEIR",
                    "-10",
                    "700.00",
                    "CLOSING",
                    "INDIVIDUAL",
                ),
                row(
                    "2026-05-01",
                    "HEIR",
                    "10",
                    "-1000.00",
                    "OPENING",
                    "INDIVIDUAL",
                ),
            ],
        );
        assert_eq!(fid.wash_only[0].owner, WashOwner::Household);
        let r = crate::estimate::realized::compute(&[fid], "2026-12-31");
        assert_eq!(
            r.wash_sales.disallowed_by_retirement,
            Amount::parse("300.00").unwrap()
        );
        assert_eq!(r.short_term, Amount::ZERO);
        assert!(!r
            .warnings
            .iter()
            .any(|w| w.code == "realized_sheltered_accounts"));
    }

    /// The adjacent years' retirement-account rows reach the wash pass: a
    /// January loss washed by the Roth IRA's December buy (the earlier
    /// year's capture) and a December loss washed by its January buy (the
    /// next year's) are both disallowed for good (Rev. Rul. 2008-5).
    #[test]
    fn read_with_history_carries_the_adjacent_years_retirement_rows() {
        let tmp = tempfile::tempdir().unwrap();
        let store = store_at(tmp.path());
        let row = |date: &str, symbol: &str, qty: &str, net: &str, effect: &str, ira: bool| {
            let (id, kind, registration) = if ira {
                ("2222", "ira_roth", "ROTH_IRA")
            } else {
                ("1111", "individual", "INDIVIDUAL")
            };
            json!({ "id": format!("{date}-{symbol}"), "date": date, "type": "TRADE",
                "symbol": symbol, "quantity": qty,
                "net_amount": { "amount": net, "currency": "USD" },
                "position_effect": effect, "account_id": id, "account_kind": kind,
                "registration": registration, "is_retirement": ira })
        };
        // Newest first, as the CLI serves them.
        let captures = [
            (
                2025,
                vec![row("2025-12-28", "JAN", "10", "-640.00", "OPENING", true)],
            ),
            (
                2026,
                vec![
                    row("2026-12-20", "DEC", "-10", "700.00", "CLOSING", false),
                    row("2026-11-02", "DEC", "10", "-1000.00", "OPENING", false),
                    row("2026-01-10", "JAN", "-10", "600.00", "CLOSING", false),
                    row("2026-01-02", "JAN", "10", "-1000.00", "OPENING", false),
                ],
            ),
            (
                2027,
                vec![row("2027-01-05", "DEC", "10", "-680.00", "OPENING", true)],
            ),
        ];
        for (year, rows) in captures {
            let list = json!({ "schema": "brokerage-transaction-list/v1", "items": rows });
            let snap = assemble(
                "fid",
                year,
                &format!("{year}-12-31"),
                &[("brokerage-transaction-list/v1", list)],
                &[],
            );
            write(&store, &rel(year, "fid"), &snap).unwrap();
        }
        let all = read_with_history(&store, 2026).unwrap();
        let h = all[0].history.as_ref().expect("attached");
        assert_eq!(h.earlier_wash_only.len(), 1);
        assert_eq!(h.later_wash_only.len(), 1);
        assert_eq!(all[0].wash_only.len(), 0);
        let r = crate::estimate::realized::compute(&all, "2027-03-01");
        assert_eq!(
            r.wash_sales.disallowed_by_retirement,
            Amount::parse("700.00").unwrap()
        );
        assert_eq!(r.wash_sales.deferred_into_next_year, Amount::ZERO);
        assert_eq!(r.short_term, Amount::ZERO);
    }

    /// Each read year whose capture predates a feed its provider registers
    /// is named in the history with the feeds it lacks, sorted, the year
    /// itself included; a capture with every feed names nothing.
    #[test]
    fn read_with_history_names_the_years_whose_capture_predates_a_feed() {
        let tmp = tempfile::tempdir().unwrap();
        let store = store_at(tmp.path());
        let feeds = [
            "transaction-list/v1",
            "option-order-list/v1",
            "option-event-list/v1",
            RHD_ACATS_SCHEMA,
        ];
        let capture = |year: u16, carried: &[&str]| {
            let sources: Vec<(&str, Value)> = carried
                .iter()
                .map(|s| (*s, json!({ "schema": s, "items": [] })))
                .collect();
            assemble("rhd", year, &format!("{year}-12-31"), &sources, &[])
        };
        for (year, carried) in [(2024, &feeds[..]), (2025, &feeds[..2]), (2026, &feeds[..3])] {
            write(&store, &rel(year, "rhd"), &capture(year, carried)).unwrap();
        }
        let read = read_with_history(&store, 2026).unwrap();
        assert_eq!(read[0].missing_feeds, [RHD_ACATS_SCHEMA]);
        let h = read[0].history.as_ref().expect("attached");
        assert_eq!(
            h.feed_gaps,
            [
                FeedGap {
                    year: 2025,
                    feeds: vec![RHD_ACATS_SCHEMA.into(), "option-event-list/v1".into()],
                },
                FeedGap {
                    year: 2026,
                    feeds: vec![RHD_ACATS_SCHEMA.into()],
                },
            ]
        );
    }

    /// The default account is resolved across years through the store: the
    /// earlier year's rhd capture holds only an incoming ACATS leg naming
    /// the account (no `account_default` mark, as before robinhood-cli #18,
    /// and no other row of that account), and this year's capture marks the
    /// account default on its sale. `read_with_history` unions the years'
    /// marked numbers and `split_accounts` puts the leg in the default book,
    /// so the sale pairs against the transferred lot, long-term.
    #[test]
    fn read_with_history_resolves_the_default_account_across_years() {
        let tmp = tempfile::tempdir().unwrap();
        let store = store_at(tmp.path());
        let money = |a: &str| json!({ "amount": a, "currency": "USD" });
        let rhd = |year: u16, transactions: Value, acats: Value| {
            assemble(
                "rhd",
                year,
                &format!("{year}-12-31"),
                &[
                    ("transaction-list/v1", json!({ "items": transactions })),
                    ("option-order-list/v1", json!({ "items": [] })),
                    ("option-event-list/v1", json!({ "items": [] })),
                    (RHD_ACATS_SCHEMA, json!({ "items": acats })),
                ],
                &[],
            )
        };
        let earlier = rhd(
            2025,
            json!([]),
            json!([{ "id": "t1", "date": "2025-11-04", "state": "settled",
                     "direction": "incoming", "account_number": "SAMPLE01",
                     "account_kind": "individual",
                     "assets": [{ "asset_type": "equity", "symbol": "SAMPL",
                                  "quantity": "10", "direction": "long" }] }]),
        );
        let year = rhd(
            2026,
            json!([{ "id": "r1", "date": "2026-12-01", "symbol": "SAMPL",
                     "side": "sell", "quantity": "10", "state": "filled",
                     "executed_notional": money("1500.00"), "fees": money("0.00"),
                     "account_number": "SAMPLE01", "account_kind": "individual",
                     "account_default": true }]),
            json!([]),
        );
        write(&store, &rel(2025, "rhd"), &earlier).unwrap();
        write(&store, &rel(2026, "rhd"), &year).unwrap();
        let alp = |year: u16, items: Value| {
            assemble(
                "alp",
                year,
                &format!("{year}-12-31"),
                &[("transaction-list/v1", json!({ "items": items }))],
                &[],
            )
        };
        let sent = alp(
            2025,
            json!([
                { "id": "a2", "activity_type": "ACATS", "date": "2025-11-02",
                  "symbol": "SAMPL", "qty": "-10", "net_amount": "0" },
                { "id": "a1", "activity_type": "FILL", "transaction_time":
                  "2025-02-03T14:30:00Z", "type": "fill", "symbol": "SAMPL",
                  "side": "buy", "qty": "10", "price": "100.00" }
            ]),
        );
        write(&store, &rel(2025, "alp"), &sent).unwrap();
        write(&store, &rel(2026, "alp"), &alp(2026, json!([]))).unwrap();
        let all = read_with_history(&store, 2026).unwrap();
        let rhd = all.iter().find(|p| p.provider == "rhd").unwrap();
        assert!(rhd.default_accounts.contains("SAMPLE01"));
        let r = crate::estimate::realized::compute(&all, "2026-12-31");
        assert!(
            !r.providers.iter().any(|p| p.starts_with("rhd:")),
            "{:?}",
            r.providers
        );
        assert_eq!(r.pairs.len(), 1, "{:?}", r.pairs);
        assert_eq!(r.pairs[0].provider, "rhd");
        assert_eq!(r.long_term.money().amount, "500.00");
        assert_eq!(r.unmatched_closes, 0);
    }

    /// A torn next-year capture is recorded as unreadable, never read as a
    /// year with no buys.
    #[test]
    fn a_torn_next_year_capture_is_recorded() {
        let tmp = tempfile::tempdir().unwrap();
        let store = store_at(tmp.path());
        let snap = one_trade(2026, "2026-12-20", "XYZ", "5", "-500.00", "OPENING");
        write(&store, &rel(2026, "schw"), &snap).unwrap();
        store
            .backend()
            .write_file(&rel(2027, "schw"), "{\"schema\": \"tax-trades/v1\", trunca")
            .unwrap();
        let all = read_with_history(&store, 2026).unwrap();
        let h = all[0].history.as_ref().unwrap();
        assert_eq!(h.next_year, NextYear::Unreadable);
        let r = crate::estimate::realized::compute(&all, "2026-12-31");
        assert!(r
            .warnings
            .iter()
            .any(|w| w.code == "realized_next_year_unreadable"
                && w.message.contains("trades/2027/schw.json")));
    }

    /// A torn prior-year capture stops the history there, named unreadable,
    /// and the close stays unmatched.
    #[test]
    fn a_torn_prior_year_capture_stops_the_history() {
        let tmp = tempfile::tempdir().unwrap();
        let store = store_at(tmp.path());
        let snap = one_trade(2026, "2026-06-01", "XYZ", "-10", "1500.00", "CLOSING");
        write(&store, &rel(2026, "schw"), &snap).unwrap();
        store
            .backend()
            .write_file(&rel(2025, "schw"), "{\"schema\": \"tax-trades/v1\", trunca")
            .unwrap();
        let all = read_with_history(&store, 2026).unwrap();
        assert_eq!(
            all[0].history.as_ref().unwrap().gap,
            HistoryGap {
                year: 2025,
                unreadable: true
            }
        );
        let r = crate::estimate::realized::compute(&all, "2026-12-31");
        assert_eq!(r.unmatched_closes, 1);
        let w = r
            .warnings
            .iter()
            .find(|w| w.code == "realized_missing_history")
            .expect("the torn year is named");
        assert!(
            w.message.contains("trades/2025/schw.json is unreadable"),
            "{}",
            w.message
        );
    }

    /// The capture that bounds the carried lots: the earliest inside the
    /// year the trades cover, else the earliest in the next year its
    /// capture covers, else the latest before the year that the history
    /// reaches past.
    #[test]
    fn holdings_candidates_take_the_captures_the_trades_cover() {
        let dates: Vec<String> = [
            "2027-02-01",
            "2027-01-10",
            "2026-11-01",
            "2026-08-01",
            "2026-03-01",
            "2025-12-15",
            "2025-06-01",
            "2023-05-01",
        ]
        .map(String::from)
        .to_vec();
        let pick = |trades, next, gap| holdings_candidates(&dates, 2026, trades, next, gap);
        assert_eq!(
            pick(Some("2026-09-01"), Some("2027-01-31"), 2024),
            [
                "2026-03-01",
                "2026-08-01",
                "2027-01-10",
                "2025-12-15",
                "2025-06-01"
            ]
        );
        // A capture past what the trades cover is not evidence.
        assert_eq!(
            pick(Some("2026-02-01"), None, 2024),
            ["2025-12-15", "2025-06-01"]
        );
        // Before the year, only past the history's gap.
        assert_eq!(pick(Some("2026-02-01"), None, 2025), Vec::<String>::new());
    }

    /// The candidates are read in rounds of 1, 2, 4, 8… across providers,
    /// and each provider's evidence is the one a capture-at-a-time walk
    /// finds: a serving capture in the third round, a provider none of whose
    /// captures serves, an unreadable capture before a serving one, a
    /// provider whose first candidate serves, and one with no candidate.
    /// Whether the first round comes from the read-ahead or not.
    #[test]
    fn holdings_read_in_growing_rounds_match_a_capture_at_a_time() {
        let tmp = tempfile::tempdir().unwrap();
        let store = store_at(tmp.path());
        let put = |provider: &str, day: u32, capped: bool| {
            let date = format!("2026-03-{day:02}");
            let book = json!({
                "items": [ { "symbol": "XYZ", "quantity": day.to_string() } ],
                "truncated": capped,
            });
            let snap = crate::positions::assemble(
                provider,
                &date,
                crate::positions::PositionKind::Asset,
                &[("position-list/v1", book)],
            );
            crate::positions::write(&store, &crate::positions::rel(&date, provider), &snap)
                .unwrap();
            date
        };
        // schw: page-capped for six captures, the seventh serves (round 3).
        let schw: Vec<String> = (1..=10).map(|d| put("schw", d, d < 7)).collect();
        // rhd: every capture page-capped.
        let rhd: Vec<String> = (1..=5).map(|d| put("rhd", d, true)).collect();
        // m1f: a capture that does not parse, then one that serves.
        let m1f: Vec<String> = (1..=3).map(|d| put("m1f", d, false)).collect();
        std::fs::write(
            tmp.path().join(crate::positions::rel(&m1f[0], "m1f")),
            "not json",
        )
        .unwrap();
        // alp: the first candidate serves.
        let alp: Vec<String> = (1..=4).map(|d| put("alp", d, false)).collect();
        let providers = ["schw", "rhd", "m1f", "alp", "sfi"];
        let candidates = vec![schw, rhd, m1f, alp, Vec::new()];
        let positions = crate::positions::dated(&store, None).unwrap();

        let one_at_a_time: Vec<Holdings> = providers
            .iter()
            .zip(&candidates)
            .map(|(provider, dates)| {
                let mut why = None;
                for date in dates {
                    let Some(snap) =
                        crate::positions::read_snapshot(&store, date, provider).unwrap()
                    else {
                        why = Some(UnverifiedReason::Unreadable {
                            as_of: date.clone(),
                        });
                        continue;
                    };
                    match crate::positions::held_book(&snap, date) {
                        Ok(book) => return Holdings::Snapshot(book),
                        Err(reason) => why = Some(reason),
                    }
                }
                Holdings::Unverified(why.unwrap_or(UnverifiedReason::NoCapture))
            })
            .collect();
        let as_of = |h: &Holdings| match h {
            Holdings::Snapshot(book) => book.as_of.clone(),
            Holdings::Unverified(why) => format!("{why:?}"),
        };
        assert_eq!(
            one_at_a_time.iter().map(as_of).collect::<Vec<_>>(),
            [
                "2026-03-07".to_string(),
                format!(
                    "{:?}",
                    UnverifiedReason::PageCapped {
                        as_of: "2026-03-05".into()
                    }
                ),
                "2026-03-02".to_string(),
                "2026-03-01".to_string(),
                format!("{:?}", UnverifiedReason::NoCapture),
            ]
        );

        let current: Vec<ProviderTrades> = Vec::new();
        for ahead in [
            read_ahead(&store, &providers, &candidates, &current, &positions),
            crate::positions::ReadAhead::default(),
        ] {
            let got =
                holdings_evidence(&store, &providers, &candidates, &positions, &ahead).unwrap();
            assert_eq!(got, one_at_a_time);
        }
    }

    /// The reader attaches the holdings evidence, and the engine closes the
    /// carried lot the capture rules out: the year's sale matches the year's
    /// buy, short-term.
    #[test]
    fn read_with_history_reconciles_against_the_positions_capture() {
        let tmp = tempfile::tempdir().unwrap();
        let store = store_at(tmp.path());
        let mut captures = vec![(
            2025,
            one_trade(2025, "2025-03-02", "XYZ", "10", "-1000.00", "OPENING"),
        )];
        let year = json!({
            "schema": "brokerage-transaction-list/v1",
            "items": [
                { "id": "b", "date": "2026-02-02", "type": "TRADE", "symbol": "XYZ",
                  "quantity": "5", "net_amount": { "amount": "-600.00", "currency": "USD" },
                  "position_effect": "OPENING", "status": "VALID" },
                { "id": "s", "date": "2026-04-01", "type": "TRADE", "symbol": "XYZ",
                  "quantity": "-5", "net_amount": { "amount": "700.00", "currency": "USD" },
                  "position_effect": "CLOSING", "status": "VALID" }
            ]
        });
        captures.push((
            2026,
            assemble(
                "schw",
                2026,
                "2026-09-01",
                &[("brokerage-transaction-list/v1", year)],
                &[],
            ),
        ));
        for (y, snap) in &captures {
            write(&store, &rel(*y, "schw"), snap).unwrap();
        }
        let figures = |store: &Store| {
            let all = read_with_history(store, 2026).unwrap();
            crate::estimate::realized::compute(&all, "2026-12-31")
        };
        // No positions capture yet: the lot is kept, and named.
        let r = figures(&store);
        assert_eq!(r.long_term.money().amount, "200.00");
        assert_eq!(
            r.history[0].unverified.as_ref().map(|u| u.reasons.clone()),
            Some(vec![UnverifiedReason::NoCapture])
        );
        assert!(r
            .warnings
            .iter()
            .any(|w| w.code == "realized_carried_lots_unverified"));
        // A net-worth-only capture cannot bound it either.
        let worth_only = crate::positions::assemble(
            "schw",
            "2026-05-01",
            crate::positions::PositionKind::Asset,
            &[("net-worth/v1", json!({ "items": [] }))],
        );
        crate::positions::write(
            &store,
            &crate::positions::rel("2026-05-01", "schw"),
            &worth_only,
        )
        .unwrap();
        let r = figures(&store);
        assert_eq!(
            r.history[0].unverified.as_ref().map(|u| u.reasons.clone()),
            Some(vec![UnverifiedReason::NoPerSymbolFeed {
                as_of: "2026-05-01".into()
            }])
        );
        // A per-symbol capture holding none rules the carried lot out.
        let held = crate::positions::assemble(
            "schw",
            "2026-06-01",
            crate::positions::PositionKind::Asset,
            &[(
                "position-list/v1",
                json!({ "items": [ { "symbol": "OTHER", "quantity": "3" } ] }),
            )],
        );
        crate::positions::write(&store, &crate::positions::rel("2026-06-01", "schw"), &held)
            .unwrap();
        let r = figures(&store);
        assert_eq!(r.long_term.money().amount, "0.00");
        assert_eq!(r.short_term.money().amount, "100.00");
        assert_eq!(r.phantom_lots.len(), 1);
        assert_eq!(r.history[0].holdings_as_of.as_deref(), Some("2026-06-01"));
        assert!(r.warnings.iter().any(|w| w.code == "realized_phantom_lots"));
    }

    #[test]
    fn read_of_no_captures_is_empty_not_an_error() {
        let tmp = tempfile::tempdir().unwrap();
        let store = store_at(tmp.path());
        assert!(read_trades(&store, 2026).unwrap().is_empty());
    }

    /// A capture file that fails to PARSE (truncated/half-synced bytes) reads
    /// back loud — an unreadable-source row named after the file — not as
    /// "no capture exists". Without this, a torn Drive sync would silently
    /// drop a brokerage from the realized figure, and the derived fill would
    /// write the understated aggregate into the scenario.
    #[test]
    fn a_torn_capture_file_reads_back_loud_not_missing() {
        let tmp = tempfile::tempdir().unwrap();
        let store = store_at(tmp.path());
        store
            .backend()
            .write_file(&rel(2026, "schw"), "{\"schema\": \"tax-trades/v1\", trunca")
            .unwrap();
        let all = read_trades(&store, 2026).unwrap();
        assert_eq!(all.len(), 1);
        assert_eq!(all[0].provider, "schw", "the filename names the provider");
        assert_eq!(all[0].unreadable_sources, 1);
        assert!(all[0].trades.is_empty());
        // …so the engine names the gap instead of computing around it.
        let r = crate::estimate::realized::compute(&all, "2026-12-31");
        assert!(r
            .warnings
            .iter()
            .any(|w| w.code == "realized_unreadable_capture"));
        // The raw read has no snapshot to hand back for a torn file — it
        // NAMES the torn provider instead, so the fill can refuse rather
        // than aggregate around it.
        let (raw, torn) = read_captures(&store, 2026).unwrap();
        assert!(raw.is_empty());
        assert_eq!(torn, ["schw".into()]);
    }
}
