//! The return-of-capital checks read from a store: the income captures of
//! the years either side, the positions listing and the bracketing
//! captures, as `return_of_capital_checks` wires them.

use super::*;
use crate::drive::Backend;
use crate::estimate::return_of_capital::{Outcome, Payment, UnreadCode};
use serde_json::json;

fn store_at(dir: &std::path::Path) -> Store {
    Store::new(Backend::Mount(dir.to_path_buf()))
}

/// An alp income capture of `year` taken on `as_of`: the Alpaca activities
/// given as `(type, date, symbol, net amount)`.
fn income(store: &Store, year: u16, as_of: &str, rows: &[(&str, &str, &str, &str)]) {
    let items: Vec<Value> = rows
        .iter()
        .enumerate()
        .map(|(i, (kind, date, symbol, amount))| {
            json!({ "id": format!("a{i}"), "activity_type": kind, "date": date,
                    "symbol": symbol, "net_amount": amount })
        })
        .collect();
    let capture = json!({
        "schema": crate::income::INCOME_SCHEMA, "provider": "alp", "year": year,
        "as_of": as_of,
        "sources": { "dividend-list/v1": { "schema": "dividend-list/v1", "items": items } }
    });
    crate::income::write(store, &crate::income::rel(year, "alp"), &capture).unwrap();
}

/// An alp positions capture on `date` holding 10 SAMPA at `entry` a share.
fn held(store: &Store, date: &str, entry: &str) {
    let capture = assemble(
        "alp",
        date,
        PositionKind::Asset,
        &[(
            "position-list/v1",
            json!({ "schema": "position-list/v1", "items": [
                { "symbol": "SAMPA", "qty": "10",
                  "average_entry_price": { "amount": entry, "currency": "USD" },
                  "market_value": { "amount": "1000.00", "currency": "USD" } } ] }),
        )],
    );
    write(store, &rel(date, "alp"), &capture).unwrap();
}

/// A 2026 return of capital of 3.30 on SAMPA, paid June 1.
fn payment() -> Payment {
    Payment {
        provider: "alp".into(),
        symbol: "SAMPA".into(),
        amount: Amount::parse("3.30").unwrap(),
        dates: vec!["2026-06-01".into()],
    }
}

/// The year's checks once the prior year's capture is written: a 2025
/// capture from after its year end with no return of capital, so a
/// "before" capture early in 2026 counts.
fn with_prior(dir: &std::path::Path) -> Store {
    let store = store_at(dir);
    income(
        &store,
        2025,
        "2026-01-10",
        &[("DIV", "2025-06-01", "SAMPA", "2.00")],
    );
    store
}

#[test]
fn no_payment_reads_nothing() {
    let tmp = tempfile::tempdir().unwrap();
    // Not even a store that exists.
    let store = store_at(&tmp.path().join("absent"));
    let out = return_of_capital_checks(&store, 2026, &[]);
    assert!(out.checks.is_empty());
    assert!(out.unread.is_empty());
}

#[test]
fn a_bracketed_payment_reads_its_two_captures_and_finds_the_basis_moved() {
    let tmp = tempfile::tempdir().unwrap();
    let store = with_prior(tmp.path());
    // The newest capture before the payment and the newest after it are
    // compared; an older one and the payment day's own are not.
    held(&store, "2026-02-01", "100.50");
    held(&store, "2026-03-01", "100.00");
    held(&store, "2026-06-01", "100.25");
    held(&store, "2026-09-01", "99.67");
    let out = return_of_capital_checks(&store, 2026, &[payment()]);
    assert!(out.unread.is_empty(), "{:?}", out.unread);
    let c = &out.checks[0];
    assert_eq!(c.before.as_deref(), Some("2026-03-01"));
    assert_eq!(c.after.as_deref(), Some("2026-09-01"));
    assert_eq!(
        c.outcome,
        Outcome::Moved {
            drop: Amount::parse("3.30").unwrap()
        }
    );
}

#[test]
fn an_unmoved_basis_is_named() {
    let tmp = tempfile::tempdir().unwrap();
    let store = with_prior(tmp.path());
    held(&store, "2026-03-01", "100.00");
    held(&store, "2026-09-01", "100.00");
    let out = return_of_capital_checks(&store, 2026, &[payment()]);
    assert!(matches!(out.checks[0].outcome, Outcome::NotMoved { .. }));
}

/// The floor is the prior year's start only where that year's captures
/// were read after its end and show no return of capital on the symbol;
/// otherwise a "before" capture through February 15 is outside.
#[test]
fn the_prior_year_bounds_the_before_capture() {
    let check = |prior: Option<(&str, &str)>| {
        let tmp = tempfile::tempdir().unwrap();
        let store = store_at(tmp.path());
        if let Some((as_of, kind)) = prior {
            income(
                &store,
                2025,
                as_of,
                &[(kind, "2025-06-01", "SAMPA", "2.00")],
            );
        }
        held(&store, "2026-02-01", "100.00");
        held(&store, "2026-09-01", "99.67");
        return_of_capital_checks(&store, 2026, &[payment()]).checks[0]
            .outcome
            .status()
    };
    assert_eq!(check(Some(("2026-01-10", "DIV"))), "moved");
    // No prior-year capture: whether 2025 paid one is unseen.
    assert_eq!(check(None), "unchecked");
    // A 2025 return of capital may still be pending in February.
    assert_eq!(check(Some(("2026-01-10", "DIVROC"))), "unchecked");
    // Taken mid-2025, the capture could not see a December payment.
    assert_eq!(check(Some(("2025-07-01", "DIV"))), "unchecked");
    assert_eq!(check(Some(("2025-12-31T23:00:00Z", "DIV"))), "unchecked");
    // Taken after the year end, but its feed warned it may be short.
    let tmp = tempfile::tempdir().unwrap();
    let store = with_prior(tmp.path());
    let rel = crate::income::rel(2025, "alp");
    let mut warned: Value =
        serde_json::from_str(&std::fs::read_to_string(tmp.path().join(&rel)).unwrap()).unwrap();
    warned["sources"]["dividend-list/v1"]["warnings"] =
        json!([{ "code": "short-read", "message": "the walk stopped early" }]);
    crate::income::write(&store, &rel, &warned).unwrap();
    held(&store, "2026-02-01", "100.00");
    held(&store, "2026-09-01", "99.67");
    let out = return_of_capital_checks(&store, 2026, &[payment()]);
    assert_eq!(out.checks[0].outcome.status(), "unchecked");
}

/// The next year's first return of capital on the symbol closes the
/// window: a capture after it can already reflect it.
#[test]
fn a_next_year_payment_narrows_the_after_capture() {
    let check = |next: bool| {
        let tmp = tempfile::tempdir().unwrap();
        let store = with_prior(tmp.path());
        if next {
            income(
                &store,
                2027,
                "2027-03-01",
                &[("DIVROC", "2027-01-20", "SAMPA", "3.30")],
            );
        }
        held(&store, "2026-03-01", "100.00");
        held(&store, "2027-02-01", "99.67");
        return_of_capital_checks(&store, 2026, &[payment()]).checks[0]
            .outcome
            .status()
    };
    assert_eq!(check(false), "moved");
    assert_eq!(check(true), "unchecked");
}

/// A torn neighbouring capture is named under `neighbour_income`, and its
/// provider counts as unseen in that year.
#[test]
fn a_torn_neighbouring_capture_is_named() {
    let tmp = tempfile::tempdir().unwrap();
    let store = store_at(tmp.path());
    let path = tmp.path().join(crate::income::rel(2025, "alp"));
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(&path, "{ torn").unwrap();
    held(&store, "2026-02-01", "100.00");
    held(&store, "2026-09-01", "99.67");
    let out = return_of_capital_checks(&store, 2026, &[payment()]);
    assert_eq!(out.unread.len(), 1, "{:?}", out.unread);
    assert_eq!(out.unread[0].code, UnreadCode::NeighbourIncome);
    assert_eq!(
        out.unread[0].path.as_deref(),
        Some(crate::income::rel(2025, "alp").as_str())
    );
    assert_eq!(out.checks[0].outcome.status(), "unchecked");
}

/// A data root whose positions store does not answer.
struct NoPositions(Backend);

impl crate::drive::DataRoot for NoPositions {
    fn read(&self, rel: &str) -> Result<Option<String>, CliError> {
        self.0.read_file(rel)
    }

    fn list(&self, rel: &str) -> Result<Vec<crate::drive::FileEntry>, CliError> {
        if rel == DIR {
            return Err(CliError::Other("the listing timed out".into()));
        }
        self.0.list_entries(rel)
    }

    fn display_path(&self, rel: &str) -> String {
        self.0.display_path(rel)
    }
}

/// A positions store that does not list leaves each payment unchecked and
/// is named once.
#[test]
fn a_positions_store_that_does_not_read_is_named() {
    let tmp = tempfile::tempdir().unwrap();
    with_prior(tmp.path());
    let store = Store::new(Backend::new(NoPositions(Backend::Mount(
        tmp.path().to_path_buf(),
    ))));
    let out = return_of_capital_checks(&store, 2026, &[payment()]);
    assert_eq!(out.checks.len(), 1);
    assert_eq!(out.checks[0].outcome.status(), "unchecked");
    assert_eq!(out.unread.len(), 1, "{:?}", out.unread);
    assert_eq!(out.unread[0].code, UnreadCode::PositionsStore);
    assert!(out.unread[0].error.contains("timed out"));
}
