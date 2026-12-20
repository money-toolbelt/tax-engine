use super::*;
use crate::drive::Backend;
use crate::positions::tests::{asset_snap, balance};

fn store_at(dir: &std::path::Path) -> Store {
    Store::new(Backend::Mount(dir.to_path_buf()))
}

#[test]
fn emptied_runs_walk_the_store_newest_first_and_note_later_trades() {
    let tmp = tempfile::tempdir().unwrap();
    let store = store_at(tmp.path());
    let put = |date: &str, snap: Value| {
        write(
            &store,
            &rel(date, snap["provider"].as_str().unwrap()),
            &snap,
        )
        .unwrap()
    };
    // sfi: held, then emptied across two readings 45 days apart.
    put(
        "2026-07-01",
        asset_snap("sfi", "2026-07-01", &[("net-worth/v1", balance("500.00"))]),
    );
    put(
        "2026-08-01",
        asset_snap("sfi", "2026-08-01", &[("net-worth/v1", balance("0.00"))]),
    );
    put(
        "2026-09-15",
        asset_snap("sfi", "2026-09-15", &[("net-worth/v1", balance("0.00"))]),
    );
    // m1f: emptied, then funded again — no run.
    put(
        "2026-08-01",
        asset_snap("m1f", "2026-08-01", &[("net-worth/v1", balance("0.00"))]),
    );
    put(
        "2026-09-15",
        asset_snap("m1f", "2026-09-15", &[("net-worth/v1", balance("90.00"))]),
    );
    // rhd: empty across both readings, but traded after it emptied.
    put(
        "2026-08-01",
        asset_snap("rhd", "2026-08-01", &[("net-worth/v1", balance("0.00"))]),
    );
    put(
        "2026-09-15",
        asset_snap("rhd", "2026-09-15", &[("net-worth/v1", balance("0.00"))]),
    );
    // wfr: the older reading is torn, so the run is the newest one only.
    store
        .backend()
        .write_file(&rel("2026-08-01", "wfr"), "{ torn")
        .unwrap();
    put(
        "2026-09-15",
        asset_snap("wfr", "2026-09-15", &[("net-worth/v1", balance("0.00"))]),
    );

    let trades = json!({ "schema": "transaction-list/v1", "items": [
        { "id": "t2", "date": "2026-08-20", "symbol": "XYZ", "side": "sell",
          "cumulative_quantity": "1.00000000",
          "executed_notional": { "amount": "10.00", "currency": "USD" },
          "fees": { "amount": "0.00", "currency": "USD" }, "state": "filled" },
        { "id": "t1", "date": "2026-08-01", "symbol": "XYZ", "side": "buy",
          "cumulative_quantity": "1.00000000",
          "executed_notional": { "amount": "10.00", "currency": "USD" },
          "fees": { "amount": "0.00", "currency": "USD" }, "state": "filled" }
    ]});
    let capture = crate::trades::assemble(
        "rhd",
        2026,
        "2026-09-15",
        &[("transaction-list/v1", trades)],
        &[],
    );
    crate::trades::write(&store, &crate::trades::rel(2026, "rhd"), &capture).unwrap();
    // sfi's trades capture is torn: its run cannot rule a trade out.
    store
        .backend()
        .write_file(&crate::trades::rel(2026, "sfi"), "{ torn")
        .unwrap();

    let runs = emptied_runs(&store, &dated(&store, None).unwrap(), "2026-10-01").unwrap();
    assert_eq!(runs.keys().collect::<Vec<_>>(), ["rhd", "sfi", "wfr"]);
    let sfi = &runs["sfi"];
    assert_eq!(
        (sfi.since.as_str(), sfi.readings, sfi.span_days()),
        ("2026-08-01", 2, 45)
    );
    assert_eq!(sfi.trade_after, None);
    assert_eq!(sfi.trades_unread, Some(2026));
    assert_eq!(runs["rhd"].trade_after.as_deref(), Some("2026-08-20"));
    assert_eq!(runs["rhd"].trades_unread, None);
    assert_eq!(
        (runs["wfr"].since.as_str(), runs["wfr"].readings),
        ("2026-09-15", 1)
    );

    // A year filter reads only that year's readings.
    assert!(
        emptied_runs(&store, &dated(&store, Some(2025)).unwrap(), "2026-10-01")
            .unwrap()
            .is_empty()
    );
}

/// The readings are read in rounds of 1, 2, 4, 8…: a run of ten empty
/// readings ends in the fourth round at the held one before it; a run
/// that is empty back to the first capture ends where the dates do; a
/// run that ends at a round's edge, and a provider that holds
/// something, read the same as a reading at a time.
#[test]
fn emptied_runs_read_in_growing_rounds_match_a_reading_at_a_time() {
    let tmp = tempfile::tempdir().unwrap();
    let store = store_at(tmp.path());
    let put = |provider: &str, day: u32, held: bool| {
        let date = format!("2026-03-{day:02}");
        let amount = if held { "500.00" } else { "0.00" };
        let snap = asset_snap(provider, &date, &[("net-worth/v1", balance(amount))]);
        write(&store, &rel(&date, provider), &snap).unwrap();
    };
    // sfi: held on the 1st, then empty for ten readings.
    put("sfi", 1, true);
    (2..=11).for_each(|day| put("sfi", day, false));
    // m1f: empty in all eight readings it has.
    (1..=8).for_each(|day| put("m1f", day, false));
    // rhd: held on the 1st, then three empty: the run ends exactly where
    // the second round does.
    put("rhd", 1, true);
    (2..=4).for_each(|day| put("rhd", day, false));
    // wfr: empty once, then held in the latest reading.
    put("wfr", 1, false);
    put("wfr", 2, true);

    let runs = emptied_runs(&store, &dated(&store, None).unwrap(), "2026-03-31").unwrap();
    let got: Vec<(&str, &str, usize)> = runs
        .values()
        .map(|r| (r.provider.as_str(), r.since.as_str(), r.readings))
        .collect();
    assert_eq!(
        got,
        [
            ("m1f", "2026-03-01", 8),
            ("rhd", "2026-03-02", 3),
            ("sfi", "2026-03-02", 10),
        ]
    );
    assert_eq!(runs["sfi"].latest, "2026-03-11");
}

/// Two runs that began in different years: an unreadable capture of the
/// earlier year is read for the earlier run, and says nothing of the later
/// one, which holds no trade from then. A retirement account's trade after
/// the later run began is a trade after it.
#[test]
fn an_older_unread_year_leaves_a_later_run_alone_and_an_ira_trade_counts() {
    let tmp = tempfile::tempdir().unwrap();
    let store = store_at(tmp.path());
    let put = |date: &str, provider: &str, amount: &str| {
        let snap = asset_snap(provider, date, &[("net-worth/v1", balance(amount))]);
        write(&store, &rel(date, provider), &snap).unwrap()
    };
    // m1f emptied in 2025; rhd and sfi in 2026.
    put("2025-03-01", "m1f", "0.00");
    put("2026-09-15", "m1f", "0.00");
    for p in ["rhd", "sfi"] {
        put("2026-08-01", p, "0.00");
        put("2026-09-15", p, "0.00");
    }
    // Both 2025 trades captures are torn.
    for p in ["m1f", "sfi"] {
        store
            .backend()
            .write_file(&crate::trades::rel(2025, p), "{ torn")
            .unwrap();
    }
    // rhd's only trade after it emptied is in its Roth IRA.
    let order = json!({ "id": "r1", "date": "2026-08-20", "symbol": "XYZ", "side": "buy",
        "quantity": "1", "state": "filled", "account_number": "SAMPLE03",
        "account_kind": "ira_roth",
        "executed_notional": { "amount": "10.00", "currency": "USD" },
        "fees": { "amount": "0.00", "currency": "USD" } });
    let capture = crate::trades::assemble(
        "rhd",
        2026,
        "2026-09-15",
        &[
            (
                "transaction-list/v1",
                json!({ "schema": "transaction-list/v1", "items": [order] }),
            ),
            (
                "option-order-list/v1",
                json!({ "schema": "option-order-list/v1", "items": [] }),
            ),
            (
                "option-event-list/v1",
                json!({ "schema": "option-event-list/v1", "items": [] }),
            ),
            (
                crate::trades::RHD_ACATS_SCHEMA,
                json!({ "schema": crate::trades::RHD_ACATS_SCHEMA, "items": [] }),
            ),
        ],
        &[],
    );
    crate::trades::write(&store, &crate::trades::rel(2026, "rhd"), &capture).unwrap();

    let runs = emptied_runs(&store, &dated(&store, None).unwrap(), "2026-10-01").unwrap();
    assert_eq!(runs["m1f"].trades_unread, Some(2025));
    assert_eq!(runs["sfi"].trades_unread, None);
    let rhd = &runs["rhd"];
    assert_eq!(rhd.trade_after.as_deref(), Some("2026-08-20"));
}
