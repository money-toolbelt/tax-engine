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

/// A provider's latest positions capture of another login is left out and
/// noted, as every other positions read does, not listed for `tax doctor`.
#[test]
fn another_logins_positions_capture_is_left_out_and_noted() {
    let tmp = tempfile::tempdir().unwrap();
    let store = crate::store::Store::new(crate::drive::Backend::Mount(tmp.path().to_path_buf()));
    let entity = json!({ "id": "e0", "name": "Sample", "kind": "brokerage",
                         "source_cli": "vgd", "source_profile": "home" });
    store
        .save_entities(vec![serde_json::from_value(entity).unwrap()])
        .unwrap();
    let mut capture = crate::positions::assemble(
        "vgd",
        "2026-09-01",
        crate::positions::PositionKind::Asset,
        &[(
            "position-list/v1",
            json!({ "items": [], "warnings": [{ "code": "short-read" }] }),
        )],
    );
    capture["profile"] = json!("gone");
    crate::positions::write(
        &store,
        &crate::positions::rel("2026-09-01", "vgd"),
        &capture,
    )
    .unwrap();
    let out = stored(&store).unwrap();
    assert_eq!(out.positions, 0);
    assert!(out.warned.is_empty() && out.unreadable.is_empty());
    let notes = store.take_notes();
    assert_eq!(notes.len(), 1, "{notes:?}");
    assert!(
        notes[0].starts_with("positions/2026-09-01/vgd.json"),
        "{}",
        notes[0]
    );
}
