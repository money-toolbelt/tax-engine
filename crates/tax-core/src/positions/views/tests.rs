//! The display rows a snapshot projects to.

use super::super::tests::fid_snap;
use super::*;

#[test]
fn a_paid_off_rated_loan_does_not_make_the_blend_partial() {
    let sources = json!({
        "loan-list/v1": { "items": [
            { "id": "AA", "interest_rate": "4.000%",
              "principal_balance": { "amount": "1000.00", "currency": "USD" } },
            { "id": "AB", "interest_rate": "6.000%",
              "principal_balance": { "amount": "0.00", "currency": "USD" } }
        ]}
    });
    let v = debt_view(Some(&sources));
    assert_eq!(v["interest_rate"], "4%");
    assert!(v.get("interest_rate_partial").is_none(), "{v}");
    // A rated loan with no balance at all still marks it partial.
    let missing = json!({
        "loan-list/v1": { "items": [
            { "id": "AA", "interest_rate": "4.000%",
              "principal_balance": { "amount": "1000.00", "currency": "USD" } },
            { "id": "AB", "interest_rate": "6.000%" }
        ]}
    });
    assert_eq!(debt_view(Some(&missing))["interest_rate_partial"], true);
}

#[test]
fn an_offline_providers_row_is_dated_by_its_figures() {
    // fid's feeds serve an import of 2026-09-18; the pull ran on 2026-09-20.
    let row = provider_view(&fid_snap()).unwrap();
    assert_eq!(row["as_of"], "2026-09-18");
    assert_eq!(row["captured_on"], "2026-09-20");
}
