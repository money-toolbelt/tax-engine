//! The data-integrity warnings a family CLI's list envelope carries
//! (cli-common `Paged::warn`, v0.34.0): `warnings: [{code, message}]`
//! beside `items`, omitted when empty. Each CLI documents its kebab-case
//! codes (etrade-cli's `short-read` for a transaction walk that stopped
//! early, a failed lots fetch; fidelity-cli's history coverage gap, a stale
//! positions snapshot, unlisted rows; florida-prepaid-cli's `basis-unknown`,
//! `unknown-activity`, `undated-row`, `unmatched-account`, `unreadable-row`
//! and `unknown-category`). Any warning, known code or not, means the feed's
//! rows are possibly incomplete — for fpp, that the gift ledger's
//! contributions or the year's withdrawals may be short.
//!
//! A capture stores the warnings with the DTO they arrived on (the trades
//! capture unions them across its windows), and every screen that reads
//! the provider's rows names them: the holdings join, the loss-harvest
//! screen, the wash-sale look-back, the realized figure and the income
//! fill. A provider that emits none is read exactly as before. [`stored`]
//! lists every stored capture that still carries one, for `tax doctor`.

use crate::error::CliError;
use serde_json::Value;

use crate::store::Store;

/// One warning, as the CLI wrote it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FeedWarning {
    pub code: String,
    pub message: String,
}

impl std::fmt::Display for FeedWarning {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        if self.message.is_empty() {
            f.write_str(&self.code)
        } else {
            write!(f, "{}: {}", self.code, self.message)
        }
    }
}

/// The warnings on one list envelope. An entry that is not a `{code,
/// message}` object still warns: its code reads `unrecognized` and its
/// message is the entry itself, so a shape change is never silent.
pub fn of(dto: &Value) -> Vec<FeedWarning> {
    dto.get("warnings").map(list).unwrap_or_default()
}

/// A `warnings` value itself, read as [`of`] reads an envelope's (a trades
/// capture's month record stores one beside its window).
pub fn list(list: &Value) -> Vec<FeedWarning> {
    let entries: Vec<&Value> = match list {
        Value::Array(items) => items.iter().collect(),
        Value::Null => Vec::new(),
        other => vec![other],
    };
    entries
        .into_iter()
        .map(|entry| {
            let text = |key: &str| {
                entry
                    .get(key)
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(str::to_string)
            };
            match text("code") {
                Some(code) => FeedWarning {
                    code,
                    message: text("message").unwrap_or_default(),
                },
                None => FeedWarning {
                    code: "unrecognized".to_string(),
                    message: match entry {
                        Value::String(s) => s.clone(),
                        other => other.to_string(),
                    },
                },
            }
        })
        .collect()
}

impl FeedWarning {
    /// The warning as a list envelope carries it.
    pub fn to_value(&self) -> Value {
        serde_json::json!({ "code": self.code, "message": self.message })
    }
}

/// Codes whose message names the days it is about, so a capture taints only
/// the months those days fall in: fid's `history-gap` says where the
/// imported history does not reach, as `before D`, `D1 to D2` and `after D`
/// (fidelity-cli `Coverage::missing`). Every other code is about the whole
/// read that carried it (a `short-read` cannot say which month lost rows).
const SPAN_NAMING_CODES: &[&str] = &["history-gap"];

/// A run of days a warning names, inclusive of its dates.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Span {
    Before(String),
    Between(String, String),
    After(String),
}

impl Span {
    /// Whether the span reaches any day of `since..=until` (ISO days).
    fn overlaps(&self, since: &str, until: &str) -> bool {
        match self {
            Span::Before(d) => since < d.as_str(),
            Span::Between(from, to) => since <= to.as_str() && until >= from.as_str(),
            Span::After(d) => until > d.as_str(),
        }
    }
}

/// An ISO day (`YYYY-MM-DD`) at the start of `text`.
fn iso_day(text: &str) -> Option<&str> {
    let day = text.get(..10)?;
    let b = day.as_bytes();
    let digits = |r: std::ops::Range<usize>| b[r].iter().all(u8::is_ascii_digit);
    (digits(0..4) && b[4] == b'-' && digits(5..7) && b[7] == b'-' && digits(8..10)).then_some(day)
}

/// The spans a span-naming warning's message names: each ISO day read with
/// the word before it (`before`, `after`) or the day after it (`D1 to D2`,
/// `D1..D2`). A day in any other phrase names no span.
fn spans(w: &FeedWarning) -> Vec<Span> {
    if !SPAN_NAMING_CODES.contains(&w.code.as_str()) {
        return Vec::new();
    }
    let text = w.message.as_str();
    let mut out = Vec::new();
    let mut i = 0;
    while i < text.len() {
        let Some(day) = text.get(i..).and_then(iso_day) else {
            i += text[i..].chars().next().map_or(1, char::len_utf8);
            continue;
        };
        let before = text[..i].trim_end();
        let tail = &text[i + 10..];
        let rest = tail
            .strip_prefix(" to ")
            .or_else(|| tail.strip_prefix(".."));
        if let Some((rest, to)) = rest.and_then(|r| iso_day(r).map(|to| (r, to))) {
            out.push(Span::Between(day.to_string(), to.to_string()));
            // On past the second day: `rest` starts at it.
            i = text.len() - rest.len() + 10;
            continue;
        }
        if before.ends_with("before") {
            out.push(Span::Before(day.to_string()));
        } else if before.ends_with("after") {
            out.push(Span::After(day.to_string()));
        }
        i += 10;
    }
    out
}

/// Codes about rows served without their account's tax stamp, not rows
/// missing: etrd's `account-unstamped` (a row naming an account its list
/// does not describe) and fid's `unknown-account-kind` (an account whose
/// kind fid cannot tell). Such a warning is about the months holding an
/// unstamped row: a re-read there picks up the stamp once the CLI can give
/// it, and the other months reuse.
const ROW_STAMP_CODES: &[&str] = &["account-unstamped", "unknown-account-kind"];

/// Which of `months` (the `(since, until)` windows one read covered, in
/// order) a warning on that read taints: the months its named days fall in
/// (fid's `history-gap`), the months of `unstamped_days` (the days of the
/// read's rows with no account-tax stamp) for a stamp code, else every
/// month of the read. A warning whose days miss every month taints them
/// all too, since it is then about something the attribution cannot place.
pub fn taints(
    w: &FeedWarning,
    months: &[(String, String)],
    unstamped_days: &[String],
) -> Vec<bool> {
    let named = spans(w);
    let stamp = ROW_STAMP_CODES.contains(&w.code.as_str());
    let hit: Vec<bool> = months
        .iter()
        .map(|(since, until)| {
            if stamp {
                unstamped_days
                    .iter()
                    .any(|d| d.as_str() >= since.as_str() && d.as_str() <= until.as_str())
            } else {
                named.iter().any(|s| s.overlaps(since, until))
            }
        })
        .collect();
    if hit.iter().any(|h| *h) {
        hit
    } else {
        vec![true; months.len()]
    }
}

/// One provider feed's warnings, as the screens name them.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Warned {
    pub provider: String,
    /// The feed, by what it lists (`positions`, `accounts`,
    /// `transactions`), else its schema.
    pub feed: String,
    pub warnings: Vec<FeedWarning>,
}

/// The feed a schema names, in words.
pub fn feed_name(schema: &str) -> &str {
    match schema {
        crate::brokerage::POSITIONS_SCHEMA => "positions",
        crate::brokerage::ACCOUNTS_SCHEMA => "accounts",
        crate::brokerage::TRANSACTIONS_SCHEMA => "transactions",
        other => other,
    }
}

/// Every warned feed in a stored capture (`sources.<schema>`), in schema
/// order: one entry per source DTO that carries a warning.
pub fn of_capture(snap: &Value) -> Vec<Warned> {
    let provider = snap.get("provider").and_then(Value::as_str).unwrap_or("?");
    snap.get("sources")
        .and_then(Value::as_object)
        .into_iter()
        .flatten()
        .filter_map(|(schema, dto)| {
            let warnings = of(dto);
            (!warnings.is_empty()).then(|| Warned {
                provider: provider.to_string(),
                feed: feed_name(schema).to_string(),
                warnings,
            })
        })
        .collect()
}

/// Fold one more response's warnings into the union DTO a capture stores,
/// keeping each distinct warning once and the first response's order. The
/// collector's write side; kept for its tests until the collector owns it.
#[cfg(test)]
fn merge_into(base: &mut Value, more: &Value) {
    let Some(incoming) = more.get("warnings").and_then(Value::as_array) else {
        return;
    };
    if incoming.is_empty() {
        return;
    }
    let Some(obj) = base.as_object_mut() else {
        return;
    };
    let list = obj
        .entry("warnings")
        .or_insert_with(|| Value::Array(Vec::new()));
    if !list.is_array() {
        *list = Value::Array(vec![list.take()]);
    }
    let list = list.as_array_mut().expect("an array by the line above");
    for w in incoming {
        if !list.contains(w) {
            list.push(w.clone());
        }
    }
}

/// The clause a capture's pull note carries when a feed it stored warned:
/// `; the CLI warned the feed may be incomplete (transactions: short-read:
/// …)`. Empty with nothing warned. The collector's write side; kept for its
/// tests until the collector owns it.
#[cfg(test)]
fn capture_clause<'a>(dtos: impl IntoIterator<Item = (&'a str, &'a Value)>) -> String {
    let said: Vec<String> = dtos
        .into_iter()
        .flat_map(|(schema, dto)| {
            of(dto)
                .into_iter()
                .map(move |w| format!("{}: {w}", feed_name(schema)))
        })
        .collect();
    if said.is_empty() {
        String::new()
    } else {
        format!(
            "; the CLI warned the feed may be incomplete ({})",
            said.join("; ")
        )
    }
}

/// The sentence naming each warned feed and its warnings, then what follows
/// from them for the screen quoting it; `None` with nothing warned.
pub fn note(warned: &[Warned], consequence: &str) -> Option<String> {
    if warned.is_empty() {
        return None;
    }
    let listed: Vec<String> = warned
        .iter()
        .map(|w| {
            let said: Vec<String> = w.warnings.iter().map(FeedWarning::to_string).collect();
            format!("{} {} ({})", w.provider, w.feed, said.join("; "))
        })
        .collect();
    Some(format!(
        "the provider CLI warned its feed may be incomplete: {} — {consequence}",
        listed.join(", ")
    ))
}

// ------------------------------------------ the stored captures still warned

/// The `tax pull` section a stored capture comes from. Its name is the
/// section's `--only` value.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum CaptureKind {
    /// `trades/<year>/<provider>.json`.
    Trades,
    /// `positions/<as-of>/<provider>.json`: the holdings, balances and
    /// accounts a provider reported that day.
    Positions,
    /// `income/<year>/<provider>.json`.
    Income,
}

impl CaptureKind {
    pub fn as_str(self) -> &'static str {
        match self {
            CaptureKind::Trades => "trades",
            CaptureKind::Positions => "positions",
            CaptureKind::Income => "income",
        }
    }

    /// Whether a `tax pull` source still captures `provider` for this kind.
    fn pulled_for(self, provider: &str) -> bool {
        match self {
            CaptureKind::Trades => crate::trades::source_for(provider).is_some(),
            CaptureKind::Positions => crate::positions::source_for(provider).is_some(),
            CaptureKind::Income => crate::income::source_for(provider).is_some(),
        }
    }
}

/// One warning a stored capture still carries.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Carried {
    /// The feed whose stored DTO carries it ([`feed_name`]); `None` for a
    /// warning that only a trades month record names.
    pub feed: Option<String>,
    pub warning: FeedWarning,
    /// The months (`YYYY-MM`) of a trades capture whose record carries it,
    /// in order. Empty for a positions or income capture, which a pull reads
    /// whole, and for a trades warning no month record places, which is
    /// about the whole year.
    pub months: Vec<String>,
}

/// A stored capture whose provider CLI warned its feed may be incomplete.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WarnedCapture {
    pub provider: String,
    pub kind: CaptureKind,
    /// The tax year of a trades or income capture.
    pub year: Option<u16>,
    /// The date the capture was assembled (its `as_of`).
    pub as_of: Option<String>,
    /// The capture's store-relative path.
    pub path: String,
    pub warnings: Vec<Carried>,
}

impl WarnedCapture {
    /// The warnings a stored capture carries, `None` when it carries none:
    /// each warned feed's in schema order, then any that a trades month
    /// record names and no feed's DTO does.
    pub fn of(kind: CaptureKind, path: String, year: Option<u16>, snap: &Value) -> Option<Self> {
        let months = match kind {
            CaptureKind::Trades => crate::trades::warned_months(snap),
            CaptureKind::Positions | CaptureKind::Income => Vec::new(),
        };
        let months_of = |w: &FeedWarning| -> Vec<String> {
            months
                .iter()
                .filter(|(_, on)| on.contains(w))
                .map(|(since, _)| since.get(..7).unwrap_or(since).to_string())
                .collect()
        };
        let mut warnings: Vec<Carried> = Vec::new();
        for warned in of_capture(snap) {
            for w in warned.warnings {
                warnings.push(Carried {
                    feed: Some(warned.feed.clone()),
                    months: months_of(&w),
                    warning: w,
                });
            }
        }
        for w in months.iter().flat_map(|(_, on)| on) {
            if !warnings.iter().any(|c| &c.warning == w) {
                warnings.push(Carried {
                    feed: None,
                    months: months_of(w),
                    warning: w.clone(),
                });
            }
        }
        if warnings.is_empty() {
            return None;
        }
        Some(WarnedCapture {
            provider: snap
                .get("provider")
                .and_then(Value::as_str)
                .unwrap_or("?")
                .to_string(),
            kind,
            year,
            as_of: snap
                .get("as_of")
                .and_then(Value::as_str)
                .map(str::to_string),
            path,
            warnings,
        })
    }

    /// The `tax pull` that reads the capture again. A pull reads a positions
    /// or income capture whole, and never reuses a trades month whose record
    /// carries a warning, so the next pull of the provider's section reads
    /// everything a warning reaches. `None` when no pull source captures the
    /// provider for this kind any more.
    pub fn reread(&self) -> Option<String> {
        if !self.kind.pulled_for(&self.provider) {
            return None;
        }
        let year = match (self.kind, self.year) {
            (CaptureKind::Trades | CaptureKind::Income, Some(y)) => format!("--year {y} "),
            _ => String::new(),
        };
        Some(format!(
            "tax pull {year}--only {} --provider {} --force",
            self.kind.as_str(),
            self.provider
        ))
    }
}

/// What [`stored`] found.
#[derive(Debug, Default)]
pub struct Stored {
    /// Every capture still carrying a warning: trades, then positions, then
    /// income, each by year and provider.
    pub warned: Vec<WarnedCapture>,
    /// How many captures of each kind were read.
    pub trades: usize,
    pub positions: usize,
    pub income: usize,
    /// The captures that are listed but do not read back (store-relative
    /// paths), whatever their kind: a trades or income file that is gone
    /// or not JSON, and a provider's latest positions file that is gone,
    /// not JSON or not a `tax-position/v1` capture. Whether they carry a
    /// warning is unknown.
    pub unreadable: Vec<String>,
}

/// Every stored capture that still carries a feed warning: each year's
/// trades and income captures, and each provider's latest positions capture
/// (an older one is history a later pull superseded). It reads the store
/// only, never a provider CLI. It costs three listings, and on a
/// [`crate::drive::Backend::read_only`] store one batched read of the files
/// they name, served from the read cache where it holds them.
pub fn stored(store: &Store) -> Result<Stored, CliError> {
    use crate::capture_store::{self, CaptureFile};
    use crate::{income, positions, trades};

    let trades_listing = capture_store::list_years(store, trades::DIR)?;
    let income_listing = capture_store::list_years(store, income::DIR)?;
    let dated = positions::dated(store, None)?;
    let latest_positions: Vec<String> = dated
        .providers()
        .filter_map(|p| dated.dates(p).first().map(|date| positions::rel(date, p)))
        .collect();
    let mut rels = trades_listing.rels();
    rels.extend(income_listing.rels());
    rels.extend(latest_positions.iter().cloned());
    store.backend().prefetch(&rels);

    let mut out = Stored::default();
    let year_stores = [
        (
            CaptureKind::Trades,
            &trades_listing,
            trades::TRADES_SCHEMA,
            trades::rel as fn(u16, &str) -> String,
        ),
        (
            CaptureKind::Income,
            &income_listing,
            income::INCOME_SCHEMA,
            income::rel,
        ),
    ];
    for (kind, listing, schema, rel) in year_stores {
        for (year, files) in listing.read(store, |_| true, schema)? {
            for file in files {
                let snap = match file {
                    CaptureFile::Snapshot(snap) => snap,
                    // Said where it was read (`capture_store`): not this login's.
                    CaptureFile::OtherLogin { .. } => continue,
                    CaptureFile::Torn { provider } => {
                        out.unreadable.push(rel(year, &provider));
                        continue;
                    }
                };
                match kind {
                    CaptureKind::Trades => out.trades += 1,
                    _ => out.income += 1,
                }
                let provider = snap.get("provider").and_then(Value::as_str).unwrap_or("?");
                out.warned.extend(WarnedCapture::of(
                    kind,
                    rel(year, provider),
                    Some(year),
                    &snap,
                ));
            }
        }
    }
    // Read by path rather than through `read_latest_snapshots_in`, which
    // drops a file that does not parse: here that file is named, so a
    // positions capture whose warnings cannot be read never reads as clean.
    let contents = store.backend().read_files(&latest_positions)?;
    for (rel, content) in latest_positions.into_iter().zip(contents) {
        let Some(snap) = content.as_deref().and_then(positions::parse_snapshot) else {
            out.unreadable.push(rel);
            continue;
        };
        out.positions += 1;
        out.warned
            .extend(WarnedCapture::of(CaptureKind::Positions, rel, None, &snap));
    }
    out.warned
        .sort_by(|a, b| (a.kind, a.year, &a.provider).cmp(&(b.kind, b.year, &b.provider)));
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn warnings_read_whatever_their_shape_and_none_reads_as_none() {
        let dto = json!({ "items": [], "warnings": [
            { "code": "short-read", "message": "the walk stopped after 3 pages" },
            { "code": "lots-unavailable" },
            "a bare string"
        ]});
        let got: Vec<String> = of(&dto).iter().map(FeedWarning::to_string).collect();
        assert_eq!(
            got,
            [
                "short-read: the walk stopped after 3 pages",
                "lots-unavailable",
                "unrecognized: a bare string"
            ]
        );
        assert!(of(&json!({ "items": [] })).is_empty());
        assert!(of(&json!({ "items": [], "warnings": [] })).is_empty());
        assert_eq!(of(&json!({ "warnings": { "code": "x" } })).len(), 1);
    }

    #[test]
    fn a_union_keeps_each_distinct_warning_once() {
        let mut base = json!({ "schema": "brokerage-transaction-list/v1" });
        let a = json!({ "warnings": [{ "code": "short-read", "message": "m1" }] });
        let b = json!({ "warnings": [
            { "code": "short-read", "message": "m1" },
            { "code": "short-read", "message": "m2" }
        ]});
        merge_into(&mut base, &a);
        merge_into(&mut base, &b);
        merge_into(&mut base, &json!({}));
        assert_eq!(base["warnings"].as_array().unwrap().len(), 2);
    }

    #[test]
    fn a_capture_names_each_warned_feed() {
        let snap = json!({ "provider": "fid", "sources": {
            "position-list/v1": { "items": [], "warnings": [
                { "code": "stale-positions", "message": "as of 2026-09-18" }
            ]},
            "brokerage-account-list/v1": { "items": [] }
        }});
        let warned = of_capture(&snap);
        assert_eq!(warned.len(), 1);
        assert_eq!(warned[0].feed, "positions");
        let said = note(&warned, "so this may miss some").unwrap();
        assert!(
            said.contains("fid positions (stale-positions: as of 2026-09-18) — so this may"),
            "{said}"
        );
        assert!(note(&[], "x").is_none());
        let sources = snap["sources"].as_object().unwrap();
        assert_eq!(
            capture_clause(sources.iter().map(|(k, v)| (k.as_str(), v))),
            "; the CLI warned the feed may be incomplete (positions: stale-positions: as of \
             2026-09-18)"
        );
        assert_eq!(capture_clause(std::iter::empty()), "");
    }

    /// fid's `history-gap` names the days its history misses, so it taints
    /// only their months; a walk warning, or a gap whose days miss the read,
    /// taints every month of the read.
    #[test]
    fn a_warning_taints_the_months_it_names_else_the_whole_read() {
        let months: Vec<(String, String)> = [
            ("2026-01-01", "2026-01-31"),
            ("2026-02-01", "2026-02-28"),
            ("2026-03-01", "2026-03-31"),
            ("2026-04-01", "2026-04-30"),
            ("2026-05-01", "2026-05-31"),
            ("2026-06-01", "2026-06-30"),
        ]
        .iter()
        .map(|(a, b)| (a.to_string(), b.to_string()))
        .collect();
        let w = |code: &str, message: &str| FeedWarning {
            code: code.into(),
            message: message.into(),
        };
        // fidelity-cli's wording: before the first import, a gap between
        // two, and after the last.
        let gap = w(
            "history-gap",
            "no imported history covers account …1111 before 2026-02-01, 2026-03-10 to \
             2026-03-20, after 2026-05-31; rows there are not in this list (import a \
             history export that covers them)",
        );
        assert_eq!(
            taints(&gap, &months, &[]),
            [true, false, true, false, false, true]
        );
        // `D1..D2` reads as a span too, and a day in another phrase does not.
        let dotted = w(
            "history-gap",
            "imports end 2026-06-30; nothing covers 2026-04-02..2026-04-03",
        );
        assert_eq!(
            taints(&dotted, &months, &[]),
            [false, false, false, true, false, false]
        );
        // A walk warning names no span: every month of the read.
        let short = w("short-read", "E*TRADE reported 4 rows before 2026-02-01");
        assert_eq!(taints(&short, &months, &[]), [true; 6]);
        // A gap whose days miss the read cannot be placed: every month.
        let elsewhere = w(
            "history-gap",
            "no imported history covers account …1111 before 2025-06-01",
        );
        assert_eq!(taints(&elsewhere, &months, &[]), [true; 6]);
        // A stamp warning reaches the months of the rows it left unstamped.
        let unstamped = w(
            "account-unstamped",
            "1 transaction(s) served for …1111 name account …5555, which the account list \
             does not describe; they carry no registration or is_retirement",
        );
        assert_eq!(
            taints(&unstamped, &months, &["2026-04-06".to_string()]),
            [false, false, false, true, false, false]
        );
        assert_eq!(taints(&unstamped, &months, &[]), [true; 6]);
        assert_eq!(
            gap.to_value(),
            json!({ "code": "history-gap", "message": gap.message })
        );
    }
}
