//! The stored captures that still carry a warning, for `tax doctor`.

use super::*;
use crate::error::CliError;
use crate::store::Store;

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
    pub(super) fn pulled_for(self, provider: &str) -> bool {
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
    // Another login's capture is left out and noted, as the trades and
    // income captures are and as every other positions read does.
    let contents = store.backend().read_files(&latest_positions)?;
    let parsed: Vec<(String, Option<Value>)> = latest_positions
        .iter()
        .cloned()
        .zip(contents)
        .map(|(rel, content)| (rel, content.as_deref().and_then(positions::parse_snapshot)))
        .collect();
    let read = crate::capture_store::one_login_why(store, parsed)?;
    for (rel, snap) in latest_positions.into_iter().zip(read) {
        let snap = match snap {
            Ok(snap) => snap,
            Err(Some(_)) => continue,
            Err(None) => {
                out.unreadable.push(rel);
                continue;
            }
        };
        out.positions += 1;
        out.warned
            .extend(WarnedCapture::of(CaptureKind::Positions, rel, None, &snap));
    }
    out.warned
        .sort_by(|a, b| (a.kind, a.year, &a.provider).cmp(&(b.kind, b.year, &b.provider)));
    Ok(out)
}
