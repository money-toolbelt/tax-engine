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
