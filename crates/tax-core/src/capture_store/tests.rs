use super::*;

fn household(profiles: &[&str]) -> (tempfile::TempDir, Store) {
    let tmp = tempfile::tempdir().unwrap();
    let store = Store::new(crate::drive::Backend::Mount(tmp.path().to_path_buf()));
    let entities = profiles
        .iter()
        .enumerate()
        .map(|(i, p)| {
            json!({ "id": format!("e{i}"), "name": "Sample", "kind": "brokerage",
                        "source_cli": "vgd", "source_profile": p })
        })
        .map(|e| serde_json::from_value(e).unwrap())
        .collect();
    store.save_entities(entities).unwrap();
    (tmp, store)
}

fn capture(profile: Option<&str>, as_of: &str) -> Value {
    let mut c = json!({ "schema": "x/v1", "provider": "vgd", "as_of": as_of });
    if let Some(p) = profile {
        c["profile"] = json!(p);
    }
    c
}

/// Of two logins' dated snapshots only the newest one's count, so neither
/// stands in for the other; one with no profile recorded still does.
#[test]
fn dated_snapshots_of_two_logins_are_not_mixed() {
    let (_tmp, store) = household(&["home", "work"]);
    let read = |caps: Vec<Value>| -> Vec<bool> {
        let caps = caps
            .into_iter()
            .map(|c| ("positions/d/vgd.json".to_string(), Some(c)))
            .collect();
        let kept = one_login(&store, caps).unwrap();
        kept.iter().map(Option::is_some).collect()
    };
    let all = vec![
        capture(None, "2026-01-01"),
        capture(Some("home"), "2026-06-01"),
        capture(Some("work"), "2026-12-01"),
        capture(Some("gone"), "2026-12-02"),
    ];
    assert_eq!(read(all), [true, false, true, false]);
}

/// A snapshot left out reads as no snapshot, so why it was left out
/// reaches the caller through the store's notes: the other login's, and
/// the older of two logins' dated snapshots.
#[test]
fn each_left_out_snapshot_is_noted() {
    let (_tmp, store) = household(&["home", "work"]);
    assert!(store.take_notes().is_empty());
    let caps = vec![
        (
            "positions/2026-06-01/vgd.json".to_string(),
            Some(capture(Some("home"), "2026-06-01")),
        ),
        (
            "positions/2026-12-01/vgd.json".to_string(),
            Some(capture(Some("work"), "2026-12-01")),
        ),
        (
            "positions/2026-12-02/vgd.json".to_string(),
            Some(capture(Some("gone"), "2026-12-02")),
        ),
    ];
    one_login(&store, caps.clone()).unwrap();
    let notes = store.take_notes();
    assert_eq!(notes.len(), 2, "{notes:?}");
    assert!(
        notes
            .iter()
            .any(|n| n.starts_with("positions/2026-12-02/vgd.json") && n.contains("`gone`")),
        "{notes:?}"
    );
    assert!(
        notes
            .iter()
            .any(|n| n.starts_with("positions/2026-06-01/vgd.json")
                && n.contains("newer snapshot of `vgd` is of `work`")),
        "{notes:?}"
    );
    // Taken, they are gone; read twice, each is there once.
    assert!(store.take_notes().is_empty());
    one_login(&store, caps.clone()).unwrap();
    one_login(&store, caps).unwrap();
    assert_eq!(store.take_notes(), notes);
}

/// A year directory's capture of another login (trades, income, rental,
/// paystubs) is an [`CaptureFile::OtherLogin`], and why is noted too.
#[test]
fn a_year_directory_capture_of_another_login_is_noted() {
    let (_tmp, store) = household(&["home"]);
    let mut gone = capture(Some("gone"), "2026-12-01");
    gone["schema"] = json!("tax-trades/v1");
    write(&store, "trades/2026/vgd.json", &gone, "capture").unwrap();
    let read = read_dir(&store, "trades/2026", "tax-trades/v1").unwrap();
    let [CaptureFile::OtherLogin { provider, why, .. }] = read.as_slice() else {
        panic!("one capture of another login");
    };
    assert_eq!(provider, "vgd");
    assert_eq!(store.take_notes(), std::slice::from_ref(why));
    assert!(why.starts_with("trades/2026/vgd.json"), "{why}");
}

/// Another version of the reader's own schema is torn (named, so the
/// reader refuses around it); an unrelated schema is not ours and is
/// skipped.
#[test]
fn another_version_of_the_schema_is_torn() {
    let read = |schema: &str| {
        capture_file(
            "vgd.json",
            Some(json!({ "schema": schema, "provider": "vgd" }).to_string()),
            "tax-trades/v1",
        )
    };
    assert!(matches!(
        read("tax-trades/v1"),
        Some(CaptureFile::Snapshot(_))
    ));
    assert!(matches!(
        read("tax-trades/v2"),
        Some(CaptureFile::Torn { provider }) if provider == "vgd"
    ));
    assert!(read("tax-income/v1").is_none());
    assert!(read("tax-trades").is_none());
    assert!(same_family("a/b/v3", "a/b/v1"));
    assert!(!same_family("a/c/v1", "a/b/v1"));
}

#[test]
fn stored_for_and_as_of_read_the_envelope_keys() {
    let stored = vec![
        json!({ "provider": "a", "as_of": "2026-01-02" }),
        json!({ "provider": "b" }),
    ];
    assert_eq!(as_of(stored_for(&stored, "a").unwrap()), Some("2026-01-02"));
    assert_eq!(as_of(stored_for(&stored, "b").unwrap()), None);
    assert!(stored_for(&stored, "c").is_none());
}
