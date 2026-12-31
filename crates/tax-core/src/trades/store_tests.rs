//! The trades store read back: captures round-tripped through a store, the
//! adjacent years' history and the holdings the replay is checked against.

use super::tests::{store_at, txn_list};
use super::*;
use crate::estimate::amount::Amount;

/// The envelope records the windows the union was assembled from — each
/// with the date its rows were actually FETCHED (reuse carries old dates
/// forward) — and omits the key entirely for a windowless
/// (hand-assembled/test) capture.
#[test]
fn assemble_records_the_capture_windows() {
    let windows = vec![
        WindowSpan {
            since: "2026-01-01".to_string(),
            until: "2026-01-31".to_string(),
            fetched: "2026-07-01".to_string(),
            warnings: Vec::new(),
        },
        WindowSpan {
            since: "2026-02-01".to_string(),
            until: "2026-02-28".to_string(),
            fetched: "2026-08-24".to_string(),
            warnings: vec![crate::feed_warning::FeedWarning {
                code: "short-read".into(),
                message: "reported 2 rows and served 1".into(),
            }],
        },
    ];
    let snap = assemble(
        "schw",
        2026,
        "2026-08-24",
        &[(
            "brokerage-transaction-list/v1",
            json!({ "schema": "brokerage-transaction-list/v1", "items": [] }),
        )],
        &windows,
    );
    assert_eq!(snap["windows"][0][0], "2026-01-01");
    assert_eq!(snap["windows"][0][2], "2026-07-01", "per-window fetch date");
    assert_eq!(snap["windows"][1][1], "2026-02-28");
    // A clean month stays three elements; a warned one carries its
    // warnings fourth.
    assert_eq!(snap["windows"][0].as_array().unwrap().len(), 3);
    assert_eq!(
        snap["windows"][1][3],
        json!([{ "code": "short-read", "message": "reported 2 rows and served 1" }])
    );
    let plain = assemble(
        "schw",
        2026,
        "2026-08-24",
        &[(
            "brokerage-transaction-list/v1",
            json!({ "schema": "brokerage-transaction-list/v1", "items": [] }),
        )],
        &[],
    );
    assert!(plain.get("windows").is_none());
}

#[test]
fn read_trades_round_trips_through_the_store_and_skips_impostors() {
    let tmp = tempfile::tempdir().unwrap();
    let store = store_at(tmp.path());
    let snap = assemble(
        "schw",
        2026,
        "2026-08-24",
        &[("brokerage-transaction-list/v1", txn_list())],
        &[],
    );
    write(&store, &rel(2026, "schw"), &snap).unwrap();
    // Valid JSON, wrong schema — must not become a provider's trades.
    store
        .backend()
        .write_file(
            &rel(2026, "bogus"),
            &json!({ "provider": "bogus" }).to_string(),
        )
        .unwrap();

    let all = read_trades(&store, 2026).unwrap();
    assert_eq!(all.len(), 1);
    assert_eq!(all[0].provider, "schw");
    assert_eq!(all[0].trades.len(), 2);

    // The RAW read (the pull's fill path) walks the same files under the
    // same rules and hands back the envelope itself — as_of included, the
    // provenance the fill stamps.
    let (raw, torn) = read_captures(&store, 2026).unwrap();
    assert!(torn.is_empty());
    assert_eq!(raw.len(), 1);
    assert_eq!(raw[0]["provider"], "schw");
    assert_eq!(raw[0]["as_of"], "2026-08-24");

    // Another year is a separate store: nothing there.
    assert!(read_trades(&store, 2025).unwrap().is_empty());
}

/// A one-row schw capture for `year`: (date, symbol, quantity, net,
/// position effect), synthetic.
fn one_trade(year: u16, date: &str, symbol: &str, qty: &str, net: &str, effect: &str) -> Value {
    let list = json!({
        "schema": "brokerage-transaction-list/v1",
        "items": [ { "id": format!("{date}-{symbol}"), "date": date, "type": "TRADE",
            "symbol": symbol, "quantity": qty,
            "net_amount": { "amount": net, "currency": "USD" },
            "position_effect": effect, "status": "VALID" } ]
    });
    assemble(
        "schw",
        year,
        &format!("{year}-12-31"),
        &[("brokerage-transaction-list/v1", list)],
        &[],
    )
}

/// The history reader walks back year by year until a capture is
/// missing, and reads the next year's capture: the engine then closes
/// last year's lot this year, long-term (IRC § 1222).
#[test]
fn read_with_history_attaches_the_adjacent_years() {
    let tmp = tempfile::tempdir().unwrap();
    let store = store_at(tmp.path());
    let captures = [
        (2025, "2025-03-02", "10", "-1000.00", "OPENING"),
        (2026, "2026-06-01", "-10", "1500.00", "CLOSING"),
        (2027, "2027-01-04", "5", "-600.00", "OPENING"),
    ];
    for (year, date, qty, net, effect) in captures {
        let snap = one_trade(year, date, "XYZ", qty, net, effect);
        write(&store, &rel(year, "schw"), &snap).unwrap();
    }
    let mut all = read_with_history(&store, 2026).unwrap();
    assert_eq!(all.len(), 1);
    let shape = |pt: &ProviderTrades| {
        let h = pt.history.as_ref().expect("attached");
        (
            h.year,
            h.earlier.len(),
            pt.trades.len(),
            h.later.len(),
            h.gap,
            h.next_year,
        )
    };
    let gap = HistoryGap {
        year: 2024,
        cause: GapCause::Missing,
    };
    assert_eq!(shape(&all[0]), (2026, 1, 1, 1, gap, NextYear::Read));
    let r = crate::estimate::realized::compute(&all, "2026-12-31");
    assert_eq!(r.long_term.money().amount, "500.00");
    assert_eq!(r.unmatched_closes, 0);
    // A second attach leaves the history as it was: no year replayed twice.
    attach_history(&store, 2026, &mut all).unwrap();
    assert_eq!(shape(&all[0]), (2026, 1, 1, 1, gap, NextYear::Read));
    // The plain reader is unchanged: one year, no history.
    let plain = read_trades(&store, 2026).unwrap();
    assert!(plain[0].history.is_none());
}

/// Whose acquisition a retirement row's purchase is comes from its
/// registration at capture. A child's Roth IRA (etrd `ROTH_IRA_MINORS`)
/// under the parent's login is someone else's: its buy inside the
/// parent's loss window leaves the loss standing and is named. An
/// inherited IRA (fid `INHERITED_IRA`) under the household's login is
/// the household's: its buy washes the loss for good.
#[test]
fn a_retirement_rows_owner_is_read_from_its_registration() {
    let row = |date: &str, symbol: &str, qty: &str, net: &str, effect: &str, reg: &str| {
        let retirement = reg != "INDIVIDUAL";
        let id = if retirement {
            "dummyKey2222"
        } else {
            "dummyKey1111"
        };
        json!({ "id": format!("{date}-{symbol}"), "date": date, "type": "TRADE",
                "symbol": symbol, "quantity": qty,
                "net_amount": { "amount": net, "currency": "USD" },
                "position_effect": effect, "account_id": id,
                "registration": reg, "is_retirement": retirement })
    };
    let capture = |provider: &str, rows: Vec<Value>| {
        let list = json!({ "schema": "brokerage-transaction-list/v1", "items": rows });
        provider_trades(&assemble(
            provider,
            2026,
            "2026-12-31",
            &[("brokerage-transaction-list/v1", list)],
            &[],
        ))
        .expect("lifts")
    };
    // Newest first, as the CLIs serve them.
    let etrd = capture(
        "etrd",
        vec![
            row(
                "2026-03-20",
                "KID",
                "10",
                "-650.00",
                "OPENING",
                "ROTH_IRA_MINORS",
            ),
            row(
                "2026-03-10",
                "KID",
                "-10",
                "600.00",
                "CLOSING",
                "INDIVIDUAL",
            ),
            row(
                "2026-03-02",
                "KID",
                "10",
                "-1000.00",
                "OPENING",
                "INDIVIDUAL",
            ),
        ],
    );
    assert_eq!(etrd.wash_only.len(), 1);
    assert_eq!(
        etrd.wash_only[0].owner,
        WashOwner::Other("ROTH_IRA_MINORS".into())
    );
    let r = crate::estimate::realized::compute(&[etrd], "2026-12-31");
    assert_eq!(r.wash_sales.disallowed_total, Amount::ZERO);
    assert_eq!(r.short_term, Amount::parse("-400.00").unwrap());
    let named = r
        .warnings
        .iter()
        .find(|w| w.code == "realized_sheltered_accounts")
        .expect("the child's purchase is named");
    assert!(
        named.message.contains("10 KID on 2026-03-20") && named.message.contains("ROTH_IRA_MINORS"),
        "{}",
        named.message
    );

    let fid = capture(
        "fid",
        vec![
            row(
                "2026-05-20",
                "HEIR",
                "10",
                "-650.00",
                "OPENING",
                "INHERITED_IRA",
            ),
            row(
                "2026-05-10",
                "HEIR",
                "-10",
                "700.00",
                "CLOSING",
                "INDIVIDUAL",
            ),
            row(
                "2026-05-01",
                "HEIR",
                "10",
                "-1000.00",
                "OPENING",
                "INDIVIDUAL",
            ),
        ],
    );
    assert_eq!(fid.wash_only[0].owner, WashOwner::Household);
    let r = crate::estimate::realized::compute(&[fid], "2026-12-31");
    assert_eq!(
        r.wash_sales.disallowed_by_retirement,
        Amount::parse("300.00").unwrap()
    );
    assert_eq!(r.short_term, Amount::ZERO);
    assert!(!r
        .warnings
        .iter()
        .any(|w| w.code == "realized_sheltered_accounts"));
}

/// The adjacent years' retirement-account rows reach the wash pass: a
/// January loss washed by the Roth IRA's December buy (the earlier
/// year's capture) and a December loss washed by its January buy (the
/// next year's) are both disallowed for good (Rev. Rul. 2008-5).
#[test]
fn read_with_history_carries_the_adjacent_years_retirement_rows() {
    let tmp = tempfile::tempdir().unwrap();
    let store = store_at(tmp.path());
    let row = |date: &str, symbol: &str, qty: &str, net: &str, effect: &str, ira: bool| {
        let (id, kind, registration) = if ira {
            ("2222", "ira_roth", "ROTH_IRA")
        } else {
            ("1111", "individual", "INDIVIDUAL")
        };
        json!({ "id": format!("{date}-{symbol}"), "date": date, "type": "TRADE",
                "symbol": symbol, "quantity": qty,
                "net_amount": { "amount": net, "currency": "USD" },
                "position_effect": effect, "account_id": id, "account_kind": kind,
                "registration": registration, "is_retirement": ira })
    };
    // Newest first, as the CLI serves them.
    let captures = [
        (
            2025,
            vec![row("2025-12-28", "JAN", "10", "-640.00", "OPENING", true)],
        ),
        (
            2026,
            vec![
                row("2026-12-20", "DEC", "-10", "700.00", "CLOSING", false),
                row("2026-11-02", "DEC", "10", "-1000.00", "OPENING", false),
                row("2026-01-10", "JAN", "-10", "600.00", "CLOSING", false),
                row("2026-01-02", "JAN", "10", "-1000.00", "OPENING", false),
            ],
        ),
        (
            2027,
            vec![row("2027-01-05", "DEC", "10", "-680.00", "OPENING", true)],
        ),
    ];
    for (year, rows) in captures {
        let list = json!({ "schema": "brokerage-transaction-list/v1", "items": rows });
        let snap = assemble(
            "fid",
            year,
            &format!("{year}-12-31"),
            &[("brokerage-transaction-list/v1", list)],
            &[],
        );
        write(&store, &rel(year, "fid"), &snap).unwrap();
    }
    let all = read_with_history(&store, 2026).unwrap();
    let h = all[0].history.as_ref().expect("attached");
    assert_eq!(h.earlier_wash_only.len(), 1);
    assert_eq!(h.later_wash_only.len(), 1);
    assert_eq!(all[0].wash_only.len(), 0);
    let r = crate::estimate::realized::compute(&all, "2027-03-01");
    assert_eq!(
        r.wash_sales.disallowed_by_retirement,
        Amount::parse("700.00").unwrap()
    );
    assert_eq!(r.wash_sales.deferred_into_next_year, Amount::ZERO);
    assert_eq!(r.short_term, Amount::ZERO);
}

/// Each read year whose capture predates a feed its provider registers
/// is named in the history with the feeds it lacks, sorted, the year
/// itself included; a capture with every feed names nothing.
#[test]
fn read_with_history_names_the_years_whose_capture_predates_a_feed() {
    let tmp = tempfile::tempdir().unwrap();
    let store = store_at(tmp.path());
    let feeds = [
        "transaction-list/v1",
        "option-order-list/v1",
        "option-event-list/v1",
        RHD_ACATS_SCHEMA,
        RHD_SPLITS_SCHEMA,
    ];
    let capture = |year: u16, carried: &[&str]| {
        let sources: Vec<(&str, Value)> = carried
            .iter()
            .map(|s| (*s, json!({ "schema": s, "items": [] })))
            .collect();
        assemble("rhd", year, &format!("{year}-12-31"), &sources, &[])
    };
    for (year, carried) in [(2024, &feeds[..]), (2025, &feeds[..2]), (2026, &feeds[..3])] {
        write(&store, &rel(year, "rhd"), &capture(year, carried)).unwrap();
    }
    let read = read_with_history(&store, 2026).unwrap();
    assert_eq!(read[0].missing_feeds, [RHD_ACATS_SCHEMA, RHD_SPLITS_SCHEMA]);
    let h = read[0].history.as_ref().expect("attached");
    assert_eq!(
        h.feed_gaps,
        [
            FeedGap {
                year: 2025,
                feeds: vec![
                    RHD_ACATS_SCHEMA.into(),
                    "option-event-list/v1".into(),
                    RHD_SPLITS_SCHEMA.into(),
                ],
            },
            FeedGap {
                year: 2026,
                feeds: vec![RHD_ACATS_SCHEMA.into(), RHD_SPLITS_SCHEMA.into()],
            },
        ]
    );
}

/// The default account is resolved across years through the store: the
/// earlier year's rhd capture holds only an incoming ACATS leg naming
/// the account (no `account_default` mark, as before robinhood-cli #18,
/// and no other row of that account), and this year's capture marks the
/// account default on its sale. `read_with_history` unions the years'
/// marked numbers and `split_accounts` puts the leg in the default book,
/// so the sale pairs against the transferred lot, long-term.
#[test]
fn read_with_history_resolves_the_default_account_across_years() {
    let tmp = tempfile::tempdir().unwrap();
    let store = store_at(tmp.path());
    let money = |a: &str| json!({ "amount": a, "currency": "USD" });
    let rhd = |year: u16, transactions: Value, acats: Value| {
        assemble(
            "rhd",
            year,
            &format!("{year}-12-31"),
            &[
                ("transaction-list/v1", json!({ "items": transactions })),
                ("option-order-list/v1", json!({ "items": [] })),
                ("option-event-list/v1", json!({ "items": [] })),
                (RHD_ACATS_SCHEMA, json!({ "items": acats })),
            ],
            &[],
        )
    };
    let earlier = rhd(
        2025,
        json!([]),
        json!([{ "id": "t1", "date": "2025-11-04", "state": "settled",
                     "direction": "incoming", "account_number": "SAMPLE01",
                     "account_kind": "individual",
                     "assets": [{ "asset_type": "equity", "symbol": "SAMPL",
                                  "quantity": "10", "direction": "long" }] }]),
    );
    let year = rhd(
        2026,
        json!([{ "id": "r1", "date": "2026-12-01", "symbol": "SAMPL",
                     "side": "sell", "quantity": "10", "state": "filled",
                     "executed_notional": money("1500.00"), "fees": money("0.00"),
                     "account_number": "SAMPLE01", "account_kind": "individual",
                     "account_default": true }]),
        json!([]),
    );
    write(&store, &rel(2025, "rhd"), &earlier).unwrap();
    write(&store, &rel(2026, "rhd"), &year).unwrap();
    let alp = |year: u16, items: Value| {
        assemble(
            "alp",
            year,
            &format!("{year}-12-31"),
            &[("transaction-list/v1", json!({ "items": items }))],
            &[],
        )
    };
    let sent = alp(
        2025,
        json!([
            { "id": "a2", "activity_type": "ACATS", "date": "2025-11-02",
              "symbol": "SAMPL", "qty": "-10", "net_amount": "0" },
            { "id": "a1", "activity_type": "FILL", "transaction_time":
              "2025-02-03T14:30:00Z", "type": "fill", "symbol": "SAMPL",
              "side": "buy", "qty": "10", "price": "100.00" }
        ]),
    );
    write(&store, &rel(2025, "alp"), &sent).unwrap();
    write(&store, &rel(2026, "alp"), &alp(2026, json!([]))).unwrap();
    let all = read_with_history(&store, 2026).unwrap();
    let rhd = all.iter().find(|p| p.provider == "rhd").unwrap();
    assert!(rhd.default_accounts.contains("SAMPLE01"));
    let r = crate::estimate::realized::compute(&all, "2026-12-31");
    assert!(
        !r.providers.iter().any(|p| p.starts_with("rhd:")),
        "{:?}",
        r.providers
    );
    assert_eq!(r.pairs.len(), 1, "{:?}", r.pairs);
    assert_eq!(r.pairs[0].provider, "rhd");
    assert_eq!(r.long_term.money().amount, "500.00");
    assert_eq!(r.unmatched_closes, 0);
}

/// A torn next-year capture is recorded as unreadable, never read as a
/// year with no buys.
#[test]
fn a_torn_next_year_capture_is_recorded() {
    let tmp = tempfile::tempdir().unwrap();
    let store = store_at(tmp.path());
    let snap = one_trade(2026, "2026-12-20", "XYZ", "5", "-500.00", "OPENING");
    write(&store, &rel(2026, "schw"), &snap).unwrap();
    store
        .backend()
        .write_file(&rel(2027, "schw"), "{\"schema\": \"tax-trades/v1\", trunca")
        .unwrap();
    let all = read_with_history(&store, 2026).unwrap();
    let h = all[0].history.as_ref().unwrap();
    assert_eq!(h.next_year, NextYear::Unreadable);
    let r = crate::estimate::realized::compute(&all, "2026-12-31");
    assert!(r
        .warnings
        .iter()
        .any(|w| w.code == "realized_next_year_unreadable"
            && w.message.contains("trades/2027/schw.json")));
}

/// A torn prior-year capture stops the history there, named unreadable,
/// and the close stays unmatched.
#[test]
fn a_torn_prior_year_capture_stops_the_history() {
    let tmp = tempfile::tempdir().unwrap();
    let store = store_at(tmp.path());
    let snap = one_trade(2026, "2026-06-01", "XYZ", "-10", "1500.00", "CLOSING");
    write(&store, &rel(2026, "schw"), &snap).unwrap();
    store
        .backend()
        .write_file(&rel(2025, "schw"), "{\"schema\": \"tax-trades/v1\", trunca")
        .unwrap();
    let all = read_with_history(&store, 2026).unwrap();
    assert_eq!(
        all[0].history.as_ref().unwrap().gap,
        HistoryGap {
            year: 2025,
            cause: GapCause::Unreadable,
        }
    );
    let r = crate::estimate::realized::compute(&all, "2026-12-31");
    assert_eq!(r.unmatched_closes, 1);
    let w = r
        .warnings
        .iter()
        .find(|w| w.code == "realized_missing_history")
        .expect("the torn year is named");
    assert!(
        w.message.contains("trades/2025/schw.json is unreadable"),
        "{}",
        w.message
    );
}

/// The capture that bounds the carried lots: the earliest inside the
/// year the trades cover, else the earliest in the next year its
/// capture covers, else the latest before the year that the history
/// reaches past.
#[test]
fn holdings_candidates_take_the_captures_the_trades_cover() {
    let dates: Vec<String> = [
        "2027-02-01",
        "2027-01-10",
        "2026-11-01",
        "2026-08-01",
        "2026-03-01",
        "2025-12-15",
        "2025-06-01",
        "2023-05-01",
    ]
    .map(String::from)
    .to_vec();
    let pick = |trades, next, gap| holdings_candidates(&dates, 2026, trades, next, gap);
    assert_eq!(
        pick(Some("2026-09-01"), Some("2027-01-31"), 2024),
        [
            "2026-03-01",
            "2026-08-01",
            "2027-01-10",
            "2025-12-15",
            "2025-06-01"
        ]
    );
    // A capture past what the trades cover is not evidence.
    assert_eq!(
        pick(Some("2026-02-01"), None, 2024),
        ["2025-12-15", "2025-06-01"]
    );
    // Before the year, only past the history's gap.
    assert_eq!(pick(Some("2026-02-01"), None, 2025), Vec::<String>::new());
}

/// The candidates are read in rounds of 1, 2, 4, 8… across providers,
/// and each provider's evidence is the one a capture-at-a-time walk
/// finds: a serving capture in the third round, a provider none of whose
/// captures serves, an unreadable capture before a serving one, a
/// provider whose first candidate serves, and one with no candidate.
/// Whether the first round comes from the read-ahead or not.
#[test]
fn holdings_read_in_growing_rounds_match_a_capture_at_a_time() {
    let tmp = tempfile::tempdir().unwrap();
    let store = store_at(tmp.path());
    let put = |provider: &str, day: u32, capped: bool| {
        let date = format!("2026-03-{day:02}");
        let book = json!({
            "items": [ { "symbol": "XYZ", "quantity": day.to_string() } ],
            "truncated": capped,
        });
        let snap = crate::positions::assemble(
            provider,
            &date,
            crate::positions::PositionKind::Asset,
            &[("position-list/v1", book)],
        );
        crate::positions::write(&store, &crate::positions::rel(&date, provider), &snap).unwrap();
        date
    };
    // schw: page-capped for six captures, the seventh serves (round 3).
    let schw: Vec<String> = (1..=10).map(|d| put("schw", d, d < 7)).collect();
    // rhd: every capture page-capped.
    let rhd: Vec<String> = (1..=5).map(|d| put("rhd", d, true)).collect();
    // m1f: a capture that does not parse, then one that serves.
    let m1f: Vec<String> = (1..=3).map(|d| put("m1f", d, false)).collect();
    std::fs::write(
        tmp.path().join(crate::positions::rel(&m1f[0], "m1f")),
        "not json",
    )
    .unwrap();
    // alp: the first candidate serves.
    let alp: Vec<String> = (1..=4).map(|d| put("alp", d, false)).collect();
    let providers = ["schw", "rhd", "m1f", "alp", "sfi"];
    let candidates = vec![schw, rhd, m1f, alp, Vec::new()];
    let positions = crate::positions::dated(&store, None).unwrap();

    let one_at_a_time: Vec<Holdings> = providers
        .iter()
        .zip(&candidates)
        .map(|(provider, dates)| {
            let mut why = None;
            for date in dates {
                let Some(snap) = crate::positions::read_snapshot(&store, date, provider).unwrap()
                else {
                    why = Some(UnverifiedReason::Unreadable {
                        as_of: date.clone(),
                    });
                    continue;
                };
                match crate::positions::held_book(&snap, date) {
                    Ok(book) => return Holdings::Snapshot(book),
                    Err(reason) => why = Some(reason),
                }
            }
            Holdings::Unverified(why.unwrap_or(UnverifiedReason::NoCapture))
        })
        .collect();
    let as_of = |h: &Holdings| match h {
        Holdings::Snapshot(book) => book.as_of.clone(),
        Holdings::Unverified(why) => format!("{why:?}"),
    };
    assert_eq!(
        one_at_a_time.iter().map(as_of).collect::<Vec<_>>(),
        [
            "2026-03-07".to_string(),
            format!(
                "{:?}",
                UnverifiedReason::PageCapped {
                    as_of: "2026-03-05".into()
                }
            ),
            "2026-03-02".to_string(),
            "2026-03-01".to_string(),
            format!("{:?}", UnverifiedReason::NoCapture),
        ]
    );

    let current: Vec<ProviderTrades> = Vec::new();
    for ahead in [
        read_ahead(&store, &providers, &candidates, &current, &positions),
        crate::positions::ReadAhead::default(),
    ] {
        let got = holdings_evidence(&store, &providers, &candidates, &positions, &ahead).unwrap();
        assert_eq!(got, one_at_a_time);
    }
}

/// The reader attaches the holdings evidence, and the engine closes the
/// carried lot the capture rules out: the year's sale matches the year's
/// buy, short-term.
#[test]
fn read_with_history_reconciles_against_the_positions_capture() {
    let tmp = tempfile::tempdir().unwrap();
    let store = store_at(tmp.path());
    let mut captures = vec![(
        2025,
        one_trade(2025, "2025-03-02", "XYZ", "10", "-1000.00", "OPENING"),
    )];
    let year = json!({
        "schema": "brokerage-transaction-list/v1",
        "items": [
            { "id": "b", "date": "2026-02-02", "type": "TRADE", "symbol": "XYZ",
              "quantity": "5", "net_amount": { "amount": "-600.00", "currency": "USD" },
              "position_effect": "OPENING", "status": "VALID" },
            { "id": "s", "date": "2026-04-01", "type": "TRADE", "symbol": "XYZ",
              "quantity": "-5", "net_amount": { "amount": "700.00", "currency": "USD" },
              "position_effect": "CLOSING", "status": "VALID" }
        ]
    });
    captures.push((
        2026,
        assemble(
            "schw",
            2026,
            "2026-09-01",
            &[("brokerage-transaction-list/v1", year)],
            &[],
        ),
    ));
    for (y, snap) in &captures {
        write(&store, &rel(*y, "schw"), snap).unwrap();
    }
    let figures = |store: &Store| {
        let all = read_with_history(store, 2026).unwrap();
        crate::estimate::realized::compute(&all, "2026-12-31")
    };
    // No positions capture yet: the lot is kept, and named.
    let r = figures(&store);
    assert_eq!(r.long_term.money().amount, "200.00");
    assert_eq!(
        r.history[0].unverified.as_ref().map(|u| u.reasons.clone()),
        Some(vec![UnverifiedReason::NoCapture])
    );
    assert!(r
        .warnings
        .iter()
        .any(|w| w.code == "realized_carried_lots_unverified"));
    // A net-worth-only capture cannot bound it either.
    let worth_only = crate::positions::assemble(
        "schw",
        "2026-05-01",
        crate::positions::PositionKind::Asset,
        &[("net-worth/v1", json!({ "items": [] }))],
    );
    crate::positions::write(
        &store,
        &crate::positions::rel("2026-05-01", "schw"),
        &worth_only,
    )
    .unwrap();
    let r = figures(&store);
    assert_eq!(
        r.history[0].unverified.as_ref().map(|u| u.reasons.clone()),
        Some(vec![UnverifiedReason::NoPerSymbolFeed {
            as_of: "2026-05-01".into()
        }])
    );
    // A per-symbol capture holding none rules the carried lot out.
    let held = crate::positions::assemble(
        "schw",
        "2026-06-01",
        crate::positions::PositionKind::Asset,
        &[(
            "position-list/v1",
            json!({ "items": [ { "symbol": "OTHER", "quantity": "3" } ] }),
        )],
    );
    crate::positions::write(&store, &crate::positions::rel("2026-06-01", "schw"), &held).unwrap();
    let r = figures(&store);
    assert_eq!(r.long_term.money().amount, "0.00");
    assert_eq!(r.short_term.money().amount, "100.00");
    assert_eq!(r.phantom_lots.len(), 1);
    assert_eq!(r.history[0].holdings_as_of.as_deref(), Some("2026-06-01"));
    assert!(r.warnings.iter().any(|w| w.code == "realized_phantom_lots"));
}

#[test]
fn read_of_no_captures_is_empty_not_an_error() {
    let tmp = tempfile::tempdir().unwrap();
    let store = store_at(tmp.path());
    assert!(read_trades(&store, 2026).unwrap().is_empty());
}

/// A tagged capture that names no provider, or carries no `sources`
/// object, reads back as unreadable, never as no capture.
#[test]
fn a_tagged_capture_missing_its_envelope_reads_back_unreadable() {
    let tmp = tempfile::tempdir().unwrap();
    let store = store_at(tmp.path());
    let backend = store.backend();
    backend
        .write_file(
            &rel(2026, "schw"),
            r#"{"schema": "tax-trades/v1", "provider": "schw"}"#,
        )
        .unwrap();
    backend
        .write_file(
            &rel(2026, "fid"),
            r#"{"schema": "tax-trades/v1", "sources": {}}"#,
        )
        .unwrap();
    let all = read_trades(&store, 2026).unwrap();
    let named: Vec<(&str, usize)> = all
        .iter()
        .map(|p| (p.provider.as_str(), p.unreadable_sources))
        .collect();
    assert_eq!(named, [("fid", 1), ("schw", 1)]);
}

/// A capture file that fails to PARSE (truncated/half-synced bytes) reads
/// back loud — an unreadable-source row named after the file — not as
/// "no capture exists". Without this, a torn Drive sync would silently
/// drop a brokerage from the realized figure, and the derived fill would
/// write the understated aggregate into the scenario.
#[test]
fn a_torn_capture_file_reads_back_loud_not_missing() {
    let tmp = tempfile::tempdir().unwrap();
    let store = store_at(tmp.path());
    store
        .backend()
        .write_file(&rel(2026, "schw"), "{\"schema\": \"tax-trades/v1\", trunca")
        .unwrap();
    let all = read_trades(&store, 2026).unwrap();
    assert_eq!(all.len(), 1);
    assert_eq!(all[0].provider, "schw", "the filename names the provider");
    assert_eq!(all[0].unreadable_sources, 1);
    assert!(all[0].trades.is_empty());
    // …so the engine names the gap instead of computing around it.
    let r = crate::estimate::realized::compute(&all, "2026-12-31");
    assert!(r
        .warnings
        .iter()
        .any(|w| w.code == "realized_unreadable_capture"));
    // The raw read has no snapshot to hand back for a torn file — it
    // NAMES the torn provider instead, so the fill can refuse rather
    // than aggregate around it.
    let (raw, torn) = read_captures(&store, 2026).unwrap();
    assert!(raw.is_empty());
    assert_eq!(torn, ["schw".into()]);
}

/// A lot-history year whose capture carries a feed warning is named on the
/// book, earlier or next, and refuses the repricing of saved gains: the
/// lots it gave may be short.
#[test]
fn a_short_history_year_refuses_the_replay() {
    let scenario: crate::estimate::scenario::Scenario = serde_json::from_value(json!({
        "schema": "estimate-scenario/v1",
        "tax_year": 2026,
        "filing_status": "single",
        "short_term_gains": "930.00",
        "pulled": { "short_term_gains": {
            "provider": "trades", "as_of": "2026-06-30",
            "captures": { "schw": "2026-06-30" } } },
    }))
    .unwrap();
    let warned = |year: u16, date: &str, qty: &str, net: &str, effect: &str| {
        let mut snap = one_trade(year, date, "XYZ", qty, net, effect);
        snap["sources"]["brokerage-transaction-list/v1"]["warnings"] =
            json!([{ "code": "short-read", "message": "the walk stopped early" }]);
        snap
    };
    for short in [2025, 2027] {
        let tmp = tempfile::tempdir().unwrap();
        let store = store_at(tmp.path());
        let captures = [
            (2025, "2025-03-02", "10", "-1000.00", "OPENING"),
            (2026, "2026-06-01", "-10", "1500.00", "CLOSING"),
            (2027, "2027-01-04", "5", "-600.00", "OPENING"),
        ];
        for (year, date, qty, net, effect) in captures {
            let snap = if year == short {
                warned(year, date, qty, net, effect)
            } else {
                one_trade(year, date, "XYZ", qty, net, effect)
            };
            write(&store, &rel(year, "schw"), &snap).unwrap();
        }
        let all = read_with_history(&store, 2026).unwrap();
        assert_eq!(all[0].short_history, vec![short]);
        assert!(all[0].feed_warnings.is_empty(), "the year itself is whole");
        let why = check_replay(&all, &scenario).unwrap_err();
        assert!(why.to_string().contains(&short.to_string()), "{why}");
    }
}
