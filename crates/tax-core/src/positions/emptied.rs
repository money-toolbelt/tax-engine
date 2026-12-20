//! The emptied-account signal over the store: each provider's trailing run
//! of empty readings, and the latest trade captured after it began.

use super::*;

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
pub(super) fn attach_trades_after(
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
    for (year, pts) in years {
        for pt in pts {
            let Some(run) = runs.get_mut(&pt.provider) else {
                continue;
            };
            // A capture that did not read cannot rule a trade out, if it is
            // of a year the run spans: the years are read from the earliest
            // run's start, and an older one holds no trade after this run's.
            let spans = year_of(&run.since).is_some_and(|since| year >= since);
            if pt.unreadable_sources > 0 && spans {
                run.trades_unread = Some(year);
            }
            // A retirement or unstamped account's trades are in `wash_only`.
            let latest_after = pt
                .trades
                .iter()
                .chain(pt.wash_only.iter().map(|w| &w.trade))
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

#[cfg(test)]
mod tests;
