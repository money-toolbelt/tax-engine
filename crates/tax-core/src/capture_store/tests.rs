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
                && n.contains("newer snapshot of `vgd` is of `work`")
                && n.contains("Keep the file")
                && n.contains("tax entities update")
                && !n.contains("a pull of")),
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
    gone["year"] = json!(2026);
    gone["provider"] = json!("vgd");
    gone["sources"] = json!({ "brokerage-transaction-list/v1": {} });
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
            "trades/2026/vgd.json",
            Some(
                json!({ "schema": schema, "year": 2026, "provider": "vgd",
                        "sources": { "brokerage-transaction-list/v1": {} } })
                .to_string(),
            ),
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

/// A household whose `vgd` login was replaced: `old` (closed) had profile
/// `home`, and `new` (open) is read now as `home2`.
fn replaced() -> (tempfile::TempDir, Store, Vec<Entity>) {
    let (tmp, store) = household(&[]);
    let entities: Vec<Entity> = [("old", "closed", "home"), ("new", "active", "home2")]
        .into_iter()
        .map(|(id, status, p)| {
            serde_json::from_value(json!({ "id": id, "name": id, "kind": "brokerage",
                "status": status, "source_cli": "vgd", "source_profile": p }))
            .unwrap()
        })
        .collect();
    store.save_entities(entities.clone()).unwrap();
    (tmp, store, entities)
}

fn put(store: &Store, rel: &str, profile: &str, year: &str) {
    let mut c = capture(Some(profile), &format!("{year}-06-01"));
    c["schema"] = json!("tax-trades/v1");
    write(store, rel, &c, "capture").unwrap();
}

/// The files a replaced login can leave figures out of: this year's and last
/// year's always; an earlier one only once the open login is known to have been
/// there by then. With no login replaced, nothing.
#[test]
fn the_files_of_a_replaced_login_by_year() {
    let (_tmp, store, entities) = replaced();
    put(&store, "trades/2026/vgd.json", "home", "2026");
    put(&store, "income/2025/vgd.json", "home", "2025");
    put(&store, "trades/2023/vgd.json", "home", "2023");
    let rels = |found: Vec<Missing>| -> Vec<String> { found.into_iter().map(|m| m.rel).collect() };
    let all = missing(&store, &entities, None, "2026-09-01").unwrap();
    assert!(all.iter().all(|m| m.id == "old" && m.now == "home2"));
    assert_eq!(rels(all), ["trades/2026/vgd.json", "income/2025/vgd.json"]);
    // One year asked for.
    assert_eq!(
        rels(missing(&store, &entities, Some(2023), "2026-09-01").unwrap()),
        Vec::<String>::new()
    );
    // A positions snapshot shows the open login there in 2023: that year's file
    // can leave its figures out too.
    put(&store, "positions/2023-05-01/vgd.json", "home2", "2023");
    let all = rels(missing(&store, &entities, None, "2026-09-01").unwrap());
    assert!(all.contains(&"trades/2023/vgd.json".to_string()), "{all:?}");
    // A waiting check shows it no earlier than its year.
    let (_tmp2, store2, _) = replaced();
    put(&store2, "trades/2023/vgd.json", "home", "2023");
    let w = json!({ "schema": crate::paystubs::WAITING_SCHEMA, "provider": "vgd",
        "profile": "home2", "year": 2024, "stubs": [{ "pay_date": "2024-01-15" }] });
    store2
        .backend()
        .write_file(
            &crate::paystubs::waiting_rel(2024, "vgd", "home2"),
            &w.to_string(),
        )
        .unwrap();
    assert!(missing(&store2, &entities, None, "2026-09-01")
        .unwrap()
        .is_empty());
    // A waiting file of 2023 that does not parse still shows the open login
    // there that year.
    store2
        .backend()
        .write_file(&crate::paystubs::waiting_rel(2023, "vgd", "home2"), "{")
        .unwrap();
    let all = rels(missing(&store2, &entities, None, "2026-09-01").unwrap());
    assert_eq!(all, ["trades/2023/vgd.json"]);
    // No login replaced: the closed entity's profile is the one read now.
    let (_tmp3, store3) = household(&["home"]);
    put(&store3, "trades/2026/vgd.json", "home", "2026");
    let one = store3.load_entities().unwrap();
    assert!(missing(&store3, &one, None, "2026-09-01")
        .unwrap()
        .is_empty());
}

/// The estimate's warning names each file, whose it is and whose it is not;
/// with none, there is no warning.
#[test]
fn the_estimate_warning_names_each_file() {
    assert_eq!(missing_warning(2026, &[]), None);
    let m = Missing {
        rel: "trades/2026/vgd.json".into(),
        cli: "vgd".into(),
        recorded: "home".into(),
        id: "old".into(),
        now: "home2".into(),
    };
    let w = missing_warning(2026, &[m]).unwrap();
    assert_eq!(w["code"], "captures_of_a_closed_login");
    let message = w["message"].as_str().unwrap();
    assert!(message.starts_with("the figures of 2026 can be understated"));
    assert!(message.contains("trades/2026/vgd.json (of `old`, not of `home2`)"));
}
