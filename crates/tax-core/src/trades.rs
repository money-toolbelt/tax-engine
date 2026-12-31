//! The **trades** store reader — the collector's third capture (`tax pull`
//! in the predecessor), feeding realized capital gains.
//!
//! Where the pull registry lifts one or two published *figures* into the
//! scenario and `positions.rs` reads a provider's balance-sheet *position*,
//! this module reads a brokerage's full **transaction feed** for a tax year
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
//! **Fetching is the collector's.** It fetches each provider's span, reuses
//! the months it stored before, and refuses a capture with a failed read
//! (a partial year stored as complete would silently understate realized
//! gains). tax-core reads the stored capture and lifts its rows; the
//! registry keeps the commands and the shape revisions only so the reader
//! and the collector agree on what a capture holds.
//!
//! This module parses the provider schema into the engine's typed
//! [`realized::Trade`] rows (mechanical lifting, counted when a row can't be
//! lifted); ALL arithmetic and judgement — pairing, sign validation,
//! exclusions — live in the pure `estimate::realized`, offline-tested.

use std::collections::BTreeMap;

use crate::error::CliError;
use serde_json::Value;
#[cfg(test)]
use serde_json::{json, Map};

use crate::capture_store::{self, CaptureFile};
use crate::estimate::account_tax::{AccountTax, WashOwner};
use crate::estimate::realized::{
    FeedGap, GapCause, HistoryGap, Holdings, LotHistory, NextYear, ProviderTrades, Trade,
    UnverifiedReason, WashOnlyTrade,
};

use crate::store::Store;

// The lift layer — decoding each provider's row dialect into the engine's
// typed [`realized::Trade`]s — lives in its own submodule: how spans are
// FETCHED and how a provider's JSON is DECODED change for different reasons,
// and the queued work (rhd events, m1f lots) all lands on the decoding side.
mod lift;
mod wfr_lots;
pub use lift::Lifted;
use lift::{
    legacy_lift, lift_alp_activity_row, lift_brokerage_row, lift_rhd_acats_row,
    lift_rhd_equity_row, lift_rhd_option_event_row, lift_rhd_option_row, lift_rhd_split_row,
};

/// The schema a trades capture is tagged with — self-describing, like every
/// persisted artifact here, so a stray JSON in the tree is never mistaken for
/// a capture and the reader has a defined skip when the shape changes.
pub const TRADES_SCHEMA: &str = "tax-trades/v1";

/// The schema `rhd transfers acats` answers: Robinhood's ACATS transfers,
/// one item per transfer with its asset legs (robinhood-cli docs/api.md).
pub const RHD_ACATS_SCHEMA: &str = "acats-transfer-list/v1";

/// The schema `rhd transactions splits` answers: the stock splits paid
/// into each account (robinhood-cli docs/api.md §3.15, rhd 0.8.0).
pub const RHD_SPLITS_SCHEMA: &str = "split-payment-list/v1";

/// The root of the year-scoped trades store, under the data root.
pub const DIR: &str = crate::capture_store::TRADES_DIR;

/// One capture window with its fetch provenance: the inclusive ISO bounds and
/// the date the window's rows were **actually read from the provider** (a
/// reused month carries its original fetch date forward, so the stored
/// artifact never overstates freshness). Named fields, deliberately — three
/// same-typed ISO strings in a tuple would let a swapped `until`/`fetched`
/// compile into an envelope that silently misstates freshness. On disk it is
/// the 3-element array `[since, until, fetched]`, and a fourth element, the
/// list of `{code, message}` warnings, when the read of that month carried
/// any.
///
/// The collector's write side, kept here for the tests that build captures.
#[cfg(test)]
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

// --------------------------------------------------------- the source registry

/// One provider whose year of transactions `tax pull` captures, keyed by the
/// entity registry's `source_cli`. BOTH sides are registry-driven: each
/// [`TradeCommand`] carries the data command to run AND the reader that
/// decodes its rows (`lift` — family schema names are not provider-unique,
/// so the reader rides the row, resolved per provider + schema; a
/// de-registered provider's stored history falls back to
/// [`lift::legacy_lift`]'s provider-qualified pairs). A payload with no
/// reader reads back LOUD (`unreadable_sources` → a
/// `realized_unreadable_capture` warning; a whole-history feed left out
/// for want of a year or for repeating counts in `unscoped_feeds` or
/// `repeated_feeds` instead, and `ProviderTrades::unreadable_total` sums
/// all three), never as a silently-empty figure.
pub struct TradeSource {
    pub source_cli: &'static str,
    /// The data command(s) the capture runs over each fetched span — a
    /// provider that splits its feeds (Robinhood: equities and options are
    /// separate endpoints) contributes one [`TradeCommand`] per feed, each
    /// stored verbatim under its own schema in the envelope's `sources`.
    pub commands: &'static [TradeCommand],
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
    /// the collector checks that every account the stored rows name is
    /// still listed, and pulls fresh when one is not, so one account never
    /// books as two. `None` skips the check.
    pub account_list: Option<&'static [&'static str]>,
}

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
    /// revision under `revisions`, and the collector never reuses a stored
    /// month taken at another revision, so a store from before the change is
    /// pulled fresh once instead of keeping the old rows.
    pub revision: u32,
    /// The command answers the provider's whole history whatever the span
    /// (a tax-lot export, not a dated feed): each capture keeps only the
    /// trades dated in its own year ([`provider_trades`]), so a purchase or
    /// a sale is read from one year's capture however many years' captures
    /// hold its row. Such a feed declares no `day_keys`, so the collector
    /// never reuses its stored months: every pull reads it whole, once. Its
    /// rows carry no `id` a fold could drop repeats by, so the collector
    /// records the feed in the capture's `single_read` list; a capture of
    /// two or more windows without that word is left out
    /// (`ProviderTrades::repeated_feeds`).
    pub whole_history: bool,
    /// The reader's sentence on how it apportions a multi-leg order its
    /// fills cannot price, and the remedy — for the engine's estimate
    /// warning, declared beside the reader whose rule it names (like
    /// `caveat`).
    pub leg_estimate_note: Option<&'static str>,
}

/// The family brokerage profile's trade feed (`crate::brokerage`): `<cli>
/// transactions list --type TRADE` over the span, schw's default. etrd and
/// fid read [`DELIVERY_COMMANDS`] instead, deliveries included.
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
    whole_history: false,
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
    whole_history: false,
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
    whole_history: false,
    leg_estimate_note: None,
    lift: lift_brokerage_row,
    caveat: None,
}];

/// SoFi Invest's trade feed (sofi-cli v0.4.0, `sfi invest transactions
/// list`): the brokerage profile's rows and deliveries, under the `invest`
/// group because `sfi transactions` is SoFi's bank feed. Every row names its
/// account ([`crate::stamps::SFI`]). SoFi's feed has no opening/closing flag;
/// sfi reads the account's whole history on every call and decides each
/// option trade's effect by replaying it, so one read serves any window.
/// Splits are `split` legs sharing a `corporate_action_id`, with no
/// `split_ratio` (SoFi states none); an expiry or assignment is a
/// `RECEIVE_AND_DELIVER` row and the assigned shares a `TRADE` carrying
/// `option_event`. An open option a corporate action re-keyed to an adjusted
/// root has no row: sfi warns `adjusted-contract` with both symbols.
const SFI_INVEST_COMMANDS: &[TradeCommand] = &[TradeCommand {
    command: |since, until| {
        vec![
            "invest".into(),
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
    per_response_fields: &["total"],
    revision: 0,
    whole_history: false,
    leg_estimate_note: None,
    lift: lift_brokerage_row,
    caveat: None,
}];

/// SoFi Invest (sfi): the brokerage profile's rows under `sfi invest`. Not a
/// [`crate::brokerage::Brokerage`]: sfi's position source is SoFi's bank
/// net worth with the Invest holdings beside it, not the profile's pair.
pub const SFI_INVEST: TradeSource = TradeSource {
    source_cli: "sfi",
    commands: SFI_INVEST_COMMANDS,
    account: Some(crate::stamps::SFI),
    account_list: Some(&["invest", "accounts", "list", "--json"]),
};

/// The trade source of a broker on the family brokerage profile: every
/// field but the account reading and which rows it keeps is the profile's.
pub const fn brokerage_source(b: &crate::brokerage::Brokerage) -> TradeSource {
    TradeSource {
        source_cli: b.cli,
        commands: match b.transactions {
            crate::brokerage::TransactionFeed::Trades => BROKERAGE_COMMANDS,
            crate::brokerage::TransactionFeed::TradesAndDeliveries => DELIVERY_COMMANDS,
            crate::brokerage::TransactionFeed::Every => EVERY_ROW_COMMANDS,
        },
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
/// carries five commands (equity orders, option orders, option events,
/// ACATS transfers and stock splits), each stored under its own schema in
/// one capture file; a capture missing any of them names it in
/// `missing_feeds`. A capture with the splits feed reads as unreadable to
/// a reader built before it, so every reader (the portal's wasm build
/// among them) is upgraded before the collector writes it. Windows are
/// pinned on BOTH ends so a capture cannot bleed outside its tax year.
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
    // SoFi Invest (sfi): the profile's rows and deliveries under `invest`.
    SFI_INVEST,
    // Robinhood — the provider splits equities from options (for
    // an options-heavy account the options feed is most of the realized
    // P/L), robinhood-cli docs/api.md §3.4/§3.4.1. Captured once a
    // Robinhood entity with `source_cli: rhd` exists.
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
                whole_history: false,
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
                whole_history: false,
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
                whole_history: false,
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
                whole_history: false,
                leg_estimate_note: None,
                lift: lift_rhd_acats_row,
                caveat: None,
            },
            // Stock splits paid into each account (robinhood-cli
            // `transactions splits`, rhd 0.8.0, live-verified 2026-12-14):
            // neither order feed records a split, so without this read a
            // replay sells shares a forward split added and never bought.
            // Each row lifts to the split engine's two legs, the old shares
            // out and the new in, with the ratio the row states.
            TradeCommand {
                command: |since, until| {
                    vec![
                        "transactions".into(),
                        "splits".into(),
                        "--since".into(),
                        since.into(),
                        "--until".into(),
                        until.into(),
                        "--all-accounts".into(),
                        "--json".into(),
                    ]
                },
                schema: RHD_SPLITS_SCHEMA,
                day_keys: &["date"],
                per_response_fields: &["next_cursor", "total"],
                revision: 1,
                whole_history: false,
                leg_estimate_note: None,
                lift: lift_rhd_split_row,
                caveat: None,
            },
        ],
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
            whole_history: false,
            leg_estimate_note: None,
            lift: lift_alp_activity_row,
            caveat: Some(
                "alp option-event activities (OPEXP/OPASN/OPEXC) are not fetched — an \
                 expired-unclosed alp option cannot be resolved without them",
            ),
        }],
        account: None,
        account_list: None,
    },
    // Wealthfront (wfr): no trade feed, so its two tax-lot exports, every
    // account's but the cash accounts' (wealthfront-cli docs/api.md §4.1).
    // A closed lot is its purchase and its sale, an open lot its purchase,
    // each naming its lot ([`wfr_lots`]).
    TradeSource {
        source_cli: "wfr",
        commands: &[
            TradeCommand {
                command: |_, _| {
                    ["lots", "closed", "--all-accounts", "--json"]
                        .map(String::from)
                        .to_vec()
                },
                schema: wfr_lots::CLOSED_SCHEMA,
                day_keys: &[],
                per_response_fields: &[],
                revision: 0,
                whole_history: true,
                leg_estimate_note: None,
                lift: wfr_lots::lift_closed_lot,
                caveat: None,
            },
            TradeCommand {
                command: |_, _| {
                    ["lots", "open", "--all-accounts", "--json"]
                        .map(String::from)
                        .to_vec()
                },
                schema: wfr_lots::OPEN_SCHEMA,
                day_keys: &[],
                per_response_fields: &[],
                revision: 0,
                whole_history: true,
                leg_estimate_note: None,
                lift: wfr_lots::lift_open_lot,
                caveat: None,
            },
        ],
        account: Some(crate::stamps::WFR),
        account_list: None,
    },
];

/// Whether an earlier year's capture of a provider with a whole-history
/// feed ([`TradeCommand::whole_history`]) was taken on or before that
/// year's last day: the feed may then lack the year's later sales, and its
/// open lots would be carried in though they were sold. `as_of` is a day,
/// so a capture taken on the last day may miss that day's sales. Such a
/// capture ends the history walk as a gap (`GapCause::TakenEarly`), whose
/// warning names the re-pull. A capture that names no date is judged taken
/// early.
fn taken_early(prior: &ProviderTrades, year: u16) -> bool {
    let whole =
        source_for(&prior.provider).is_some_and(|s| s.commands.iter().any(|c| c.whole_history));
    let year_end = format!("{year}-12-31");
    whole
        && prior
            .as_of
            .as_deref()
            .is_none_or(|d| d <= year_end.as_str())
}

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
/// (newest-first, deduplicated by id; a [`TradeCommand::whole_history`]
/// feed is read once per pull and never folded) rather than one wire
/// response, and the
/// envelope records the `windows` the union was assembled from — each as
/// `[since, until, fetched]`, where `fetched` is the date that window's rows
/// were actually read from the provider (a reused month keeps its original
/// date, so a mostly-reused capture written today does NOT claim today's
/// freshness for months last read weeks ago). Omitted when empty — a
/// hand-assembled capture simply has none. The top-level `as_of` remains the
/// assembly date. A feed the registry takes at a nonzero shape revision
/// ([`TradeCommand::revision`]) is recorded under `revisions`. Pure/IO-free.
///
/// The collector's write side, kept here for the tests that build captures.
#[cfg(test)]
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
    // the collector's month reuse checks, written by the one builder of the
    // envelope.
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
/// A reused month does not age the capture. The collector reuses a month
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
/// that hasn't begun has no trades). The collector fetches by these
/// windows, and a capture's `windows` are recorded by them; the boundary
/// dates, February in a leap year included, are tested here.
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

/// Keep a damaged book in the store's unreadable list under its filename.
/// A wrong year or broker must never be silently used as a different book.
pub(crate) fn valid_envelope(snap: &Value, year: Option<u16>, provider: &str) -> bool {
    year.is_some_and(|y| snap["year"].as_u64() == Some(u64::from(y)))
        && snap["provider"].as_str() == Some(provider)
        && snap["sources"].as_object().is_some_and(|s| !s.is_empty())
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
/// `realized_unreadable_capture` warning (gate on
/// `ProviderTrades::unreadable_total`, which also counts the whole-history
/// feeds left out).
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
            // A tagged capture always lifts: one that `provider_trades`
            // cannot read (no `sources` object) is named as unreadable.
            CaptureFile::Snapshot(snap) => out.push(provider_trades(&snap).unwrap_or_else(|| {
                ProviderTrades {
                    provider: snap
                        .get("provider")
                        .and_then(Value::as_str)
                        .unwrap_or_default()
                        .to_string(),
                    unreadable_sources: 1,
                    ..ProviderTrades::default()
                }
            })),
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

/// A capture whose feeds carry a warning, or whose rows were left out, may
/// be short.
fn read_short(pt: &ProviderTrades) -> bool {
    !pt.feed_warnings.is_empty() || left_out(pt) > 0
}

/// Rows of a capture left out of its book: malformed, with no state, or
/// with no symbol.
fn left_out(pt: &ProviderTrades) -> usize {
    pt.malformed_rows + pt.unknown_state_rows + pt.unidentified.rows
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
                Some(p) if p.unreadable_total() == 0 && !taken_early(&p, y) => {
                    current[i].absent_feed = current[i].absent_feed.or(p.absent_feed);
                    if read_short(&p) {
                        current[i].short_history.push(y);
                    }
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
                    let cause = match &found {
                        None => GapCause::Missing,
                        Some(p) if p.unreadable_total() == 0 => GapCause::TakenEarly,
                        Some(_) => GapCause::Unreadable,
                    };
                    gaps[i] = Some(HistoryGap { year: y, cause });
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
                .filter(|n| n.unreadable_total() == 0)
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
                    if n.unreadable_total() == 0 {
                        pt.absent_feed = pt.absent_feed.or(n.absent_feed);
                        if read_short(&n) {
                            pt.short_history.push(year.saturating_add(1));
                        }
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
            cause: GapCause::Missing,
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
/// exists to prevent, one level up. tax-core does not refuse for the
/// caller: a caller that fills from these captures must refuse to fill
/// while the torn list is not empty.
pub fn read_captures(
    store: &Store,
    year: u16,
) -> Result<(Vec<Value>, Vec<capture_store::Unread>), CliError> {
    capture_store::read_year_split(store, DIR, year, TRADES_SCHEMA)
}

/// A missing file never reaches the torn-file check. Check the provider
/// dates in the previous stamps before quoting or applying a new balance.
/// A closed provider can still have contributed to those amounts. A book
/// whose feeds carry a warning, or whose rows were left out (malformed,
/// with no state or no symbol), may be short, so it is refused too, and so
/// is one whose lot history read such a capture
/// ([`ProviderTrades::short_history`]).
///
/// [`check_replayed`] runs after the replay;
/// [`crate::estimate::reprice_from_trades`] runs both.
pub(crate) fn check_replay(
    books: &[ProviderTrades],
    scenario: &crate::estimate::scenario::Scenario,
) -> Result<(), CliError> {
    use crate::dates;
    use crate::estimate::scenario::TRADES_FILL_SOURCE;
    let mut captures = BTreeMap::new();
    for book in books {
        if let Some(feed) = book.absent_feed {
            return Err(CliError::Other(format!("missing {feed} in stored trades or lot history for {}. Restore the complete capture before replaying",book.provider)));
        }
        if let Some(gap) = book
            .history
            .as_ref()
            .map(|h| h.gap)
            .filter(|g| g.cause == GapCause::TakenEarly)
        {
            let provider = crate::accounts::split(&book.provider).0;
            return Err(CliError::Other(format!(
                "the {} capture for {} was taken on or before that year's last day, so its \
                 open lots may have been sold since. Re-pull it with `tax pull --year {} --only trades \
                 --provider {provider} --force` before replaying",
                gap.year, book.provider, gap.year
            )));
        }
        if book.unreadable_total() > 0
            || book.history.as_ref().is_some_and(|h| {
                h.gap.cause == GapCause::Unreadable || matches!(h.next_year, NextYear::Unreadable)
            })
        {
            return Err(CliError::Other(format!(
                "unreadable trade source or lot history for {}",
                book.provider
            )));
        }
        if !book.feed_warnings.is_empty() {
            return Err(CliError::Other(format!(
                "the stored trades for {} carry a feed warning, so they may be incomplete. Pull a complete capture before replaying",
                book.provider
            )));
        }
        let dropped = left_out(book);
        if dropped > 0 {
            return Err(CliError::Other(format!(
                "{dropped} row(s) of the stored trades for {} were left out (malformed, or with no state or symbol). Pull a complete capture before replaying",
                book.provider
            )));
        }
        if let Some(y) = book.short_history.first() {
            return Err(CliError::Other(format!(
                "the {y} capture behind the lot history for {} carries a feed warning or left rows out, so its lots may be incomplete. Pull a complete capture for {y} before replaying",
                book.provider
            )));
        }
        let date = book
            .as_of
            .as_deref()
            .and_then(|d| dates::parse_iso(d).ok())
            .ok_or_else(|| {
                CliError::Other(format!(
                    "missing or invalid capture date for {}",
                    book.provider
                ))
            })?;
        captures.insert(&book.provider, date);
    }
    for stamp in scenario
        .pulled
        .iter()
        .flat_map(|m| m.values())
        .filter(|s| s.provider == TRADES_FILL_SOURCE)
    {
        let prior = stamp.captures.as_ref().filter(|c| !c.is_empty()).ok_or_else(|| {
            CliError::Other("a saved trade figure lacks its provider dates. Reconcile the original captures before replaying".into())
        })?;
        for (provider, date) in prior {
            if !matches!((captures.get(provider), dates::parse_iso(date)),
                (Some(now), Ok(then)) if *now >= then)
            {
                return Err(CliError::Other(format!(
                    "stored trades for {provider} are missing or older than the scenario. Restore the capture before replaying"
                )));
            }
        }
    }
    Ok(())
}

/// After the replay: sales it found no lot for mean basis it could not see,
/// most often an earlier year's capture that is missing rather than torn
/// (a household's first captured year reads the same way, so the gap
/// itself is not refused). Its figure would then understate the gain, so
/// a scenario with a trade-stamped gain is not repriced from it.
pub(crate) fn check_replayed(
    realized: &crate::estimate::realized::RealizedYtd,
    scenario: &crate::estimate::scenario::Scenario,
) -> Result<(), CliError> {
    let stamped = scenario.pulled.as_ref().is_some_and(|m| {
        m.values()
            .any(|s| s.provider == crate::estimate::scenario::TRADES_FILL_SOURCE)
    });
    if stamped && realized.unmatched_closes > 0 {
        return Err(CliError::Other(format!(
            "{} sale(s) in the stored trades found no lot to close, so an earlier year's capture may be missing. Restore it before replaying",
            realized.unmatched_closes
        )));
    }
    Ok(())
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

/// The year a feed's trades are scoped to: `Ok(None)` for a dated feed,
/// read as it stands; the capture's `year` for a whole-history feed
/// ([`TradeCommand::whole_history`]), which keeps the trades dated in it;
/// and `Err(schema)` when such a capture names no year, so the feed is
/// left out (`ProviderTrades::unscoped_feeds`), never read as having no
/// trades.
fn capture_year(
    command: Option<&TradeCommand>,
    snapshot: &Value,
) -> Result<Option<u64>, &'static str> {
    match command.filter(|c| c.whole_history) {
        None => Ok(None),
        Some(whole) => snapshot["year"].as_u64().map(Some).ok_or(whole.schema),
    }
}

/// Whether a capture holds a whole-history feed from one read: its
/// envelope lists the schema in `single_read`, or it records at most one
/// window (a hand-assembled capture, or one span). A feed answering every
/// year at once whose rows carry no `id` cannot show a fold of several
/// reads in its rows, so the collector's word is the test.
fn read_once(snapshot: &Value, schema: &str) -> bool {
    let windows = snapshot["windows"].as_array().map_or(0, Vec::len);
    windows < 2
        || snapshot["single_read"]
            .as_array()
            .is_some_and(|l| l.iter().any(|s| s.as_str() == Some(schema)))
}

/// Lift a stored `tax-trades/v1` capture into the engine's typed rows.
/// `None` only when the JSON is not a correctly-tagged capture at all (an
/// impostor file). A *tagged* capture always lifts to a `ProviderTrades`: the
/// reader dispatches on each stored source's **own schema key** (the capture
/// is self-describing, so this works even for a provider no longer in the
/// registry), and a payload under a schema it has no lift for is COUNTED in
/// `unreadable_sources` — which the engine turns into a
/// `realized_unreadable_capture` warning; a whole-history feed left out as
/// unscoped or repeated is counted in `unscoped_feeds` or `repeated_feeds`
/// instead (`realized_unscoped_capture`, `realized_repeated_feed`), and
/// `ProviderTrades::unreadable_total` sums all three — never a silent skip that would let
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
        unreadable_sources: usize::from(sources.is_empty()),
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
    // The pull that takes this capture again, as `WarnedCapture::reread`
    // names it.
    let reread = format!(
        "tax pull {}--only trades --provider {} --force",
        snapshot
            .get("year")
            .and_then(Value::as_u64)
            .map_or(String::new(), |y| format!("--year {y} ")),
        pt.provider
    );
    // A feed the registry declares that the capture lacks was registered
    // after the capture was taken: its rows are absent from the figure, so
    // the gap is named rather than read as "nothing happened".
    if let Some(src) = source_for(&pt.provider) {
        for command in src.commands {
            if !sources.contains_key(command.schema) {
                pt.absent_feed.get_or_insert(command.schema);
                pt.missing_feeds.push(command.schema.to_string());
                caveats.push(format!(
                    "the stored capture predates its {} feed — run `{reread}` with a \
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
                     {}), so rows the current read carries are absent — run `{reread}` with \
                     a current `{}`",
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
        let (Some(lift), Some(rows)) = (lift, rows) else {
            pt.unreadable_sources += 1;
            continue;
        };
        // Whether this feed's read asks for deliveries: a delivery row it
        // serves with no `activity_type`, or with one in the broker's own
        // words, then comes from a CLI that predates the family's
        // corporate-action words, and could be a split or an expiry the
        // figure cannot see.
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
        let year = match capture_year(command, snapshot) {
            Ok(year) => year,
            Err(schema) => {
                pt.unscoped_feeds.push(schema);
                continue;
            }
        };
        if let Some(whole) = command.filter(|_| year.is_some()) {
            if !read_once(snapshot, whole.schema) {
                pt.repeated_feeds.push(whole.schema);
                continue;
            }
        }
        // `None`: a row of another year's purchase or sale, left to that
        // year's capture.
        let lift_scoped = |row: &Value| match year {
            Some(y) => lift(row).dated_in(y),
            None => Some(lift(row)),
        };
        for row in rows.iter().rev() {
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
                let Some(lifted) = lift_scoped(row) else {
                    continue; // another year's purchase or sale
                };
                match lifted {
                    Lifted::Trade(t) | Lifted::OptionEvent(t) | Lifted::ShareLeg(t) => {
                        pt.wash_only.push(kept(t))
                    }
                    Lifted::Legs { trades, .. } => {
                        pt.wash_only.extend(trades.into_iter().map(kept))
                    }
                    // A row that does not read may be a purchase that washes
                    // a taxable loss (Rev. Rul. 2008-5): counted with the
                    // taxable rows that do not read, so the warnings name it.
                    Lifted::Malformed => pt.malformed_rows += 1,
                    Lifted::UnknownState => pt.unknown_state_rows += 1,
                    Lifted::Unidentified(cash) => {
                        pt.unidentified.rows += 1;
                        pt.unidentified.cash += cash;
                    }
                    // No purchase in these.
                    Lifted::NonTrade | Lifted::Unexecuted | Lifted::TransferFee { .. } => {}
                }
                continue;
            }
            let Some(lifted) = lift_scoped(row) else {
                continue; // another year's purchase or sale
            };
            match lifted {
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
                        && unclassed_delivery(row.get("activity_type").and_then(Value::as_str));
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
            "{unclassed_deliveries} delivery row(s) carry no `activity_type`, or one in the \
             broker's own words, so a split or option expiry among them is not applied — update \
             `{}` and run `{reread}`",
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

/// Whether an option symbol is a call (`true`) or a put: the canonical
/// contract key the lifts build (`ROOT YYYY-MM-DD call|put STRIKE`), or a
/// raw OCC symbol by the letter before its eight strike digits.
fn occ_put_call(symbol: &str) -> Option<bool> {
    if let Some(id) = crate::contract::ContractId::parse(symbol) {
        return Some(id.is_call());
    }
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

/// A delivery row whose CLI predates the family's corporate-action words:
/// no `activity_type`, or a broker's own wording for an option event
/// ("Option Expired", which an etrd before 0.2.0 sent) in place of the
/// family's `expiration`, `assignment` or `exercise`.
fn unclassed_delivery(activity: Option<&str>) -> bool {
    let Some(a) = activity else {
        return true;
    };
    let lower = a.to_ascii_lowercase();
    let names_event = ["expir", "assign", "exercis"]
        .iter()
        .any(|w| lower.contains(w));
    names_event && !matches!(a, "expiration" | "assignment" | "exercise")
}

/// An option symbol's strike in cents: the canonical key's strike, or a
/// raw OCC symbol's last eight digits (thousandths of a dollar).
fn occ_strike_cents(symbol: &str) -> Option<i64> {
    if let Some(id) = crate::contract::ContractId::parse(symbol) {
        return id.strike_cents();
    }
    let tail = symbol.get(symbol.len().checked_sub(8)?..)?;
    let thousandths: i64 = tail.parse().ok()?;
    Some(thousandths / 10)
}

#[cfg(test)]
mod replay_tests;
#[cfg(test)]
mod store_tests;
#[cfg(test)]
mod tests;
