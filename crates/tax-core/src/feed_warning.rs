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

use serde_json::Value;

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

#[cfg(test)]
mod tests;
