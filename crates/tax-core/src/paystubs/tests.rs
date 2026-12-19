use super::*;

fn employer(id: &str, status: &str, profile: &str, former: &[&str]) -> Entity {
    serde_json::from_value(json!({
        "id": id, "name": id, "kind": "employer", "status": status, "source_cli": "insp",
        "source_profile": profile, "former_source_profiles": former,
    }))
    .unwrap()
}

/// Every row of the advice: whose login the waiting file is, the year's history,
/// and whether the provider can still serve a check of that year.
#[test]
fn the_advice_on_waiting_checks_row_by_row() {
    // `job` is read now; `old-job` is closed, with a login of its own.
    let entities = [
        employer("job", "active", "work", &["work0"]),
        employer("old-job", "closed", "old", &["old0"]),
    ];
    let held = |profile: Option<&str>| {
        let mut h = recorded("", &[check("2026-01-15", "100.00")]);
        match profile {
            Some(p) => h["profile"] = json!(p),
            None => drop(h.as_object_mut().unwrap().remove("profile")),
        }
        History::Held(h)
    };
    // What `read_to_merge` answers for a name no entity has.
    let other = |p: &str| History::OtherLogin {
        recorded: p.into(),
        why: String::new(),
    };
    let job = "`tax entities update job --source-profile work --same-login`";
    let job_old = "`tax entities update job --source-profile work --same-login=work0`";
    let job_gone = "`tax entities update job --source-profile work --same-login=gone`";
    let job_lost = "`tax entities update job --source-profile work --same-login=lost`";
    let old = "`tax entities update old-job --source-profile old --same-login`";
    let old_gone = "`tax entities update old-job --source-profile old --same-login=gone`";
    let (next, none) = ("the next pull that reads a 2026 check merges them", "");
    let (late, theirs) = (
        "may no longer serve a 2026 check",
        "the login of `old-job`; it stays",
    );
    let stays = "they stay where they are";
    let unread = "`old-job`'s login, which no pull reads any more";
    let lost = "no entity names profile `lost` now, so no pull reads it";
    // (waiting, history, [says, command] while the year runs, the same after it).
    // An empty command: none is given.
    type Row<'a> = (&'a str, History, [&'a str; 2], [&'a str; 2]);
    let rows: Vec<Row> = vec![
        // The login pulls read now.
        ("work", History::Nothing, [next, job], [late, job]),
        (
            "work",
            held(None),
            ["do not prove", job],
            ["do not prove", job],
        ),
        ("work", held(Some("work")), [next, job], [late, job]),
        ("work", held(Some("work0")), [next, job], [late, job]),
        ("work", held(Some("old")), [theirs, none], [theirs, none]),
        ("work", other("old"), [theirs, none], [theirs, none]),
        (
            "work",
            other("gone"),
            ["`gone`", job_gone],
            ["`gone`", job_gone],
        ),
        // A former name of it.
        ("work0", History::Nothing, [next, job_old], [late, job_old]),
        (
            "work0",
            held(None),
            ["do not prove", job_old],
            ["do not prove", job_old],
        ),
        (
            "work0",
            held(Some("work")),
            [next, job_old],
            [late, job_old],
        ),
        ("work0", held(Some("old")), [theirs, none], [theirs, none]),
        (
            "work0",
            other("gone"),
            ["`gone`", job_gone],
            ["`gone`", job_gone],
        ),
        // A closed entity's.
        ("old", History::Nothing, [stays, none], [unread, old]),
        ("old", held(None), [unread, old], [unread, old]),
        ("old", held(Some("old0")), [unread, old], [unread, old]),
        ("old", held(Some("work")), [stays, none], [stays, none]),
        ("old", other("work0"), [stays, none], [stays, none]),
        ("old", other("gone"), [unread, old_gone], [unread, old_gone]),
        // A name no entity has.
        ("lost", History::Nothing, [lost, job_lost], [lost, job_lost]),
        ("lost", held(None), [lost, job_lost], [lost, job_lost]),
        (
            "lost",
            held(Some("work")),
            ["insp.json stays", job_lost],
            [lost, job_lost],
        ),
        ("lost", other("lost"), [lost, job_lost], [lost, job_lost]),
        ("lost", held(Some("old")), [stays, none], [stays, none]),
        ("lost", other("gone"), [stays, none], [stays, none]),
    ];
    for (waiting, stored, running, over) in &rows {
        for (today, [says, command]) in [
            ("2026-09-15", running),
            // The last check of the year is the newest until the first payday.
            ("2027-01-05", running),
            ("2027-02-01", over),
        ] {
            let said = why_it_waits(&entities, "insp", waiting, stored, 2026, today);
            let what = format!("{waiting}, {stored:?}, in {today}: {said}");
            assert!(said.contains(says), "{what}");
            match command.is_empty() {
                true => assert!(!said.contains("tax entities update"), "{what}"),
                false => assert!(said.contains(command), "{what}"),
            }
            assert!(!said.to_lowercase().contains("move"), "{what}");
            // Nothing promises a pull that cannot come.
            assert!(
                today < "2027-02" || !said.contains("the next pull"),
                "{what}"
            );
            assert!(!said.contains("--source-profile lost"), "{what}");
        }
    }
    // A file that does not read comes first, for every login.
    for waiting in ["work", "work0", "old", "lost"] {
        for today in ["2026-09-15", "2027-02-01"] {
            let said = why_it_waits(&entities, "insp", waiting, &History::Torn, 2026, today);
            assert!(
                said.contains("Repair it")
                    && !said.to_lowercase().contains("move")
                    && !said.contains("tax entities update"),
                "{said}"
            );
        }
    }
    // The name nobody has, with only a closed entity on the CLI.
    let said = why_it_waits(
        &entities[1..],
        "insp",
        "lost",
        &History::Nothing,
        2026,
        "2026-09-15",
    );
    assert!(said.contains(stays) && !said.contains("update"), "{said}");
    // Two open logins: which one is read is settled first. None: nothing to join.
    let doubt = [
        entities[0].clone(),
        employer("second", "active", "other", &[]),
    ];
    let said = why_it_waits(
        &doubt,
        "insp",
        "work",
        &History::Nothing,
        2026,
        "2026-09-15",
    );
    assert!(
        said.contains("in doubt") && !said.contains("update"),
        "{said}"
    );
    let said = why_it_waits(&[], "insp", "work", &History::Nothing, 2026, "2026-09-15");
    assert!(said.contains(stays) && !said.contains("update"), "{said}");
}

fn check(date: &str, ytd: &str) -> Value {
    json!({ "pay_date": date, "gross_pay": { "amount": "100.00" },
                "ytd": { "gross_pay": { "amount": ytd } } })
}

fn recorded(profile: &str, checks: &[Value]) -> Value {
    json!({ "schema": PAYSTUBS_SCHEMA, "provider": "insp", "year": 2026,
                "as_of": "2026-01-01", "stubs": checks, "profile": profile })
}

/// The check just read is the newer word on its date, and what waits is merged
/// beside it, also from under a former name.
#[test]
fn a_waiting_copy_never_replaces_the_check_just_read() {
    let names = ["work".to_string(), "old".to_string()];
    let stored = History::Held(recorded("old", &[check("2026-01-15", "100.00")]));
    let waiting = vec![(
        "old".to_string(),
        recorded(
            "old",
            &[check("2026-01-29", "1.00"), check("2026-02-12", "300.00")],
        ),
    )];
    let fresh = check("2026-01-29", "200.00");
    let done = fold(
        &stored,
        &waiting,
        "insp",
        &names,
        2026,
        "2026-03-01",
        &fresh,
    );
    let history = done.history.unwrap();
    assert!(done.merged_waiting && !done.waits && !done.continued);
    assert_eq!(history["profile"], "work");
    assert_eq!(history["stubs"][1], fresh);
    assert_eq!(history["stubs"].as_array().unwrap().len(), 3);
}

/// Every waiting check is held already: nothing to write but the empty files.
#[test]
fn waiting_checks_that_are_held_already_are_merged() {
    let names = ["work".to_string()];
    let checks = [check("2026-01-15", "100.00"), check("2026-01-29", "200.00")];
    let stored = History::Held(recorded("work", &checks));
    let waiting = vec![("work".to_string(), recorded("work", &checks))];
    let done = fold(
        &stored,
        &waiting,
        "insp",
        &names,
        2026,
        "2026-03-01",
        &checks[1],
    );
    assert!(done.merged_waiting && !done.waits);
    assert_eq!((done.history, done.waiting), (None, None));
}

fn stub(date: &str, ytd: &str) -> Value {
    json!({
        "schema": "paycheck/v1",
        "pay_date": date,
        "ytd": { "gross_pay": { "amount": ytd, "currency": "USD" } },
    })
}

#[test]
fn merge_adds_new_pay_dates_in_order_and_replaces_a_reread() {
    let first = merge(
        None,
        "insp",
        2026,
        "2026-03-01",
        &stub("2026-02-27", "100.00"),
    )
    .unwrap();
    assert_eq!(first["schema"], PAYSTUBS_SCHEMA);
    let second = merge(
        Some(&first),
        "insp",
        2026,
        "2026-02-01",
        &stub("2026-01-30", "50.00"),
    )
    .unwrap();
    let dates: Vec<&str> = stubs(&second)
        .iter()
        .map(|s| s["pay_date"].as_str().unwrap())
        .collect();
    assert_eq!(dates, ["2026-01-30", "2026-02-27"]);
    // The same stub again changes nothing.
    assert!(merge(
        Some(&second),
        "insp",
        2026,
        "2026-03-02",
        &stub("2026-02-27", "100.00")
    )
    .is_none());
    // A corrected re-read of a held pay date replaces it.
    let fixed = merge(
        Some(&second),
        "insp",
        2026,
        "2026-03-02",
        &stub("2026-02-27", "101.00"),
    )
    .unwrap();
    assert_eq!(stubs(&fixed).len(), 2);
    assert_eq!(stubs(&fixed)[1]["ytd"]["gross_pay"]["amount"], "101.00");
}

#[test]
fn merge_ignores_a_stub_from_another_year_or_without_a_date() {
    assert!(merge(
        None,
        "insp",
        2026,
        "2026-01-05",
        &stub("2025-12-31", "9.00")
    )
    .is_none());
    assert!(merge(
        None,
        "insp",
        2026,
        "2026-01-05",
        &json!({ "schema": "paycheck/v1" })
    )
    .is_none());
    assert!(merge(
        None,
        "insp",
        2026,
        "2026-01-05",
        &stub("2026-02-30", "9.00")
    )
    .is_none());
}

/// A stub with its own gross: `check` with the gross given.
fn paid(date: &str, gross: &str, ytd: &str) -> Value {
    json!({ "pay_date": date, "gross_pay": { "amount": gross },
            "ytd": { "gross_pay": { "amount": ytd } } })
}

/// A history from before the registry named a profile.
fn unrecorded(checks: &[Value]) -> History {
    let mut h = recorded("", checks);
    h.as_object_mut().unwrap().remove("profile");
    History::Held(h)
}

/// A history with no profile recorded is continued only when the figures prove
/// one login: the same check with equal figures, or a later check whose
/// year-to-date gross is the newest held one's plus its own gross, to the cent.
/// Anything else waits, and the history is not written.
#[test]
fn an_unrecorded_history_takes_only_a_check_its_figures_prove() {
    let names = ["work".to_string()];
    let stored = unrecorded(&[
        paid("2026-01-15", "100.00", "100.00"),
        paid("2026-01-29", "100.00", "200.00"),
    ]);
    let fold_one = |stub: &Value| fold(&stored, &[], "insp", &names, 2026, "2026-03-01", stub);
    // The same check, equal figures: continued under the profile, nothing new.
    let same = fold_one(&paid("2026-01-29", "100.00", "200.00"));
    assert!(same.continued && !same.waits, "{same:?}");
    assert_eq!(same.history.as_ref().unwrap()["profile"], "work");
    assert_eq!(stubs(same.history.as_ref().unwrap()).len(), 2);
    // A later check that adds up: continued with it.
    let next = fold_one(&paid("2026-02-12", "150.00", "350.00"));
    assert!(next.continued && !next.waits, "{next:?}");
    assert_eq!(stubs(next.history.as_ref().unwrap()).len(), 3);
    // Each of these waits, and the history is left as it is.
    for stub in [
        // The same date, other figures.
        paid("2026-01-29", "100.00", "200.01"),
        // A later check off by one cent.
        paid("2026-02-12", "150.00", "350.01"),
        // An earlier date than the newest held.
        paid("2026-01-20", "100.00", "200.00"),
        // No gross.
        json!({ "pay_date": "2026-02-12", "ytd": { "gross_pay": { "amount": "350.00" } } }),
    ] {
        let done = fold_one(&stub);
        assert!(done.waits && !done.continued, "{stub}: {done:?}");
        assert_eq!(done.history, None, "{stub}");
        let waiting = done.waiting.expect("the stub is kept");
        assert_eq!(waiting["schema"], WAITING_SCHEMA);
        assert_eq!(waiting["profile"], "work");
        assert_eq!(stubs(&waiting), [&stub]);
    }
}

/// A history that does not read takes no check and is never written over:
/// the stub waits beside it, with or without a profile named.
#[test]
fn a_torn_history_is_never_written_over() {
    let stub = paid("2026-02-12", "150.00", "350.00");
    let names = ["work".to_string()];
    let done = fold(
        &History::Torn,
        &[],
        "insp",
        &names,
        2026,
        "2026-03-01",
        &stub,
    );
    assert!(done.waits && done.history.is_none(), "{done:?}");
    assert!(done.waiting.is_some());
    assert!(!done.not_kept);
    // With no profile named there is no waiting file to keep it in, and the
    // fold says so.
    let done = fold(&History::Torn, &[], "insp", &[], 2026, "2026-03-01", &stub);
    assert!(done.waits && done.not_kept, "{done:?}");
    assert_eq!((done.history, done.waiting), (None, None));
    // So with another login's history.
    let other = History::OtherLogin {
        recorded: "old".into(),
        why: String::new(),
    };
    let done = fold(&other, &[], "insp", &[], 2026, "2026-03-01", &stub);
    assert!(done.waits && done.not_kept, "{done:?}");
}

/// Of two waiting copies of one pay date, the present name's is kept: it is the
/// newer read.
#[test]
fn the_present_names_waiting_copy_wins_over_a_former_names() {
    let names = ["work".to_string(), "old".to_string()];
    let stored = History::Held(recorded("work", &[check("2026-01-15", "100.00")]));
    let waiting = vec![
        (
            "work".to_string(),
            recorded("work", &[check("2026-01-29", "200.00")]),
        ),
        (
            "old".to_string(),
            recorded("old", &[check("2026-01-29", "199.00")]),
        ),
    ];
    let done = fold(
        &stored,
        &waiting,
        "insp",
        &names,
        2026,
        "2026-03-01",
        &check("2026-02-12", "300.00"),
    );
    let history = done.history.unwrap();
    assert_eq!(history["stubs"][1], check("2026-01-29", "200.00"));
}

fn store_with(entities: &[Entity]) -> (tempfile::TempDir, Store) {
    let tmp = tempfile::tempdir().unwrap();
    let store = Store::new(crate::drive::Backend::Mount(tmp.path().to_path_buf()));
    store.save_entities(entities.to_vec()).unwrap();
    (tmp, store)
}

fn put(store: &Store, rel: &str, text: &str) {
    store.backend().write_file(rel, text).unwrap();
}

fn waiting_file(profile: &str, checks: &[Value]) -> Value {
    let mut w = recorded(profile, checks);
    w["schema"] = json!(WAITING_SCHEMA);
    w
}

/// A waiting file that does not read, or is under another schema, is an error
/// for its own login's read, since its stubs may not be served again; the
/// listing names it and goes on.
#[test]
fn an_unreadable_waiting_file_fails_its_own_read_and_is_listed() {
    let (_tmp, store) = store_with(&[]);
    put(&store, &waiting_rel(2026, "insp", "work"), "{");
    put(
        &store,
        &waiting_rel(2026, "insp", "old"),
        &json!({ "schema": "tax-paystubs-waiting/v2", "stubs": [] }).to_string(),
    );
    put(
        &store,
        &waiting_rel(2026, "adp", "home"),
        &waiting_file("home", &[check("2026-01-15", "100.00")]).to_string(),
    );
    assert!(read_waiting(&store, 2026, "insp", "work").is_err());
    assert!(read_waiting(&store, 2026, "insp", "old").is_err());
    let all = all_waiting(&store).unwrap();
    assert_eq!(all.len(), 3);
    let bad: Vec<&str> = all
        .iter()
        .filter(|w| w.unreadable.is_some())
        .map(|w| w.profile.as_str())
        .collect();
    assert_eq!(bad.len(), 2, "{bad:?}");
    let good = all.iter().find(|w| w.provider == "adp").unwrap();
    assert_eq!((good.stubs, good.unreadable.as_deref()), (1, None));
}

/// The merge's read by name: no file is nothing, a history is held, and a
/// file under no schema or another one is torn, so it is not written over.
#[test]
fn the_merge_read_takes_a_foreign_file_as_torn() {
    let (_tmp, store) = store_with(&[]);
    assert_eq!(
        read_to_merge(&store, 2026, "insp").unwrap(),
        History::Nothing
    );
    put(
        &store,
        &rel(2026, "insp"),
        &json!({ "provider": "insp" }).to_string(),
    );
    assert_eq!(read_to_merge(&store, 2026, "insp").unwrap(), History::Torn);
    put(
        &store,
        &rel(2026, "insp"),
        &json!({ "schema": "tax-income/v1", "provider": "insp" }).to_string(),
    );
    assert_eq!(read_to_merge(&store, 2026, "insp").unwrap(), History::Torn);
    let held = recorded("work", &[check("2026-01-15", "100.00")]);
    put(&store, &rel(2026, "insp"), &held.to_string());
    assert_eq!(
        read_to_merge(&store, 2026, "insp").unwrap(),
        History::Held(held)
    );
}

/// `tax entities update --same-login`'s plan, year by year: a year whose checks
/// wait is joined; another login's history and a torn one with nothing to merge
/// are skipped; an unrecorded history is skipped unless claimed; a torn one with
/// checks waiting, or a claimed year with nothing, is an error before anything
/// is written.
#[test]
fn the_join_plan_year_by_year() {
    let entities = [
        employer("job", "active", "work", &["work0"]),
        employer("old-job", "closed", "old", &[]),
    ];
    let names = ["work".to_string(), "work0".to_string()];
    let (_tmp, store) = store_with(&entities);
    // 2023: another login's history. 2024: torn, nothing waits. 2025: no
    // profile recorded. 2026: this login's history, and checks waiting under
    // both names.
    put(
        &store,
        &rel(2023, "insp"),
        &recorded("old", &[check("2023-01-15", "100.00")]).to_string(),
    );
    put(&store, &rel(2024, "insp"), "{");
    let mut bare = recorded("", &[check("2025-01-15", "100.00")]);
    bare["year"] = json!(2025);
    bare.as_object_mut().unwrap().remove("profile");
    put(&store, &rel(2025, "insp"), &bare.to_string());
    put(
        &store,
        &rel(2026, "insp"),
        &recorded("work", &[check("2026-01-15", "100.00")]).to_string(),
    );
    put(
        &store,
        &waiting_rel(2026, "insp", "work"),
        &waiting_file("work", &[check("2026-01-29", "200.00")]).to_string(),
    );
    put(
        &store,
        &waiting_rel(2026, "insp", "work0"),
        &waiting_file(
            "work0",
            &[check("2026-01-29", "190.00"), check("2026-02-12", "300.00")],
        )
        .to_string(),
    );

    let plan = plan_join(&store, &entities, "insp", &names, None, "2026-03-01").unwrap();
    let skipped: Vec<(u16, SkipReason)> = plan.skipped.iter().map(|s| (s.year, s.reason)).collect();
    assert_eq!(
        skipped,
        [
            (2023, SkipReason::OtherLogin),
            (2024, SkipReason::Unreadable),
            (2025, SkipReason::NoProfile)
        ]
    );
    let [write] = plan.writes.as_slice() else {
        panic!("one year joined");
    };
    assert_eq!(write.year, 2026);
    assert_eq!(write.history["profile"], "work");
    assert_eq!(write.waiting, ["work", "work0"]);
    // The present name's copy of 2026-01-29 is kept.
    assert_eq!(write.history["stubs"][1], check("2026-01-29", "200.00"));
    assert_eq!(stubs(&write.history).len(), 3);
    assert_eq!(plan.joined[0].waited, 3);

    // Claimed, the unrecorded year is joined too.
    let plan = plan_join(&store, &entities, "insp", &names, Some(2025), "2026-03-01").unwrap();
    let years: Vec<u16> = plan.writes.iter().map(|w| w.year).collect();
    assert_eq!(years, [2025, 2026]);
    assert_eq!(plan.writes[0].history["profile"], "work");
    assert!(plan.writes[0].waiting.is_empty());

    // A claimed year with no history and no check waiting is a usage error.
    let err = plan_join(&store, &entities, "insp", &names, Some(2022), "2026-03-01");
    assert!(matches!(err, Err(CliError::Usage(_))));

    // A torn history with checks waiting for it is an error.
    put(
        &store,
        &waiting_rel(2024, "insp", "work"),
        &waiting_file("work", &[check("2024-01-15", "100.00")]).to_string(),
    );
    assert!(plan_join(&store, &entities, "insp", &names, None, "2026-03-01").is_err());

    // No profile named: nothing to plan.
    let plan = plan_join(&store, &entities, "insp", &[], None, "2026-03-01").unwrap();
    assert!(plan.writes.is_empty() && plan.skipped.is_empty());
}

/// A data root that lists one waiting file and does not answer its read.
struct Silent(CliError);

impl crate::drive::DataRoot for Silent {
    fn read(&self, _rel: &str) -> Result<Option<String>, CliError> {
        Err(match &self.0 {
            CliError::Upstream(m) => CliError::Upstream(m.clone()),
            other => CliError::Other(other.to_string()),
        })
    }
    fn list(&self, rel: &str) -> Result<Vec<crate::drive::FileEntry>, CliError> {
        Ok(if rel == WAITING_DIR {
            vec![crate::drive::FileEntry {
                rel: "2026/insp.work.json".into(),
                size: None,
                modified: None,
                hash: None,
            }]
        } else {
            vec![]
        })
    }
    fn display_path(&self, rel: &str) -> String {
        rel.to_string()
    }
}

/// A data root that does not answer is an error for the listing, not a file
/// that does not parse: it would otherwise count as evidence it is not.
#[test]
fn a_data_root_that_does_not_answer_fails_the_waiting_listing() {
    for fault in [
        crate::drive::store_fault("timed out".into()),
        CliError::Upstream("timed out".into()),
    ] {
        let store = Store::new(crate::drive::Backend::new(Silent(fault)));
        let err = all_waiting(&store)
            .err()
            .expect("the read fails the listing");
        assert!(crate::drive::is_failed_read(&err), "{err}");
    }
}
