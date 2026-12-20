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
pub const DIR: &str = crate::capture_store::INCOME_DIR;
/// The envelope schema.
pub const INCOME_SCHEMA: &str = "tax-income/v1";

/// One provider's income feeds.
pub struct IncomeSource {
    /// Capabilities of the row readers, independent of which payments occurred.
    pub dividends: bool,
    pub interest: bool,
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
/// which of those are the household's taxable income. alp serves
/// `dividends list` under the same `dividend-list/v1` tag as rhd, but its
/// rows are Alpaca's DIV* and INT* activities as the API returns them,
/// classified by `activity_type` ([`read_alp_income`]); an unrecognized
/// subtype refuses.
pub const INCOME_SOURCES: &[IncomeSource] = &[
    IncomeSource {
        source_cli: "rhd",
        dividends: true,
        interest: true,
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
        dividends: false,
        interest: true,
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
        dividends: true,
        interest: true,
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
        dividends: true,
        interest: false,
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
        dividends: !b.income_feed.types().is_empty(),
        interest: !b.income_feed.types().is_empty(),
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
    // Every row feed is required: a capture missing one would read as a
    // provider with none of that income.
    if let Some(missing) = source
        .commands
        .iter()
        .find(|c| matches!(c.read, FeedRead::Rows(_)) && !sources.contains_key(c.schema))
    {
        return Err(format!(
            "`{provider_name}` income capture lacks `{}`, a feed every capture of it carries",
            missing.schema
        ));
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
/// A prior-year capture taken on or before that year's December 31 could
/// not see the year's last payments, and one whose feed warned may be
/// missing rows, so its provider is treated the same way: its rows still
/// count, but "no prior-year return of capital" is not known from it. Reads the two years' captures.
pub fn return_of_capital_neighbours(
    store: &Store,
    year: u16,
) -> (
    crate::estimate::return_of_capital::Neighbours,
    Vec<crate::estimate::return_of_capital::Unread>,
) {
    let read = |y: u16, consequence: String| {
        let captures = read_captures(store, y).map_err(|e| e.to_string());
        // The providers whose capture of `y` was taken after its last day.
        let year_end = format!("{y}-12-31");
        let whole_year: std::collections::BTreeSet<String> = captures
            .iter()
            .flat_map(|(stored, _)| stored)
            .filter(|snap| {
                capture_store::as_of(snap).is_some_and(|d| d.get(..10) > Some(year_end.as_str()))
                    && crate::feed_warning::of_capture(snap).is_empty()
            })
            .filter_map(|snap| snap.get("provider").and_then(Value::as_str))
            .map(str::to_string)
            .collect();
        let captures = captures
            .as_ref()
            .map(|(stored, torn)| (stored.as_slice(), torn.as_slice()))
            .map_err(String::as_str);
        let (providers, rows, unread) = return_of_capital_read(y, captures, true, &consequence);
        (providers, whole_year, rows, unread)
    };
    let (mut prior_providers, whole_year, prior, mut unread) = read(
        year - 1,
        format!(
            "a {year} return of capital there is compared only with a positions capture after \
             {year}-02-15"
        ),
    );
    prior_providers.retain(|p| whole_year.contains(p));
    let (_, _, next, next_unread) = read(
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
            withholding: match item.get("withholding") {
                None | Some(Value::Null) => Amount::ZERO,
                Some(_) => money_at(item, "withholding").ok_or_else(|| {
                    format!(
                        "{provider} dividend row {} has a withholding that is not a Money amount",
                        str_at(item, "id")
                    )
                })?,
            },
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
mod tests;
