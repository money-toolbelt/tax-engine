use super::*;
use crate::drive::{Backend, MemoryRoot};

/// A `not_ported` rental projection is a warning; any other status is not.
#[test]
fn a_not_ported_projection_is_a_warning() {
    let report = json!({ "status": "not_ported", "notes": ["the ledgers are stored"] });
    assert_eq!(
        not_ported_warning(&report),
        Some(json!({
            "code": "rental_projection_not_ported",
            "message": "the ledgers are stored",
        }))
    );
    assert_eq!(not_ported_warning(&json!({ "status": "projected" })), None);
}

/// A note the readers recorded reaches the estimate's warnings once, and
/// one another warning already carries is not repeated.
#[test]
fn a_left_out_capture_is_a_warning() {
    let store = Store::new(Backend::new(MemoryRoot::new(Vec::new())));
    let mut warnings = Vec::new();
    left_out_warnings(&store, &mut warnings);
    assert!(warnings.is_empty());

    store.note("positions/2026-06-01/vgd.json is of another login".to_string());
    store.note("trades/2026/vgd.json is of another login".to_string());
    let mut warnings = vec![json!({
        "code": "realized_unreadable",
        "message": "left out: vgd (trades/2026/vgd.json is of another login)",
    })];
    left_out_warnings(&store, &mut warnings);
    assert_eq!(warnings.len(), 2, "{warnings:?}");
    assert!(store.take_notes().is_empty(), "taken once");
    assert_eq!(warnings[1]["code"], "capture_left_out");
    assert_eq!(
        warnings[1]["message"],
        "positions/2026-06-01/vgd.json is of another login"
    );
}

/// An owner's figure is a recorded source, or a value at the top level or
/// in either spouse block that no pull stamp claims.
#[test]
fn a_figure_is_owned_unless_a_pull_stamps_it() {
    const F: &str = "private_activity_bond_interest";
    let cases = [
        (json!({}), false),
        (json!({ F: "10.00" }), true),
        (json!({ F: "10.00", "pulled": { F: {} } }), false),
        (json!({ "sources": { F: {} } }), true),
        (
            json!({ "filing_split": { "spouse_a": { F: "10.00" } } }),
            true,
        ),
        (
            json!({ "filing_split": { "spouse_b": { F: "10.00" } } }),
            true,
        ),
        (
            json!({ "filing_split": { "spouse_b": { F: "10.00" } },
                    "pulled": { "filing_split.spouse_b.private_activity_bond_interest": {} } }),
            false,
        ),
        (
            json!({ "filing_split": { "taxpayer": { F: "10.00" } } }),
            false,
        ),
    ];
    for (raw, owned) in cases {
        assert_eq!(figure_owned(&raw, F), owned, "{raw}");
    }
}
