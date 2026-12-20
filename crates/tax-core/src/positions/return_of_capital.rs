//! The return-of-capital checks: each payment held against the positions
//! around it.

use super::*;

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
pub(super) fn checked(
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
pub(super) fn side<'a>(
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

#[cfg(test)]
mod tests;
