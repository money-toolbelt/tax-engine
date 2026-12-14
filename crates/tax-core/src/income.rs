//! The **investment-income capture** reader: each linked brokerage's
//! dividend, interest and fund-distribution feeds for the tax year, as the
//! collector stored them VERBATIM (`tax-income/v1`), and the typed reader
//! that turns a stored capture into the pure summation's rows
//! (`estimate::investment_income`). This module reads; the collector pulls
//! and writes.
//!
//! The sibling of `trades.rs`, deliberately simpler: income feeds are tiny
//! (dozens of rows a year, not tens of thousands), so the collector reads
//! the whole year in ONE read per feed and stores it. What a capture keeps
//! from the trades capture is the discipline:
//!
//! - **Verbatim storage.** Provider DTOs land under their schema keys in the
//!   envelope's `sources`, Money strings untouched.
//! - **All-or-nothing per provider.** A split-feed provider (Robinhood:
//!   dividends and interest are separate endpoints) is stored only when
//!   EVERY feed answered — a capture holding dividends but silently missing
//!   interest would understate the household figure behind a fresh-looking
//!   file. A provider's own YTD total ([`FeedRead::InterestYtd`]) is the
//!   exception: it only cross-checks the rows, so a capture may hold the
//!   rows without it.
//! - **Readers ride the registry.** Family schema names are not
//!   provider-unique (`interest-list/v1` is emitted by rhd AND sfi with
//!   their own row shapes), so each feed's reader is keyed by
//!   (provider, schema); a stored payload with no reader reads back LOUD.

use crate::error::CliError;
use serde_json::Value;

use crate::capture_store;
use crate::estimate::account_tax::{AccountTax, RefuseReason};
use crate::estimate::amount::Amount;
use crate::estimate::investment_income::{
    self, IncomeKind, IncomeRow, InterestCapture, InterestProjection, InvestmentIncome, ProviderYtd,
};
use crate::store::Store;

/// The store directory (`income/<year>/<provider>.json`).
pub const DIR: &str = "income";
/// The envelope schema.
pub const INCOME_SCHEMA: &str = "tax-income/v1";

/// One provider's income feeds.
pub struct IncomeSource {
    pub source_cli: &'static str,
    pub commands: &'static [IncomeCommand],
}

/// One feed: the data command over a `[since, until]` span, the schema its
/// payload must be tagged with (and is stored under), and what the stored
/// payload is read as.
pub struct IncomeCommand {
    pub command: fn(since: &str, until: &str) -> Vec<String>,
    pub schema: &'static str,
    pub read: FeedRead,
}

/// What a feed contributes. Both readers are handed the PROVIDER too,
/// because a shared family schema (`interest-list/v1`: rhd and sfi) means a
/// shared reader, and what it types must still name its real source.
pub enum FeedRead {
    /// Income rows — the summed figures. Required: the capture is
    /// all-or-nothing across these feeds.
    Rows(fn(&Value, &str) -> Result<Vec<IncomeRow>, String>),
    /// The provider's own interest total for the year — a cross-check on
    /// the rows, never summed. Optional: a failed read is noted and the rows
    /// are stored without it.
    InterestYtd(fn(&Value, &str) -> Result<ProviderYtd, String>),
}

/// The income registry. rhd serves purpose-built `dividends`/`interest`
/// lists; sfi serves `interest list` (same family schema name, own row
/// shape — its reader parses defensively and refuses on surprises) plus
/// `interest ytd`, its own total that cross-checks the list; the brokerage profile (schw, etrd, fid, vgd)
/// serves typed transaction rows: schw and etrd fold every class into
/// `DIVIDEND_OR_INTEREST`, while fid and vgd give fund distributions types of their
/// own ([`crate::brokerage::IncomeFeed`]), and each broker's own reading
/// classifies the rows (schw's description, etrd's and fid's activity
/// wording) — an unrecognized row refuses (fail closed on income), never
/// guesses. m1f (m1-cli `dividends list`, live-verified
/// 2026-09-23) serves typed dividend rows across every account, each stamped
/// with the account's `registration` and `is_retirement`; its reader decides
/// which of those are the household's taxable income.
pub const INCOME_SOURCES: &[IncomeSource] = &[
    IncomeSource {
        source_cli: "rhd",
        commands: &[
            IncomeCommand {
                command: |since, until| {
                    vec![
                        "dividends".into(),
                        "list".into(),
                        "--since".into(),
                        since.into(),
                        "--until".into(),
                        until.into(),
                        "--json".into(),
                    ]
                },
                schema: "dividend-list/v1",
                read: FeedRead::Rows(read_rhd_dividends),
            },
            IncomeCommand {
                command: |since, until| {
                    vec![
                        "interest".into(),
                        "list".into(),
                        "--since".into(),
                        since.into(),
                        "--until".into(),
                        until.into(),
                        "--json".into(),
                    ]
                },
                schema: "interest-list/v1",
                read: FeedRead::Rows(read_interest_list),
            },
        ],
    },
    IncomeSource {
        source_cli: "sfi",
        commands: &[
            IncomeCommand {
                command: |since, until| {
                    vec![
                        "interest".into(),
                        "list".into(),
                        "--since".into(),
                        since.into(),
                        "--until".into(),
                        until.into(),
                        "--json".into(),
                    ]
                },
                schema: "interest-list/v1",
                read: FeedRead::Rows(read_interest_list),
            },
            // The provider's own total (the accounts endpoint's running
            // figure for the current year; the summed payments for a past
            // one) — the cross-check on the list's description heuristic.
            IncomeCommand {
                command: |since, _until| {
                    vec![
                        "interest".into(),
                        "ytd".into(),
                        "--year".into(),
                        since.get(..4).unwrap_or(since).into(),
                        "--json".into(),
                    ]
                },
                schema: "interest-ytd/v1",
                read: FeedRead::InterestYtd(read_interest_ytd),
            },
        ],
    },
    IncomeSource {
        source_cli: "alp",
        commands: &[IncomeCommand {
            command: |since, until| {
                vec![
                    "dividends".into(),
                    "list".into(),
                    "--since".into(),
                    since.into(),
                    "--until".into(),
                    until.into(),
                    "--json".into(),
                ]
            },
            schema: "dividend-list/v1",
            read: FeedRead::Rows(read_alp_income),
        }],
    },
    IncomeSource {
        source_cli: "m1f",
        commands: &[IncomeCommand {
            command: |since, until| {
                vec![
                    "dividends".into(),
                    "list".into(),
                    "--since".into(),
                    since.into(),
                    "--until".into(),
                    until.into(),
                    "--json".into(),
                ]
            },
            schema: "dividend-list/v1",
            read: FeedRead::Rows(read_m1f_dividends),
        }],
    },
    // The family brokerage profile ([`brokerage_source`]). The 529 plan's
    // CLI (fpp) is on the profile but not here: a 529's earnings are not
    // income while they stay in the plan (§ 529(c)(1)), and it lists none
    // (`IncomeFeed::None`).
    brokerage_source(&crate::brokerage::SCHW),
    brokerage_source(&crate::brokerage::ETRD),
    brokerage_source(&crate::brokerage::FID),
    brokerage_source(&crate::brokerage::VGD),
];

/// `<cli> transactions list` over `[since, until]` with one `--type` per
/// income type the broker files its income under.
fn brokerage_argv(since: &str, until: &str, feed: crate::brokerage::IncomeFeed) -> Vec<String> {
    let mut argv: Vec<String> = vec![
        "transactions".into(),
        "list".into(),
        "--since".into(),
        since.into(),
        "--until".into(),
        until.into(),
    ];
    for t in feed.types() {
        argv.push("--type".into());
        argv.push((*t).into());
    }
    argv.push("--json".into());
    argv
}

/// The family brokerage profile's income feed (`crate::brokerage`): its
/// typed income transaction rows over the year, every account's, in ONE
/// read (each type a repeated `--type`, so the rows store under one schema
/// key). Each row's account is stamped by the broker's own adapter and read
/// row by row ([`read_brokerage_income`]), never filtered at the source, so
/// a retirement account's dividends are counted as sheltered rather than
/// silently absent.
const COMBINED_BROKERAGE_COMMANDS: &[IncomeCommand] = &[IncomeCommand {
    command: |since, until| brokerage_argv(since, until, crate::brokerage::IncomeFeed::Combined),
    schema: crate::brokerage::TRANSACTIONS_SCHEMA,
    read: FeedRead::Rows(read_brokerage_income),
}];
const TYPED_BROKERAGE_COMMANDS: &[IncomeCommand] = &[IncomeCommand {
    command: |since, until| brokerage_argv(since, until, crate::brokerage::IncomeFeed::Typed),
    schema: crate::brokerage::TRANSACTIONS_SCHEMA,
    read: FeedRead::Rows(read_brokerage_income),
}];

/// The income source of a broker on the family brokerage profile.
pub const fn brokerage_source(b: &crate::brokerage::Brokerage) -> IncomeSource {
    IncomeSource {
        source_cli: b.cli,
        commands: match b.income_feed {
            crate::brokerage::IncomeFeed::Combined => COMBINED_BROKERAGE_COMMANDS,
            crate::brokerage::IncomeFeed::Typed => TYPED_BROKERAGE_COMMANDS,
            crate::brokerage::IncomeFeed::None => &[],
        },
    }
}

pub fn source_for(cli: &str) -> Option<&'static IncomeSource> {
    INCOME_SOURCES.iter().find(|s| s.source_cli == cli)
}

/// Does `cli`'s income feed name each fund distribution's 1099-DIV box in
/// its own vocabulary, so its box 12 rows and its box 1a rows are what they
/// say? fid serves distributions under types of their own
/// ([`crate::brokerage::IncomeFeed::Typed`]) and alp under its activity codes
/// (`read_alp_income`). schw and etrd file every distribution as
/// `DIVIDEND_OR_INTEREST` and are read by wording, which may leave a muni
/// fund's box 12 dollars a dividend; rhd and m1f serve dividends only. The
/// MA part-year layer reads a fund's exempt share box by box from a feed that
/// does, and from the whole distribution otherwise (`state_ma::income_in_window`).
pub fn names_distribution_boxes(cli: &str) -> bool {
    match crate::brokerage::profile(cli) {
        Some(b) => b.income_feed == crate::brokerage::IncomeFeed::Typed,
        None => cli == "alp",
    }
}

/// The provider CLIs this registry serves (the pull filter's vocabulary).
pub fn source_clis() -> Vec<&'static str> {
    INCOME_SOURCES.iter().map(|s| s.source_cli).collect()
}

pub fn rel(year: u16, provider: &str) -> String {
    format!("{DIR}/{year}/{provider}.json")
}

/// Tests only: put a capture in the data root, returning its display path.
/// Writing captures is the collector's.
#[cfg(test)]
pub fn write(store: &Store, rel: &str, capture: &Value) -> Result<String, CliError> {
    crate::capture_store::write(store, rel, capture, "income capture")
}

/// Read the year's stored income captures: `(readable, torn)` — a file that
/// exists but cannot be read back is NAMED, never silently skipped (the fill
/// refuses around it), and so is a file under another version of this
/// schema (a collector a version ahead); a valid file under an unrelated
/// schema is skipped (not ours to judge). Same semantics as the trades
/// capture's reader.
pub fn read_captures(
    store: &Store,
    year: u16,
) -> Result<(Vec<Value>, Vec<capture_store::Unread>), CliError> {
    capture_store::read_year_split(store, DIR, year, INCOME_SCHEMA)
}

/// A provider's stored capture date — what `tax pull --dry-run` shows as
/// the stored `as_of`.
pub fn stored_as_of(stored: &[Value], provider: &str) -> Option<String> {
    capture_store::stored_for(stored, provider)
        .and_then(capture_store::as_of)
        .map(str::to_string)
}

/// Turn one stored capture into typed rows via the registry readers. A feed
/// with no (provider, schema) reader — or a reader that refuses — is an
/// error naming the capture, never a silently-empty contribution.
pub fn rows_of(snapshot: &Value) -> Result<Vec<IncomeRow>, String> {
    let provider_name = snapshot
        .get("provider")
        .and_then(Value::as_str)
        .unwrap_or("?");
    let source = source_for(provider_name).ok_or_else(|| {
        format!("stored income capture for `{provider_name}` has no registry entry")
    })?;
    let sources = snapshot
        .get("sources")
        .and_then(Value::as_object)
        .ok_or_else(|| format!("`{provider_name}` income capture carries no sources map"))?;
    let mut rows = Vec::new();
    for (schema, dto) in sources {
        let command = source
            .commands
            .iter()
            .find(|c| c.schema == schema)
            .ok_or_else(|| {
                format!("`{provider_name}` income capture carries `{schema}` with no reader")
            })?;
        if let FeedRead::Rows(read) = command.read {
            rows.extend(read(dto, provider_name)?);
        }
    }
    Ok(rows)
}

/// One year's income captures as the return-of-capital checks read them:
/// the providers whose captures read, their rows, and an
/// [`Unread`](crate::estimate::return_of_capital::Unread) for each read that
/// missed. `neighbour` files every miss under `neighbour_income` (a year
/// the window reads); otherwise the listing, a torn capture and one no
/// reader takes each have their own code. `consequence` ends each sentence:
/// what the check cannot see there.
pub fn return_of_capital_read(
    year: u16,
    read: Result<(&[Value], &[capture_store::Unread]), &str>,
    neighbour: bool,
    consequence: &str,
) -> (
    std::collections::BTreeSet<String>,
    Vec<IncomeRow>,
    Vec<crate::estimate::return_of_capital::Unread>,
) {
    use crate::estimate::return_of_capital::{Unread, UnreadCode};
    let code = |own: UnreadCode| {
        if neighbour {
            UnreadCode::NeighbourIncome
        } else {
            own
        }
    };
    let mut providers = std::collections::BTreeSet::new();
    let mut rows = Vec::new();
    let mut unread = Vec::new();
    match read {
        Ok((stored, torn)) => {
            for snap in stored {
                let provider = snap
                    .get("provider")
                    .and_then(Value::as_str)
                    .unwrap_or("?")
                    .to_string();
                match rows_of(snap) {
                    Ok(read) => {
                        providers.insert(provider);
                        rows.extend(read);
                    }
                    Err(error) => unread.push(Unread {
                        code: code(UnreadCode::IncomeRows),
                        path: Some(rel(year, &provider)),
                        sentence: format!(
                            "the {year} income capture of {provider} could not be read \
                             ({error}), so {consequence}"
                        ),
                        error,
                    }),
                }
            }
            for provider in torn {
                unread.push(Unread {
                    code: code(UnreadCode::IncomeCapture),
                    path: Some(rel(year, provider)),
                    error: provider
                        .other_login
                        .clone()
                        .map(|(_, why)| why)
                        .unwrap_or_else(|| {
                            "the file could not be read: it does not parse as JSON, or it is under \
                             another version of the schema than this reader's"
                                .to_string()
                        }),
                    sentence: match &provider.other_login {
                        None => format!(
                            "the {year} income capture of {provider} could not be read, so \
                             {consequence}"
                        ),
                        Some((_, why)) => format!("{why}; so {consequence}"),
                    },
                });
            }
        }
        Err(error) => unread.push(Unread {
            code: code(UnreadCode::IncomeListing),
            path: Some(format!("{DIR}/{year}/")),
            sentence: format!(
                "the {year} income captures could not be listed ({error}), so {consequence}"
            ),
            error: error.to_string(),
        }),
    }
    (providers, rows, unread)
}

/// The household's return of capital in the years either side of `year`,
/// which bounds the positions captures a payment of `year` is checked
/// across (`estimate::return_of_capital::window`), and an `Unread`
/// (`neighbour_income`) for each of those years' captures that could not
/// be read: a provider whose prior-year capture does not read is treated
/// as one that may have paid a return of capital then, and one whose
/// next-year capture does not read is bounded by the 1099-B season alone.
/// Reads the two years' captures.
pub fn return_of_capital_neighbours(
    store: &Store,
    year: u16,
) -> (
    crate::estimate::return_of_capital::Neighbours,
    Vec<crate::estimate::return_of_capital::Unread>,
) {
    let read = |y: u16, consequence: String| {
        let captures = read_captures(store, y).map_err(|e| e.to_string());
        let captures = captures
            .as_ref()
            .map(|(stored, torn)| (stored.as_slice(), torn.as_slice()))
            .map_err(String::as_str);
        return_of_capital_read(y, captures, true, &consequence)
    };
    let (prior_providers, prior, mut unread) = read(
        year - 1,
        format!(
            "a {year} return of capital there is compared only with a positions capture after \
             {year}-02-15"
        ),
    );
    let (_, next, next_unread) = read(
        year + 1,
        format!(
            "a {} return of capital there before {}-02-15 is not seen by the check",
            year + 1,
            year + 1
        ),
    );
    unread.extend(next_unread);
    (
        crate::estimate::return_of_capital::Neighbours::of(prior_providers, &prior, &next),
        unread,
    )
}

/// The provider's own interest total stored in one capture, when its
/// registry entry has a cross-check feed and the capture holds it.
pub fn provider_ytd_of(snapshot: &Value) -> Result<Option<ProviderYtd>, String> {
    let provider_name = snapshot
        .get("provider")
        .and_then(Value::as_str)
        .unwrap_or("?");
    let Some(source) = source_for(provider_name) else {
        return Ok(None);
    };
    for command in source.commands {
        if let FeedRead::InterestYtd(read) = command.read {
            if let Some(dto) = snapshot.pointer(&format!(
                "/sources/{}",
                command.schema.replace('~', "~0").replace('/', "~1")
            )) {
                return read(dto, provider_name).map(Some);
            }
        }
    }
    Ok(None)
}

/// Sum a capture set and project its interest to the full year. Each capture
/// is one stream, judged by its own `as_of`; the projection reads the rows
/// the sum counted. `Err` names every capture that could not be read and
/// every row the sum refuses (the fills refuse on either).
pub fn analyze(
    snapshots: &[&Value],
) -> Result<(InvestmentIncome, InterestProjection), Vec<String>> {
    let mut rows = Vec::new();
    let mut captures = Vec::new();
    let mut problems = Vec::new();
    let mut years: Vec<u64> = Vec::new();
    for snap in snapshots {
        let provider_name = snap.get("provider").and_then(Value::as_str).unwrap_or("?");
        match snap.get("year").and_then(Value::as_u64) {
            Some(y) if !years.contains(&y) => years.push(y),
            Some(_) => {}
            None => problems.push(format!("`{provider_name}` income capture carries no year")),
        }
        if captures
            .iter()
            .any(|c: &InterestCapture| c.provider == provider_name)
        {
            problems.push(format!(
                "two income captures for `{provider_name}` — its rows would count twice"
            ));
            continue;
        }
        match (rows_of(snap), provider_ytd_of(snap)) {
            (Ok(mut r), Ok(provider_ytd)) => {
                rows.append(&mut r);
                captures.push(InterestCapture {
                    provider: provider_name.to_string(),
                    as_of: snap
                        .get("as_of")
                        .and_then(Value::as_str)
                        .unwrap_or_default()
                        .to_string(),
                    provider_ytd,
                });
            }
            (r, ytd) => problems.extend(r.err().into_iter().chain(ytd.err())),
        }
    }
    let year = match years.as_slice() {
        [y] => u16::try_from(*y).ok(),
        [] => None,
        _ => {
            problems.push("the income captures span more than one tax year".to_string());
            None
        }
    };
    if !problems.is_empty() {
        return Err(problems);
    }
    let year = year.ok_or_else(|| vec!["no income capture names its tax year".to_string()])?;
    let (rows, unstamped) = set_aside_known_unstamped(rows);
    let mut income = investment_income::sum(&rows)?;
    income.notes.extend(unstamped);
    // A feed its CLI warned may be incomplete: a payment it missed is not in
    // the sum, so the fill says so.
    let warned: Vec<_> = snapshots
        .iter()
        .flat_map(|s| crate::feed_warning::of_capture(s))
        .collect();
    income.notes.extend(crate::feed_warning::note(
        &warned,
        "a dividend or interest payment it missed is not in these figures",
    ));
    let projection = investment_income::project_interest(&income, &captures, year);
    Ok((income, projection))
}

/// Set aside the `Unstamped` rows of a broker whose transaction feed is
/// known to serve rows it could not stamp
/// ([`crate::brokerage::Brokerage::sets_aside_unstamped`]), through the
/// same [`investment_income::set_aside_refused`] split holdings uses, and
/// name each broker's set-aside count and total in a note. Every other row
/// stays, so a custodial row, or an unstamped row from a broker that does
/// stamp every row, still refuses the sum. Without this, one broker's
/// unstampable rows would refuse every provider's interest and dividend
/// figures.
fn set_aside_known_unstamped(rows: Vec<IncomeRow>) -> (Vec<IncomeRow>, Vec<String>) {
    let lacks_stamps = |provider: &str| {
        crate::brokerage::profile(provider).is_some_and(|b| b.sets_aside_unstamped)
    };
    let (mut kept, lacking): (Vec<IncomeRow>, Vec<IncomeRow>) =
        rows.into_iter().partition(|r| !lacks_stamps(&r.provider));
    let (stamped, refused) = investment_income::set_aside_refused(&lacking);
    kept.extend(stamped);
    let mut aside: std::collections::BTreeMap<String, (usize, Amount)> =
        std::collections::BTreeMap::new();
    for (row, reason) in refused {
        match reason {
            RefuseReason::Unstamped => {
                let entry = aside.entry(row.provider.clone()).or_default();
                entry.0 += 1;
                entry.1 += row.amount;
            }
            // Not the known gap: the sum refuses it, with its reason.
            RefuseReason::NotHousehold(_) => kept.push(row),
        }
    }
    let notes = aside
        .into_iter()
        .map(|(provider, (n, total))| {
            format!(
                "{n} income row(s) from {provider} totaling {} are set aside and in neither \
                 figure: `{provider}` served them without their account's tax status (an \
                 account its account list does not describe, or a CLI from before it stamped \
                 transactions), so whose return they land on is unknown; the other providers' \
                 figures stand",
                total.money()
            )
        })
        .collect();
    (kept, notes)
}

/// The `ordinary_dividends` fill's aggregate reader: the posted box 1a sum,
/// short-term capital-gain distributions included (payers distribute in
/// lumps, so dividends are not projected).
pub fn dividends_total(snapshots: &[&Value], _as_of: &str) -> Option<String> {
    analyze(snapshots)
        .ok()
        .map(|(income, _)| income.ordinary_dividends.money().amount)
}

/// The `capital_gain_distributions` fill's aggregate reader: the posted
/// long-term capital-gain distributions (box 2a), not projected.
pub fn capital_gain_distributions_total(snapshots: &[&Value], _as_of: &str) -> Option<String> {
    analyze(snapshots)
        .ok()
        .map(|(income, _)| income.capital_gain_distributions.money().amount)
}

/// The `tax_exempt_interest` fill's aggregate reader: the posted tax-exempt
/// interest (1040 line 2a), not projected.
pub fn tax_exempt_interest_total(snapshots: &[&Value], _as_of: &str) -> Option<String> {
    analyze(snapshots)
        .ok()
        .map(|(income, _)| income.tax_exempt_interest.money().amount)
}

/// The `private_activity_bond_interest` fill's aggregate reader: each fund's
/// posted tax-exempt interest times its published private-activity share
/// (`estimate::private_activity`). Interest of unknown share is in no
/// figure; the pull and the estimate name it.
pub fn private_activity_bond_interest_total(snapshots: &[&Value], _as_of: &str) -> Option<String> {
    analyze(snapshots)
        .ok()
        .map(|(income, _)| private_activity_of(&income).preference.money().amount)
}

/// The private activity part of the summed tax-exempt interest, priced by
/// the fund catalog.
pub fn private_activity_of(
    income: &crate::estimate::investment_income::InvestmentIncome,
) -> crate::estimate::private_activity::PrivateActivity {
    crate::estimate::private_activity::from_rows(
        income.tax_exempt_rows(),
        crate::estimate::fund_catalog::PRIVATE_ACTIVITY,
    )
}

/// The `foreign_tax_paid` fill's aggregate reader: the foreign tax the
/// feeds' tax rows show paid (1099-DIV box 7), net of any refund, never
/// below zero.
pub fn foreign_tax_paid_total(snapshots: &[&Value], _as_of: &str) -> Option<String> {
    analyze(snapshots)
        .ok()
        .map(|(income, _)| income.foreign_tax_paid.clamp_low().money().amount)
}

/// The `backup_withholding` fill's aggregate reader: the federal income tax
/// the feeds' tax rows show withheld (1099 box 4), never below zero.
pub fn backup_withholding_total(snapshots: &[&Value], _as_of: &str) -> Option<String> {
    analyze(snapshots)
        .ok()
        .map(|(income, _)| income.backup_withholding.clamp_low().money().amount)
}

/// The `retirement_withholding` fill's aggregate reader: the federal income
/// tax the feeds' tax rows show withheld inside retirement accounts, a
/// distribution's Form 1099-R box 4, never below zero.
pub fn retirement_withholding_total(snapshots: &[&Value], _as_of: &str) -> Option<String> {
    analyze(snapshots)
        .ok()
        .map(|(income, _)| income.retirement_withholding.clamp_low().money().amount)
}

/// The `interest` fill's aggregate reader: the full-year projection, not the
/// posted sum. The capture set carries its own clock (each capture's
/// `as_of`), so the pull's is unused.
pub fn projected_interest_total(snapshots: &[&Value], _as_of: &str) -> Option<String> {
    analyze(snapshots)
        .ok()
        .map(|(_, p)| p.projected.money().amount)
}

// ------------------------------------------------------------- feed readers

fn money_at(node: &Value, key: &str) -> Option<Amount> {
    node.get(key)
        .and_then(|m| m.get("amount"))
        .and_then(Value::as_str)
        .and_then(|s| Amount::parse(s).ok())
}

fn str_at(node: &Value, key: &str) -> String {
    node.get(key)
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string()
}

fn items_of<'a>(dto: &'a Value, who: &str) -> Result<&'a Vec<Value>, String> {
    dto.get("items")
        .and_then(Value::as_array)
        .ok_or_else(|| format!("`{who}` income feed carried no items[] array"))
}

/// `rhd dividends list` — dividend-list/v1: {date, symbol, amount,
/// withholding, state}. Reinvested rows count (constructive receipt — the
/// pure module's rule; this reader just types them).
fn read_rhd_dividends(dto: &Value, provider: &str) -> Result<Vec<IncomeRow>, String> {
    let mut rows = Vec::new();
    for item in items_of(dto, provider)? {
        let amount = money_at(item, "amount").ok_or_else(|| {
            format!(
                "{provider} dividend row {} has no Money amount",
                str_at(item, "id")
            )
        })?;
        rows.push(IncomeRow {
            provider: provider.to_string(),
            date: str_at(item, "date"),
            symbol: Some(str_at(item, "symbol")).filter(|s| !s.is_empty()),
            kind: IncomeKind::Dividend,
            amount,
            withholding: money_at(item, "withholding").unwrap_or(Amount::ZERO),
            account: AccountTax::Unreported,
        })
    }
    Ok(rows)
}

/// A generic family interest-list/v1 (rhd and sfi both emit the schema with
/// their own row shapes): {date, amount, direction?}. A missing direction
/// reads as a credit; an unrecognized one refuses via `Unclassified`.
fn read_interest_list(dto: &Value, provider: &str) -> Result<Vec<IncomeRow>, String> {
    let mut rows = Vec::new();
    for item in items_of(dto, provider)? {
        let amount = money_at(item, "amount").ok_or_else(|| {
            format!(
                "{provider} interest row {} has no Money amount",
                str_at(item, "id")
            )
        })?;
        let direction = item.get("direction").and_then(Value::as_str);
        let (kind, amount) = match direction {
            None | Some("credit") => (IncomeKind::Interest, amount),
            Some("debit") => (IncomeKind::Interest, -amount),
            Some(other) => (
                IncomeKind::Unclassified(format!("interest direction `{other}`")),
                amount,
            ),
        };
        rows.push(IncomeRow {
            provider: provider.to_string(),
            date: str_at(item, "date"),
            symbol: None,
            kind,
            amount,
            withholding: Amount::ZERO,
            account: AccountTax::Unreported,
        })
    }
    Ok(rows)
}

/// `sfi interest ytd --year Y` — interest-ytd/v1: {year, ytd: Money,
/// lifetime?, source}. `source` says whether `ytd` is the accounts
/// endpoint's running figure (`provider_estimate`, the current year) or the
/// year's summed payments (`transactions`, a past year).
fn read_interest_ytd(dto: &Value, provider: &str) -> Result<ProviderYtd, String> {
    let year = dto
        .get("year")
        .and_then(Value::as_u64)
        .and_then(|y| u16::try_from(y).ok())
        .ok_or_else(|| format!("{provider} interest-ytd carries no year"))?;
    let amount = money_at(dto, "ytd")
        .ok_or_else(|| format!("{provider} interest-ytd carries no Money `ytd`"))?;
    Ok(ProviderYtd {
        year,
        amount,
        source: str_at(dto, "source"),
    })
}

/// m1f `dividend-list/v1` rows (m1-cli `dividends list`): dividends from
/// M1's category-filtered activity feed, every row stamped with its
/// account's `registration` and `is_retirement`.
///
/// Two axes, each failing closed. The CLASS: M1's dividend category is
/// server-side, but a capital-gain distribution or return of capital is not
/// an ordinary dividend, so only a row describing itself as "Dividend" (every
/// row the feed serves does) reads as one; any other description
/// refuses. The ACCOUNT: [`crate::stamps::m1f`] (the one m1f stamp
/// adapter, shared with the positions reader) reads the stamp onto the
/// row, and [`crate::estimate::investment_income::sum`] applies the treatment
/// — this reader states only the class.
fn read_m1f_dividends(dto: &Value, provider: &str) -> Result<Vec<IncomeRow>, String> {
    if dto.get("truncated").and_then(Value::as_bool) == Some(true) {
        return Err(format!(
            "{provider} dividend feed was page-capped (`truncated: true`) — a partial year \
             would understate dividends; refusing the read"
        ));
    }
    let mut rows = Vec::new();
    for item in items_of(dto, provider)? {
        let amount = money_at(item, "amount").ok_or_else(|| {
            format!(
                "{provider} dividend row {} has no Money amount",
                str_at(item, "id")
            )
        })?;
        let description = str_at(item, "description");
        let status = crate::stamps::m1f(item);
        let kind = if !description.eq_ignore_ascii_case("dividend") {
            IncomeKind::Unclassified(format!(
                "m1f dividend-category row described `{description}` — not recognizably an \
                 ordinary dividend"
            ))
        } else {
            IncomeKind::Dividend
        };
        rows.push(IncomeRow {
            provider: provider.to_string(),
            date: str_at(item, "date"),
            symbol: Some(str_at(item, "symbol")).filter(|s| !s.is_empty()),
            kind,
            amount,
            withholding: Amount::ZERO,
            account: status,
        })
    }
    Ok(rows)
}

/// `<cli> transactions list --type …`, the brokerage profile's income rows:
/// `DIVIDEND_OR_INTEREST`, plus fid's own fund-distribution and
/// tax-withholding types ([`crate::brokerage::IncomeFeed`]). A tax row's
/// amount is the tax: its `net_amount`, a cash outflow, negated. The class
/// is the broker's own reading
/// ([`crate::brokerage::Brokerage::income`]: schw's description words,
/// etrd's and fid's activity wording); a row it cannot place is
/// `Unclassified` and refuses downstream (fail closed on income). The
/// account is the broker's stamp on the row, `Unreported` for a broker
/// that stamps none (schw).
fn read_brokerage_income(dto: &Value, provider: &str) -> Result<Vec<IncomeRow>, String> {
    let profile = crate::brokerage::profile(provider)
        .ok_or_else(|| format!("`{provider}` is not on the brokerage profile"))?;
    let types = profile.income_feed.types();
    let mut rows = Vec::new();
    for item in items_of(dto, provider)? {
        let row_type = item.get("type").and_then(Value::as_str).unwrap_or_default();
        if !types.contains(&row_type) {
            // A row the server should not have returned under the type
            // filter — refuse rather than misclassify.
            return Err(format!(
                "{provider} income capture carries a row of type `{row_type}` ({}), not {} — \
                 refusing the read",
                str_at(item, "id"),
                types.join(" or ")
            ));
        }
        let amount = money_at(item, "net_amount").ok_or_else(|| {
            format!(
                "{provider} income row {} has no net_amount",
                str_at(item, "id")
            )
        })?;
        // The paying security: the first leg's (schw), else the row's own.
        let symbol = item
            .get("items")
            .and_then(Value::as_array)
            .and_then(|list| list.first())
            .map(|first| str_at(first, "symbol"))
            .filter(|s| !s.is_empty())
            .or_else(|| Some(str_at(item, "symbol")).filter(|s| !s.is_empty()))
            .filter(|s| s != "CURRENCY_USD");
        // A state's tax names its state, if at all, in the row's words.
        let kind = match (profile.income)(item) {
            IncomeKind::StateWithholding(None) => {
                IncomeKind::StateWithholding(crate::brokerage::named_state(item))
            }
            kind => kind,
        };
        // `net_amount` is the signed cash flow: tax withheld leaves the
        // account, so the tax is its negation (a refund of foreign tax is a
        // credit, and lowers the tax).
        let amount = if kind.is_tax_withheld() {
            -amount
        } else {
            amount
        };
        rows.push(IncomeRow {
            provider: provider.to_string(),
            date: str_at(item, "date"),
            symbol,
            kind,
            amount,
            withholding: Amount::ZERO,
            account: profile
                .account
                .map_or(AccountTax::Unreported, |stamp| (stamp.tax)(item)),
        })
    }
    Ok(rows)
}

/// `alp dividends list` — dividend-list/v1 whose items are VERBATIM Alpaca
/// DIV*/INT* activities (NOT rhd's curated shape under the same schema tag):
/// {activity_type, id, date, net_amount: bare signed string, symbol?}.
/// Deliberately small certain set — DIV → dividend, INT → interest, DIVNRA
/// → a withholding-only row (NRA tax withheld at source: the gross stays in
/// DIV rows; this row is the withholding the summation NOTES, never nets).
/// Alpaca's own distribution codes land by their 1099-DIV box: DIVCGL
/// (long-term capital gain) is box 2a, DIVCGS (short-term) box 1a, DIVTXEX
/// (tax exempt) box 12, DIVROC (return of capital) box 3. Every other
/// subtype refuses via Unclassified — classified deliberately when first
/// seen live, never guessed.
fn read_alp_income(dto: &Value, provider: &str) -> Result<Vec<IncomeRow>, String> {
    let mut rows = Vec::new();
    for item in items_of(dto, provider)? {
        let activity = str_at(item, "activity_type");
        let amount = item
            .get("net_amount")
            .and_then(Value::as_str)
            .and_then(|s| Amount::parse(s).ok())
            .ok_or_else(|| {
                format!(
                    "{provider} income row {} has no parseable net_amount",
                    str_at(item, "id")
                )
            })?;
        let symbol = Some(str_at(item, "symbol")).filter(|s| !s.is_empty());
        let (kind, amount, withholding) = match activity.as_str() {
            "DIV" => (IncomeKind::Dividend, amount, Amount::ZERO),
            "INT" => (IncomeKind::Interest, amount, Amount::ZERO),
            "DIVNRA" => (IncomeKind::Dividend, Amount::ZERO, amount.abs()),
            "DIVCGL" => (IncomeKind::CapitalGainLong, amount, Amount::ZERO),
            "DIVCGS" => (IncomeKind::CapitalGainShort, amount, Amount::ZERO),
            "DIVTXEX" => (IncomeKind::TaxExemptInterest, amount, Amount::ZERO),
            "DIVROC" => (IncomeKind::ReturnOfCapital, amount, Amount::ZERO),
            other => (
                IncomeKind::Unclassified(format!("activity_type `{other}`")),
                amount,
                Amount::ZERO,
            ),
        };
        rows.push(IncomeRow {
            provider: provider.to_string(),
            date: str_at(item, "date"),
            symbol,
            kind,
            amount,
            withholding,
            account: AccountTax::Unreported,
        })
    }
    Ok(rows)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn rhd_dividends_read_with_symbol_and_withholding() {
        let dto = json!({
            "schema": "dividend-list/v1",
            "items": [
                { "id": "a", "date": "2026-07-07", "symbol": "SAMPL",
                  "amount": { "amount": "12.34", "currency": "USD" },
                  "withholding": { "amount": "0.00", "currency": "USD" },
                  "state": "reinvested" }
            ]
        });
        let rows = read_rhd_dividends(&dto, "rhd").expect("reads");
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].symbol.as_deref(), Some("SAMPL"));
        assert_eq!(rows[0].kind, IncomeKind::Dividend);
        assert_eq!(rows[0].amount, Amount::parse("12.34").unwrap());
    }

    #[test]
    fn interest_direction_signs_the_amount_and_unknown_refuses_downstream() {
        let dto = json!({
            "schema": "interest-list/v1",
            "items": [
                { "id": "1", "date": "2026-07-31", "direction": "credit",
                  "amount": { "amount": "4.00", "currency": "USD" } },
                { "id": "2", "date": "2026-08-31", "direction": "debit",
                  "amount": { "amount": "1.00", "currency": "USD" } },
                { "id": "3", "date": "2026-08-31", "direction": "sideways",
                  "amount": { "amount": "2.00", "currency": "USD" } }
            ]
        });
        let rows = read_interest_list(&dto, "sfi").expect("reads");
        // The shared reader names the REAL provider on every row — the
        // refusal messages downstream quote it.
        assert!(rows.iter().all(|r| r.provider == "sfi"));
        assert_eq!(rows[0].amount, Amount::parse("4.00").unwrap());
        assert_eq!(rows[1].amount, Amount::parse("-1.00").unwrap());
        assert!(matches!(rows[2].kind, IncomeKind::Unclassified(_)));
    }

    #[test]
    fn schw_rows_classify_by_description_and_fail_closed() {
        let dto = json!({
            "schema": "brokerage-transaction-list/v1",
            "items": [
                { "id": "1", "date": "2026-08-20", "type": "DIVIDEND_OR_INTEREST",
                  "description": "SCHWAB1 INT 07/20-08/19",
                  "net_amount": { "amount": "12.34", "currency": "USD" }, "items": [] },
                { "id": "2", "date": "2026-08-21", "type": "DIVIDEND_OR_INTEREST",
                  "description": "CASH DIVIDEND",
                  "net_amount": { "amount": "56.78", "currency": "USD" },
                  "items": [{ "symbol": "SGOV" }] },
                { "id": "3", "date": "2026-08-22", "type": "DIVIDEND_OR_INTEREST",
                  "description": "MYSTERY",
                  "net_amount": { "amount": "1.00", "currency": "USD" }, "items": [] }
            ]
        });
        let rows = read_brokerage_income(&dto, "schw").expect("reads");
        assert_eq!(rows[0].kind, IncomeKind::Interest);
        assert_eq!(rows[1].kind, IncomeKind::Dividend);
        assert_eq!(rows[1].symbol.as_deref(), Some("SGOV"));
        assert!(matches!(rows[2].kind, IncomeKind::Unclassified(_)));
        // A fund-name description is that security's distribution: the
        // shape that first tripped fail-closed.
        let fund = json!({
            "schema": "brokerage-transaction-list/v1",
            "items": [
                { "id": "f1", "date": "2026-08-05", "type": "DIVIDEND_OR_INTEREST",
                  "description": "EXAMPLE SHORT MATURITY ACTIVE EXCHANGE-TRADED FUND",
                  "net_amount": { "amount": "50.00", "currency": "USD" },
                  "items": [{ "symbol": "CURRENCY_USD", "asset_type": "CURRENCY" }] },
                { "id": "f2", "date": "2026-08-17", "type": "DIVIDEND_OR_INTEREST",
                  "description": "BANK INT 010126-013126 SCHWAB BANK",
                  "net_amount": { "amount": "0.10", "currency": "USD" },
                  "items": [{ "symbol": "CURRENCY_USD", "asset_type": "CURRENCY" }] }
            ]
        });
        let rows = read_brokerage_income(&fund, "schw").expect("reads");
        assert_eq!(rows[0].kind, IncomeKind::Dividend);
        assert_eq!(rows[0].symbol, None, "CURRENCY_USD is not a paying symbol");
        assert_eq!(rows[1].kind, IncomeKind::Interest);
        // A row that escaped the server-side type filter refuses the read.
        let bad = json!({
            "schema": "brokerage-transaction-list/v1",
            "items": [ { "id": "x", "type": "TRADE",
                         "net_amount": { "amount": "1.00", "currency": "USD" } } ]
        });
        assert!(read_brokerage_income(&bad, "schw").is_err());
    }

    /// etrd's and fid's income rows (tests/fixtures/brokerage/): each
    /// classed by the broker's own activity wording and stamped by its
    /// account, read row by row. etrd's rows carry no registration or
    /// retirement flag (etrade-cli 0.1.0), so each is unstamped and the
    /// summation refuses rather than guessing whose return it lands on.
    #[test]
    fn etrd_and_fid_rows_class_by_activity_and_carry_their_account() {
        let read = |provider: &str, text: &str| {
            read_brokerage_income(&serde_json::from_str(text).unwrap(), provider).expect("reads")
        };
        let fid = read(
            "fid",
            include_str!("../tests/fixtures/brokerage/fid-income.json"),
        );
        let got: Vec<(&str, Option<&str>, &IncomeKind, &AccountTax)> = fid
            .iter()
            .map(|r| (r.date.as_str(), r.symbol.as_deref(), &r.kind, &r.account))
            .collect();
        assert_eq!(
            got,
            [
                (
                    "2026-09-01",
                    Some("SAMPL"),
                    &IncomeKind::Dividend,
                    &AccountTax::Household
                ),
                (
                    "2026-08-31",
                    Some("SPAXX"),
                    &IncomeKind::Dividend,
                    &AccountTax::Household
                ),
                (
                    "2026-08-15",
                    Some("SAMPL"),
                    &IncomeKind::Dividend,
                    &AccountTax::Retirement
                ),
            ]
        );
        assert_eq!(fid[1].amount, Amount::parse("0.85").unwrap());

        let etrd = read(
            "etrd",
            include_str!("../tests/fixtures/brokerage/etrd-income.json"),
        );
        assert_eq!(etrd[0].kind, IncomeKind::Dividend);
        assert_eq!(etrd[0].symbol.as_deref(), Some("DUMMY"));
        assert_eq!(etrd[1].kind, IncomeKind::Interest);
        assert_eq!(etrd[1].symbol, None);
        // Stamped from the account list, except the row naming an account
        // the list does not describe.
        let accounts: Vec<&AccountTax> = etrd.iter().map(|r| &r.account).collect();
        assert_eq!(
            accounts,
            [
                &AccountTax::Household,
                &AccountTax::Household,
                &AccountTax::Unstamped
            ]
        );
        // A broker off the profile is not read as one.
        assert!(read_brokerage_income(&json!({ "items": [] }), "rhd").is_err());
    }

    /// fid's typed distribution rows (tests/fixtures/brokerage/
    /// fid-income-distributions.json) land by their 1099-DIV box through
    /// the shared reader and the fills' aggregate readers: the long-term
    /// capital-gain distribution reaches `capital_gain_distributions`, not
    /// the dividends; the short-term one is in `ordinary_dividends`; the
    /// tax-exempt interest is its own figure, not taxable interest; the
    /// return of capital is in no figure; the Roth IRA's row counts
    /// nowhere. A row of a type the read did not ask for refuses it.
    #[test]
    fn fid_distribution_rows_land_by_their_1099_div_box() {
        let mut dto: Value = serde_json::from_str(include_str!(
            "../tests/fixtures/brokerage/fid-income-distributions.json"
        ))
        .unwrap();
        // The fixture's last row is a FEE the server's type filter leaves
        // out (the fake CLI drops it); served anyway, it refuses the read.
        let err = read_brokerage_income(&dto, "fid").unwrap_err();
        assert!(err.contains("a row of type `FEE` (fid-d1)"), "{err}");
        dto["items"]
            .as_array_mut()
            .unwrap()
            .retain(|r| r["type"] != "FEE");

        let rows = read_brokerage_income(&dto, "fid").expect("reads");
        let kinds: Vec<(&str, &IncomeKind)> =
            rows.iter().map(|r| (r.date.as_str(), &r.kind)).collect();
        assert_eq!(
            kinds,
            [
                ("2026-08-31", &IncomeKind::Interest),
                ("2026-08-03", &IncomeKind::TaxExemptInterest),
                ("2026-07-15", &IncomeKind::ReturnOfCapital),
                ("2026-07-01", &IncomeKind::TaxExemptInterest),
                ("2026-06-30", &IncomeKind::CapitalGainLong),
                ("2026-06-30", &IncomeKind::CapitalGainShort),
                ("2026-06-30", &IncomeKind::CapitalGainLong),
                ("2026-06-30", &IncomeKind::Dividend),
            ]
        );

        let snap = json!({ "schema": INCOME_SCHEMA, "provider": "fid", "year": 2026,
                           "as_of": "2026-09-20",
                           "sources": { "brokerage-transaction-list/v1": dto } });
        let (summed, _) = analyze(&[&snap]).expect("sums");
        let dollars = |s: &str| Amount::parse(s).unwrap();
        assert_eq!(
            summed.ordinary_dividends,
            dollars("14.00"),
            "10.00 + 4.00 short-term"
        );
        assert_eq!(
            summed.short_term_capital_gain_distributions,
            dollars("4.00")
        );
        assert_eq!(
            summed.capital_gain_distributions,
            dollars("25.00"),
            "the Roth's 9.00 out"
        );
        assert_eq!(summed.tax_exempt_interest, dollars("6.00"));
        assert_eq!(summed.interest, dollars("0.50"));
        assert_eq!(summed.return_of_capital, dollars("7.00"));
        assert_eq!(
            summed.dividends_by_symbol,
            vec![("EXETF".to_string(), dollars("14.00"))]
        );

        // The fills' readers.
        let snaps = [&snap];
        assert_eq!(
            dividends_total(&snaps, "2026-09-20").as_deref(),
            Some("14.00")
        );
        assert_eq!(
            capital_gain_distributions_total(&snaps, "2026-09-20").as_deref(),
            Some("25.00")
        );
        assert_eq!(
            tax_exempt_interest_total(&snaps, "2026-09-20").as_deref(),
            Some("6.00")
        );

        // The plain fixture's figures are what they were: no distribution.
        let plain = json!({ "schema": INCOME_SCHEMA, "provider": "fid", "year": 2026,
            "as_of": "2026-09-20",
            "sources": { "brokerage-transaction-list/v1": serde_json::from_str::<Value>(
                include_str!("../tests/fixtures/brokerage/fid-income.json")).unwrap() } });
        let plain = [&plain];
        assert_eq!(
            dividends_total(&plain, "2026-09-20").as_deref(),
            Some("3.85")
        );
        assert_eq!(
            capital_gain_distributions_total(&plain, "2026-09-20").as_deref(),
            Some("0.00")
        );
        for reader in [
            foreign_tax_paid_total,
            backup_withholding_total,
            private_activity_bond_interest_total,
        ] {
            assert_eq!(reader(&plain, "2026-09-20").as_deref(), Some("0.00"));
        }
    }

    /// fid's `TAX_WITHHOLDING` rows land by their 1099 box, each amount the
    /// tax (the negated cash flow): foreign tax paid (box 7) is
    /// `foreign_tax_paid`, federal withholding (box 4) `backup_withholding`,
    /// state withholding is counted and named in no figure, and a Roth
    /// IRA's foreign tax counts nowhere. The dividends they were withheld
    /// from count gross. The tax-exempt interest's private activity part is
    /// priced by the catalog: VTEB's published 0%, EXMUX unknown.
    #[test]
    fn fid_tax_withholding_rows_land_by_their_1099_box() {
        let dto: Value = serde_json::from_str(include_str!(
            "../tests/fixtures/brokerage/fid-income-withholding.json"
        ))
        .unwrap();
        let rows = read_brokerage_income(&dto, "fid").expect("reads");
        let dollars = |s: &str| Amount::parse(s).unwrap();
        let tax: Vec<(&IncomeKind, Amount)> = rows
            .iter()
            .filter(|r| r.kind.is_tax_withheld())
            .map(|r| (&r.kind, r.amount))
            .collect();
        assert_eq!(
            tax,
            [
                (&IncomeKind::ForeignTax, dollars("1.20")),
                (&IncomeKind::ForeignTax, dollars("0.30")),
                (&IncomeKind::StateWithholding(None), dollars("0.40")),
                (&IncomeKind::BackupWithholding, dollars("1.92")),
            ]
        );

        let snap = json!({ "schema": INCOME_SCHEMA, "provider": "fid", "year": 2026,
                           "as_of": "2026-09-20",
                           "sources": { "brokerage-transaction-list/v1": dto } });
        let (summed, _) = analyze(&[&snap]).expect("sums");
        assert_eq!(
            summed.ordinary_dividends,
            dollars("16.00"),
            "gross, Roth out"
        );
        assert_eq!(
            summed.foreign_tax_paid,
            dollars("1.20"),
            "the Roth's 0.30 out"
        );
        assert_eq!(summed.backup_withholding, dollars("1.92"));
        assert_eq!(summed.state_withholding, dollars("0.40"));
        assert_eq!(summed.tax_exempt_interest, dollars("15.00"));
        assert_eq!(
            summed.dividends_by_symbol,
            vec![("EXINT".to_string(), dollars("16.00"))],
            "tax rows are in no symbol's income"
        );
        let notes = summed.notes.join("\n");
        for says in [
            "$1.20 of foreign tax paid at source",
            "$1.92 of federal income tax withheld",
            "state income tax withheld is in no federal figure: $0.40 naming no state \
             (1099-DIV box 16, 1099-INT box 17)",
        ] {
            assert!(notes.contains(says), "{says}: {notes}");
        }

        let snaps = [&snap];
        assert_eq!(
            foreign_tax_paid_total(&snaps, "2026-09-20").as_deref(),
            Some("1.20")
        );
        assert_eq!(
            backup_withholding_total(&snaps, "2026-09-20").as_deref(),
            Some("1.92")
        );
        assert_eq!(
            private_activity_bond_interest_total(&snaps, "2026-09-20").as_deref(),
            Some("0.00")
        );
        let pa = private_activity_of(&summed);
        assert_eq!(pa.unknown(), dollars("3.00"));
        assert_eq!(pa.unknown_named(), ["EXMUX ($3.00)"]);
    }

    /// A feed its CLI warned may be incomplete (fid's history gap) sums as
    /// before, and the income analysis names the warning.
    #[test]
    fn a_warned_income_feed_is_named_beside_the_sum() {
        let mut dto: Value =
            serde_json::from_str(include_str!("../tests/fixtures/brokerage/fid-income.json"))
                .unwrap();
        let snap = |dto: &Value| {
            json!({ "schema": INCOME_SCHEMA, "provider": "fid", "year": 2026,
                    "as_of": "2026-09-20",
                    "sources": { "brokerage-transaction-list/v1": dto } })
        };
        let (quiet, _) = analyze(&[&snap(&dto)]).expect("sums");
        assert!(!quiet.notes.iter().any(|n| n.contains("may be incomplete")));
        dto["warnings"] = json!([{ "code": "history-gap",
            "message": "no imported history covers 2026-01-01..2026-02-28 for account …1111" }]);
        let (warned, _) = analyze(&[&snap(&dto)]).expect("sums");
        assert_eq!(warned.ordinary_dividends, quiet.ordinary_dividends);
        let notes = warned.notes.join(" | ");
        assert!(
            notes.contains(
                "fid transactions (history-gap: no imported history covers \
                 2026-01-01..2026-02-28 for account …1111) — a dividend or interest payment \
                 it missed is not in these figures"
            ),
            "{notes}"
        );
    }

    /// etrd stamps each transaction row from its account list, and serves a
    /// row naming an account the list does not describe unstamped, under
    /// `account-unstamped` (`Brokerage::sets_aside_unstamped`): that row is
    /// set aside with a note, its stamped rows sum, and the other providers'
    /// figures stand. A stamped custodial etrd row still refuses, and so does
    /// an unstamped row from a broker that stamps every row (fid).
    #[test]
    fn an_unstampable_etrd_row_is_set_aside_not_refused() {
        let snap = |cli: &str, dto: Value| {
            json!({ "schema": INCOME_SCHEMA, "provider": cli, "year": 2026,
                    "as_of": "2026-09-20",
                    "sources": { "brokerage-transaction-list/v1": dto } })
        };
        let fixture = |text: &str| -> Value { serde_json::from_str(text).unwrap() };
        let etrd = snap(
            "etrd",
            fixture(include_str!("../tests/fixtures/brokerage/etrd-income.json")),
        );
        let fid = snap(
            "fid",
            fixture(include_str!("../tests/fixtures/brokerage/fid-income.json")),
        );
        let (both, _) = analyze(&[&fid, &etrd]).expect("one unstamped etrd row refuses nothing");
        let (fid_only, _) = analyze(&[&fid]).expect("sums");
        // etrd's stamped 6.00 dividend counts; its unstamped 2.00 does not.
        assert_eq!(
            both.ordinary_dividends,
            fid_only.ordinary_dividends + Amount::parse("6.00").unwrap()
        );
        let notes = both.notes.join(" | ");
        assert!(
            notes.contains(
                "1 income row(s) from etrd totaling $2.00 are set aside and in neither figure"
            ),
            "{notes}"
        );
        assert!(!fid_only
            .notes
            .iter()
            .any(|n| n.contains("set aside and in neither")));

        // A stamped custodial etrd row is no unstampable row: it refuses.
        let mut custodial = fixture(include_str!("../tests/fixtures/brokerage/etrd-income.json"));
        custodial["items"][0]["registration"] = json!("CUSTODIAL");
        let err = analyze(&[&snap("etrd", custodial)]).unwrap_err();
        assert!(err.join(" ").contains("CUSTODIAL"), "{err:?}");
        // fid stamps every row, so an unstamped fid row refuses.
        let mut bare = fixture(include_str!("../tests/fixtures/brokerage/fid-income.json"));
        bare["items"][0]
            .as_object_mut()
            .unwrap()
            .remove("is_retirement");
        assert!(analyze(&[&snap("fid", bare)]).is_err());
    }

    /// The 529 plan's CLI is on the brokerage profile but has no income
    /// feed: a 529's earnings are not income (§ 529(c)(1)), so `tax pull`
    /// runs no income capture for it.
    #[test]
    fn the_529_plan_has_no_income_capture() {
        assert!(source_for("fpp").is_none());
        assert!(brokerage_source(&crate::brokerage::FPP).commands.is_empty());
        // A 529 row that reaches the summation anyway (fid's 529 account)
        // is education savings: in neither taxable figure, and named.
        let mut one: Value =
            serde_json::from_str(include_str!("../tests/fixtures/brokerage/fid-income.json"))
                .unwrap();
        let mut item = one["items"][0].clone();
        item["registration"] = json!("EDUCATION_529");
        item["account_kind"] = json!("529");
        item["is_retirement"] = json!(false);
        one["items"] = json!([item]);
        let rows = read_brokerage_income(&one, "fid").expect("reads");
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].account, AccountTax::Education529);
        let summed = investment_income::sum(&rows).expect("sums");
        assert!(summed.interest.is_zero() && summed.ordinary_dividends.is_zero());
        assert!(
            summed
                .notes
                .iter()
                .any(|n| n.contains("529 education accounts")),
            "{:?}",
            summed.notes
        );
    }

    #[test]
    fn every_broker_on_the_brokerage_profile_reads_the_typed_income_feed() {
        for b in crate::brokerage::BROKERAGES
            .iter()
            .filter(|b| b.income_feed != crate::brokerage::IncomeFeed::None)
        {
            let src = INCOME_SOURCES
                .iter()
                .find(|s| s.source_cli == b.cli)
                .unwrap_or_else(|| panic!("{} registered", b.cli));
            assert_eq!(src.commands.len(), 1);
            assert_eq!(src.commands[0].schema, "brokerage-transaction-list/v1");
            let argv = (src.commands[0].command)("2026-01-01", "2026-09-20");
            let mut want = vec![
                "transactions",
                "list",
                "--since",
                "2026-01-01",
                "--until",
                "2026-09-20",
            ];
            for t in b.income_feed.types() {
                want.extend(["--type", t]);
            }
            want.push("--json");
            assert_eq!(argv, want, "{}", b.cli);
        }
        // schw and etrd keep the one combined type; fid asks for its
        // distribution types in the same read.
        let argv = |cli: &str| (source_for(cli).unwrap().commands[0].command)("a", "b").join(" ");
        assert!(argv("schw").ends_with("--until b --type DIVIDEND_OR_INTEREST --json"));
        assert!(argv("etrd").ends_with("--until b --type DIVIDEND_OR_INTEREST --json"));
        assert!(argv("fid").ends_with(
            "--type DIVIDEND_OR_INTEREST --type CAPITAL_GAIN_DISTRIBUTION \
             --type TAX_EXEMPT_INTEREST --type RETURN_OF_CAPITAL --type TAX_WITHHOLDING --json"
        ));
    }

    /// Every registered source is placed: fid's and vgd's types and alp's codes name
    /// each distribution's box; the others do not. A new source lands here,
    /// so the MA layer's per-box reading is chosen for it, not defaulted.
    #[test]
    fn every_source_says_whether_its_feed_names_the_distribution_box() {
        let named: Vec<&str> = INCOME_SOURCES
            .iter()
            .map(|s| s.source_cli)
            .filter(|cli| names_distribution_boxes(cli))
            .collect();
        assert_eq!(named, ["alp", "fid", "vgd"]);
        assert_eq!(
            source_clis(),
            ["rhd", "sfi", "alp", "m1f", "schw", "etrd", "fid", "vgd"],
            "a new income source: decide `names_distribution_boxes` for it"
        );
    }

    /// The alp income reader: verbatim Alpaca activities — DIV/INT sum,
    /// DIVNRA becomes a withholding-only row (gross stays gross), and every
    /// other subtype refuses via Unclassified.
    #[test]
    fn alp_activities_classify_by_type_and_fail_closed_on_subtypes() {
        let dto = json!({
            "schema": "dividend-list/v1",
            "items": [
                { "id": "d1", "activity_type": "DIV", "date": "2026-06-01",
                  "net_amount": "3.25", "symbol": "SAMPA" },
                { "id": "i1", "activity_type": "INT", "date": "2026-06-30",
                  "net_amount": "1.75" },
                { "id": "w1", "activity_type": "DIVNRA", "date": "2026-06-01",
                  "net_amount": "-0.30", "symbol": "SAMPA" },
                { "id": "c1", "activity_type": "DIVCGL", "date": "2026-12-15",
                  "net_amount": "9.99" },
                { "id": "c2", "activity_type": "DIVCGS", "date": "2026-12-15",
                  "net_amount": "1.11" },
                { "id": "x1", "activity_type": "DIVTXEX", "date": "2026-06-01",
                  "net_amount": "2.22" },
                { "id": "r1", "activity_type": "DIVROC", "date": "2026-06-01",
                  "net_amount": "3.33" },
                { "id": "f1", "activity_type": "DIVFT", "date": "2026-06-01",
                  "net_amount": "-0.10" }
            ]
        });
        let rows = read_alp_income(&dto, "alp").expect("reads");
        assert_eq!(rows[0].kind, IncomeKind::Dividend);
        assert_eq!(rows[0].amount, Amount::parse("3.25").unwrap());
        assert_eq!(rows[0].symbol.as_deref(), Some("SAMPA"));
        assert_eq!(rows[1].kind, IncomeKind::Interest);
        // DIVNRA: withholding only — the dividend gross is NOT reduced.
        assert_eq!(rows[2].kind, IncomeKind::Dividend);
        assert_eq!(rows[2].amount, Amount::ZERO);
        assert_eq!(rows[2].withholding, Amount::parse("0.30").unwrap());
        // Alpaca's distribution codes land by their 1099-DIV box.
        let kinds: Vec<&IncomeKind> = rows[3..7].iter().map(|r| &r.kind).collect();
        assert_eq!(
            kinds,
            [
                &IncomeKind::CapitalGainLong,
                &IncomeKind::CapitalGainShort,
                &IncomeKind::TaxExemptInterest,
                &IncomeKind::ReturnOfCapital
            ]
        );
        // A subtype never seen live still refuses.
        assert!(matches!(rows[7].kind, IncomeKind::Unclassified(_)));
        assert!(rows.iter().all(|r| r.provider == "alp"));
    }

    /// The registry invariant behind the capture's duplicate-schema refusal:
    /// no shipped source may carry two feeds under one schema key (the
    /// envelope's `sources` map would silently drop one).
    #[test]
    fn every_income_source_stores_each_feed_under_a_unique_schema_key() {
        for source in INCOME_SOURCES {
            let mut seen: Vec<&str> = Vec::new();
            for command in source.commands {
                assert!(
                    !seen.contains(&command.schema),
                    "`{}` carries two feeds under `{}`",
                    source.source_cli,
                    command.schema
                );
                seen.push(command.schema);
            }
        }
    }

    /// The m1f row shape, as m1-cli `dividends list --json` emits it
    /// (dummy values).
    fn m1f_row(registration: &str, is_retirement: Option<bool>, cents: &str) -> Value {
        let mut row = json!({
            "id": "act-000000001",
            "date": "2026-06-30",
            "symbol": "VTI",
            "amount": { "amount": cents, "currency": "USD" },
            "description": "Dividend",
            "account_id": "acct-000000001",
            "account_name": "Dummy",
            "registration": registration
        });
        if let Some(flag) = is_retirement {
            row["is_retirement"] = json!(flag);
        }
        row
    }

    #[test]
    fn m1f_is_registered_with_the_dividend_feed() {
        let source = source_for("m1f").expect("m1f is an income source");
        assert_eq!(source.commands.len(), 1);
        let cmd = &source.commands[0];
        assert_eq!(cmd.schema, "dividend-list/v1");
        assert_eq!(
            (cmd.command)("2026-01-01", "2026-12-31"),
            [
                "dividends",
                "list",
                "--since",
                "2026-01-01",
                "--until",
                "2026-12-31",
                "--json"
            ]
        );
    }

    #[test]
    fn m1f_dividends_split_taxable_from_retirement_and_fail_closed() {
        let dto = json!({
            "schema": "dividend-list/v1",
            "truncated": false,
            "items": [
                m1f_row("INDIVIDUAL", Some(false), "1.25"),
                m1f_row("JOINT", Some(false), "0.75"),
                m1f_row("ROTH_IRA", Some(true), "4.00"),
                m1f_row("TRADITIONAL_IRA", Some(true), "3.00"),
                m1f_row("CUSTODIAL", Some(false), "9.00"),
                m1f_row("INDIVIDUAL", None, "2.00"),
            ]
        });
        let rows = read_m1f_dividends(&dto, "m1f").expect("reads");
        // The reader states the class it read; the account is a separate fact.
        assert!(rows.iter().all(|r| r.kind == IncomeKind::Dividend));
        let accounts: Vec<&AccountTax> = rows.iter().map(|r| &r.account).collect();
        assert_eq!(
            accounts,
            [
                &AccountTax::Household,
                &AccountTax::Household,
                &AccountTax::Retirement,
                &AccountTax::Retirement,
                &AccountTax::NotHousehold("CUSTODIAL".into()),
                &AccountTax::Unstamped,
            ]
        );
        assert_eq!(rows[0].symbol.as_deref(), Some("VTI"));
        assert_eq!(rows[0].amount, Amount::parse("1.25").unwrap());

        // Only the taxable accounts reach the figure; the IRA income is noted.
        let taxable_only: Vec<IncomeRow> = rows[..4].to_vec();
        let income = crate::estimate::investment_income::sum(&taxable_only).expect("sums");
        assert_eq!(income.ordinary_dividends, Amount::parse("2.00").unwrap());
        assert!(income.notes.iter().any(|n| n.contains("$7.00")));
        // The custodial and unstamped rows each refuse the whole summation.
        let refusals = crate::estimate::investment_income::sum(&rows).expect_err("refuses");
        assert_eq!(refusals.len(), 2, "{refusals:?}");
        assert!(refusals[0].contains("CUSTODIAL"));
        assert!(refusals[1].contains("retirement-account flag"));
    }

    #[test]
    fn a_non_dividend_description_refuses_even_in_a_taxable_account() {
        let mut row = m1f_row("INDIVIDUAL", Some(false), "5.00");
        row["description"] = json!("Capital Gain Distribution");
        let dto = json!({ "schema": "dividend-list/v1", "items": [row] });
        let rows = read_m1f_dividends(&dto, "m1f").expect("reads");
        assert!(matches!(&rows[0].kind, IncomeKind::Unclassified(e) if e.contains("Capital Gain")));
    }

    #[test]
    fn a_page_capped_m1f_feed_refuses() {
        let dto = json!({ "schema": "dividend-list/v1", "truncated": true, "items": [] });
        let err = read_m1f_dividends(&dto, "m1f").unwrap_err();
        assert!(err.contains("truncated"), "{err}");
    }

    /// An sfi capture holding both feeds: the rows and the provider's own
    /// total (dummy values).
    fn sfi_capture(as_of: &str, provider_ytd: Option<(u16, &str)>) -> Value {
        let mut sources = json!({
            "interest-list/v1": { "schema": "interest-list/v1", "items": [
                { "id": "s1", "date": "2026-07-31",
                  "amount": { "amount": "10.00", "currency": "USD" } },
                { "id": "s2", "date": "2026-08-31",
                  "amount": { "amount": "10.00", "currency": "USD" } } ] }
        });
        if let Some((year, ytd)) = provider_ytd {
            sources["interest-ytd/v1"] = json!({
                "schema": "interest-ytd/v1", "year": year,
                "ytd": { "amount": ytd, "currency": "USD" },
                "source": "provider_estimate"
            });
        }
        json!({
            "schema": INCOME_SCHEMA, "provider": "sfi", "year": 2026,
            "as_of": as_of, "sources": sources
        })
    }

    #[test]
    fn sfi_carries_its_own_total_as_an_optional_cross_check_feed() {
        let source = source_for("sfi").expect("sfi is an income source");
        let ytd = source
            .commands
            .iter()
            .find(|c| c.schema == "interest-ytd/v1")
            .expect("the cross-check feed");
        assert!(matches!(ytd.read, FeedRead::InterestYtd(_)));
        assert_eq!(
            (ytd.command)("2026-01-01", "2026-12-31"),
            ["interest", "ytd", "--year", "2026", "--json"]
        );
    }

    #[test]
    fn the_provider_total_is_read_but_never_summed() {
        let snap = sfi_capture("2026-09-10", Some((2026, "25.00")));
        // rows_of skips the cross-check feed: two rows, not three.
        assert_eq!(rows_of(&snap).expect("reads").len(), 2);
        assert_eq!(
            provider_ytd_of(&snap).expect("reads"),
            Some(ProviderYtd {
                year: 2026,
                amount: Amount::parse("25.00").unwrap(),
                source: "provider_estimate".into(),
            })
        );
        // A capture without the feed (a failed or older read) has none.
        let bare = sfi_capture("2026-09-10", None);
        assert_eq!(provider_ytd_of(&bare).expect("reads"), None);
        // A stored total with no Money `ytd` is loud.
        let mut torn = snap.clone();
        torn["sources"]["interest-ytd/v1"]["ytd"] = json!(null);
        assert!(provider_ytd_of(&torn).unwrap_err().contains("ytd"));
    }

    #[test]
    fn the_projection_reads_each_capture_by_its_own_date_and_total() {
        let sfi = sfi_capture("2026-09-10", Some((2026, "25.00")));
        let (income, p) = analyze(&[&sfi]).expect("projects");
        // 20.00 through Aug 31 (243 days) → 30.04; sfi's own 25.00 sits
        // between the rows and the projection.
        assert_eq!(p.ytd, income.interest);
        assert_eq!(p.projected, Amount::parse("30.04").unwrap());
        let check = p.streams[0].cross_check.as_ref().expect("checked");
        assert_eq!(
            check.status,
            investment_income::CrossCheckStatus::ProviderAhead
        );
        assert_eq!(
            projected_interest_total(&[&sfi], "ignored").as_deref(),
            Some("30.04")
        );
        // Captured after the year closed: the rows are exact.
        let closed = sfi_capture("2027-01-04", None);
        assert_eq!(
            analyze(&[&closed]).expect("projects").1.projected,
            Amount::parse("20.00").unwrap()
        );
        // Captures from two tax years never mix.
        let mut other = sfi_capture("2026-09-10", None);
        other["year"] = json!(2025);
        other["provider"] = json!("rhd");
        let err = analyze(&[&sfi, &other]).unwrap_err();
        assert!(err[0].contains("more than one tax year"), "{err:?}");
        // One provider captured twice is a caller error, never a double count.
        let err = analyze(&[&sfi, &sfi]).unwrap_err();
        assert!(err[0].contains("two income captures for `sfi`"), "{err:?}");
    }

    #[test]
    fn rows_of_dispatches_by_provider_and_schema_and_fails_loud() {
        let snapshot = json!({
            "schema": INCOME_SCHEMA,
            "provider": "rhd",
            "year": 2026,
            "as_of": "2026-08-27",
            "sources": {
                "dividend-list/v1": { "schema": "dividend-list/v1", "items": [
                    { "id": "a", "date": "2026-07-07", "symbol": "SAMPL",
                      "amount": { "amount": "12.34", "currency": "USD" } } ] },
                "interest-list/v1": { "schema": "interest-list/v1", "items": [
                    { "id": "b", "date": "2026-07-31", "direction": "credit",
                      "amount": { "amount": "4.00", "currency": "USD" } } ] }
            }
        });
        let rows = rows_of(&snapshot).expect("reads both feeds");
        assert_eq!(rows.len(), 2);
        // An unknown schema in the envelope is loud, never silently empty.
        let unknown = json!({
            "schema": INCOME_SCHEMA, "provider": "rhd",
            "sources": { "mystery/v1": {} }
        });
        let err = rows_of(&unknown).expect_err("no reader");
        assert!(err.contains("mystery/v1"), "{err}");
    }
}
