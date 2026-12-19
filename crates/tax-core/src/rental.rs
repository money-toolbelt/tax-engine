//! The **rental-worksheet capture**: each rental provider's feeds for the tax
//! year, stored VERBATIM (`tax-rental/v1`) under `rental/<year>/<provider>.json`.
//!
//! The predecessor's Schedule E fill (`commands::schedule_e_fill` in tax-cli,
//! not ported yet) assembles ONE worksheet
//! from TWO providers at once — the property manager's owner ledger and the
//! mortgage servicer's loan ledger — complete-or-refuse. Before this store
//! existed the fill re-read both every pull, so a targeted refresh of one
//! side (`tax pull --provider rpmfl`) had nothing to pair it with. Now a
//! provider's answered feeds persist here, and a filtered pull completes the
//! pair from the other side's stored capture. Same discipline as the sibling
//! stores (`positions.rs`, `trades.rs`, `income.rs`): verbatim DTOs under
//! their schema keys, all-or-nothing per provider, self-describing envelope
//! — the read/write boilerplate is the shared `capture_store` mechanism.

use crate::error::CliError;
use serde_json::Value;
#[cfg(test)]
use serde_json::{json, Map};

use crate::capture_store;
pub use crate::capture_store::{as_of, stored_for};
use crate::store::Store;

/// The store directory (`rental/<year>/<provider>.json`).
pub const DIR: &str = "rental";
/// The envelope schema.
pub const RENTAL_SCHEMA: &str = "tax-rental/v1";

pub fn rel(year: u16, provider: &str) -> String {
    format!("{DIR}/{year}/{provider}.json")
}

/// Tests only: put a capture in the data root, returning its display path.
/// Writing captures is the collector's.
#[cfg(test)]
pub fn write(store: &Store, rel: &str, capture: &Value) -> Result<String, CliError> {
    crate::capture_store::write(store, rel, capture, "rental capture")
}

/// The folder of a year's captures.
pub fn year_dir(year: u16) -> String {
    format!("{DIR}/{year}")
}

/// The envelope: every feed's DTO verbatim under its schema key.
///
/// The collector's write side, kept here for the tests that build captures.
#[cfg(test)]
pub fn assemble(provider: &str, year: u16, as_of: &str, sources: &[(&str, Value)]) -> Value {
    let mut map = Map::new();
    for (schema, dto) in sources {
        map.insert((*schema).to_string(), dto.clone());
    }
    json!({
        "schema": RENTAL_SCHEMA,
        "provider": provider,
        "year": year,
        "as_of": as_of,
        "sources": Value::Object(map),
    })
}

/// Read the year's stored rental captures (correctly-tagged envelopes only).
/// A torn file is dropped here rather than refused around: the fill treats
/// a missing stored side as "nothing to pair with" and says so — it never
/// derives around it, so there is no understated aggregate to guard. Each
/// torn file is named in the store's notes ([`Store::take_notes`]), since it
/// may be a ledger a newer collector wrote under another schema version.
pub fn read_captures(store: &Store, year: u16) -> Result<Vec<Value>, CliError> {
    let (read, torn) = capture_store::read_year_split(store, DIR, year, RENTAL_SCHEMA)?;
    // Another login's capture is noted where it was read
    // (`capture_store::settle`), with its own reason.
    for t in torn.iter().filter(|t| t.other_login.is_none()) {
        store.note(format!(
            "{DIR}/{year}/{}.json could not be read (it does not parse, or it is under another \
             version of {RENTAL_SCHEMA}); the rental fill reads that ledger as absent",
            t.provider
        ));
    }
    Ok(read)
}

/// One feed's DTO out of a stored capture, by the schema it was stored under.
pub fn source<'a>(snapshot: &'a Value, schema: &str) -> Option<&'a Value> {
    snapshot.get("sources").and_then(|s| s.get(schema))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_assembled_capture_round_trips_its_feeds_by_schema() {
        let snap = assemble(
            "rpmfl",
            2026,
            "2026-09-20",
            &[
                (
                    "transaction-list/v1",
                    json!({ "schema": "transaction-list/v1" }),
                ),
                ("owner-summary/v1", json!({ "schema": "owner-summary/v1" })),
            ],
        );
        assert_eq!(snap["schema"], RENTAL_SCHEMA);
        assert_eq!(as_of(&snap), Some("2026-09-20"));
        assert_eq!(
            source(&snap, "owner-summary/v1").unwrap()["schema"],
            "owner-summary/v1"
        );
        assert!(source(&snap, "loan-summary/v1").is_none());
        let stored = vec![snap];
        assert!(stored_for(&stored, "rpmfl").is_some());
        assert!(stored_for(&stored, "pmac").is_none());
    }

    /// The year's ledgers: a sound one is read; a torn one and another login's
    /// are left out, and each is named once in the store's notes.
    #[test]
    fn a_torn_or_other_login_ledger_is_left_out_and_named() {
        let tmp = tempfile::tempdir().unwrap();
        let store = Store::new(crate::drive::Backend::Mount(tmp.path().to_path_buf()));
        let entity = |cli: &str| {
            serde_json::from_value(json!({ "id": cli, "name": cli, "kind": "property",
                "source_cli": cli, "source_profile": "home" }))
            .unwrap()
        };
        store
            .save_entities(vec![entity("rpmfl"), entity("pmac")])
            .unwrap();
        let ledger = |cli: &str| assemble(cli, 2026, "2026-09-20", &[]);
        write(&store, &rel(2026, "rpmfl"), &ledger("rpmfl")).unwrap();
        let mut newer = ledger("pmac");
        newer["schema"] = json!("tax-rental/v2");
        write(&store, &rel(2026, "pmac"), &newer).unwrap();
        let mut other = ledger("rpmfl");
        other["provider"] = json!("rpmfl");
        other["profile"] = json!("gone");
        write(&store, "rental/2026/rpmfl-other.json", &other).unwrap();

        let read = read_captures(&store, 2026).unwrap();
        assert_eq!(read.len(), 1);
        assert_eq!(read[0]["provider"], "rpmfl");
        assert!(read[0].get("profile").is_none());
        let notes = store.take_notes();
        assert_eq!(notes.len(), 2, "{notes:?}");
        assert!(notes.iter().any(|n| n.starts_with("rental/2026/pmac.json")));
        assert!(notes.iter().any(|n| n.contains("`gone`")));
    }
}
