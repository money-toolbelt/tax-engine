use super::*;
use crate::drive::Backend;
use crate::estimate::amount::Amount;
use crate::estimate::realized::Effect;

pub(super) fn store_at(dir: &std::path::Path) -> Store {
    Store::new(Backend::Mount(dir.to_path_buf()))
}

/// A synthetic `brokerage-transaction-list/v1` — the shape `schw
/// transactions list --json` answers (newest first), every value an
/// obvious dummy.
pub(super) fn txn_list() -> Value {
    json!({
        "schema": "brokerage-transaction-list/v1",
        "items": [
            { "id": "222", "date": "2026-08-19", "type": "TRADE",
              "symbol": "QQQ  260819C00500000", "quantity": "-400", "price": "101.0000",
              "net_amount": { "amount": "40400.00", "currency": "USD" },
              "position_effect": "CLOSING", "status": "VALID", "order_id": "9002",
              "items": [ { "amount": "-400", "asset_type": "OPTION", "cost": "40400.00" } ] },
            { "id": "221", "date": "2026-08-19", "type": "TRADE",
              "symbol": "QQQ  260819C00500000", "quantity": "400", "price": "100.0000",
              "net_amount": { "amount": "-40000.00", "currency": "USD" },
              "position_effect": "OPENING", "status": "VALID", "order_id": "9001",
              "items": [] },
            { "id": "150", "date": "2026-07-01", "type": "DIVIDEND_OR_INTEREST",
              "net_amount": { "amount": "12.34", "currency": "USD" } },
            { "id": "149", "date": "2026-06-30", "type": "TRADE",
              "symbol": "XYZ", "quantity": "5",
              "net_amount": { "amount": "-500.00", "currency": "USD" },
              "position_effect": "SOMETHING_ELSE", "status": "VALID" }
        ]
    })
}

#[test]
fn schwab_is_registered_with_a_window_pinned_command() {
    // Every broker on the brokerage profile reads the one TRADE-typed
    // feed, sequentially; only the account reading differs.
    for cli in ["schw", "etrd", "fid"] {
        let deliveries = matches!(cli, "fid" | "etrd");
        let s = source_for(cli).unwrap_or_else(|| panic!("{cli} is in the registry"));
        assert_eq!(s.commands.len(), 1, "{cli}");
        assert_eq!(s.commands[0].schema, "brokerage-transaction-list/v1");
        // The response-scoped fields the union fold removes are declared
        // on the registry row (per-schema knowledge lives with the schema).
        assert_eq!(s.commands[0].per_response_fields, ["next_cursor", "total"]);
        // The window is pinned on BOTH ends, so a capture cannot bleed
        // outside its tax year.
        assert_eq!(
            (s.commands[0].command)("2026-03-01", "2026-03-31"),
            vec![
                "transactions",
                "list",
                "--since",
                "2026-03-01",
                "--until",
                "2026-03-31",
                "--type",
                "TRADE",
            ]
            .into_iter()
            .chain(if deliveries {
                vec!["--type", "RECEIVE_AND_DELIVER"]
            } else {
                vec![]
            })
            .chain(["--json"])
            .collect::<Vec<_>>()
        );
        // fid's and etrd's feeds took their deliveries at revision 1, so a month stored
        // from the TRADE-only read is read again.
        assert_eq!(s.commands[0].revision, u32::from(deliveries), "{cli}");
    }
    // schw's rows name no account; etrd's and fid's tag every row.
    assert!(source_for("schw").unwrap().account.is_none());
    assert!(source_for("etrd").unwrap().account.is_some());
    assert!(source_for("fid").unwrap().account.is_some());
    // A provider with no transaction feed is simply not a source.
    assert!(source_for("nlnt").is_none());
    // Robinhood joined once its feeds carried realized data (robinhood-cli
    // PRs #9/#10): TWO commands — equities and options are separate
    // endpoints — each stored under its own schema, single-read (the
    // options feed pages for minutes on a heavy account).
    let rhd = source_for("rhd").expect("rhd is in the registry");
    assert_eq!(rhd.commands.len(), 5);
    assert_eq!(rhd.commands[0].schema, "transaction-list/v1");
    assert_eq!(
        (rhd.commands[0].command)("2026-01-01", "2026-08-31"),
        vec![
            "transactions",
            "list",
            "--since",
            "2026-01-01",
            "--until",
            "2026-08-31",
            "--all-accounts",
            "--json"
        ]
    );
    assert_eq!(rhd.commands[1].schema, "option-order-list/v1");
    assert_eq!(
        (rhd.commands[1].command)("2026-01-01", "2026-08-31"),
        vec![
            "transactions",
            "options",
            "--since",
            "2026-01-01",
            "--until",
            "2026-08-31",
            "--executions",
            "--all-accounts",
            "--json"
        ]
    );
    // The option-events feed (P61).
    assert_eq!(rhd.commands[2].schema, "option-event-list/v1");
    assert_eq!(
        (rhd.commands[2].command)("2026-01-01", "2026-08-31"),
        vec![
            "transactions",
            "option-events",
            "--since",
            "2026-01-01",
            "--until",
            "2026-08-31",
            "--all-accounts",
            "--json"
        ]
    );
    // Every account: the rows carry their tag, read through the stamp.
    assert!(
        rhd.account.is_some(),
        "rhd tags its rows with their account"
    );
    assert!(source_for("schw").unwrap().account.is_none());
    // The trades and positions registries read a provider's accounts the
    // same way: a provider tagging one feed and not the other would
    // check every account's lots against the default account's holdings.
    // A whole-history feed reads every year at once, so a stored month
    // of it can never be verified and reused: it declares no day keys.
    for source in TRADE_SOURCES {
        for c in source.commands.iter().filter(|c| c.whole_history) {
            assert!(c.day_keys.is_empty(), "{}: {}", source.source_cli, c.schema);
        }
    }
    // A provider whose positions are account balances only (wfr's
    // `net-worth/v1`) has no per-symbol holding to check a lot against.
    let per_symbol = |p: &crate::positions::PositionSource| {
        p.commands.iter().any(|c| {
            [
                "position-list/v1",
                crate::positions::OPTION_POSITIONS_SCHEMA,
            ]
            .contains(&c.schema)
        })
    };
    for trade in TRADE_SOURCES {
        let Some(position) = crate::positions::source_for(trade.source_cli) else {
            continue;
        };
        if !per_symbol(position) {
            continue;
        }
        let position = position.account;
        let tagging = |s: Option<crate::stamps::AccountStamp>| s.and_then(|s| s.tag);
        assert_eq!(
            tagging(trade.account).is_some(),
            tagging(position).is_some(),
            "{}: account tags",
            trade.source_cli
        );
        if let (Some(t), Some(p)) = (trade.account, position) {
            if let (Some(tt), Some(pt)) = (t.tag, p.tag) {
                assert!(
                    std::ptr::fn_addr_eq(tt, pt),
                    "{}: one account-tag reader",
                    trade.source_cli
                );
            }
            assert!(
                std::ptr::fn_addr_eq(t.tax, p.tax),
                "{}: one account-tax stamp",
                trade.source_cli
            );
        }
    }
    // The ACATS transfers feed: linked to the other broker's side.
    assert_eq!(rhd.commands[3].schema, RHD_ACATS_SCHEMA);
    assert_eq!(
        (rhd.commands[3].command)("2026-01-01", "2026-08-31"),
        vec![
            "transfers",
            "acats",
            "--since",
            "2026-01-01",
            "--until",
            "2026-08-31",
            "--json"
        ]
    );
    // The splits feed: every account's, each row stamped with its own.
    assert_eq!(rhd.commands[4].schema, RHD_SPLITS_SCHEMA);
    assert_eq!(
        (rhd.commands[4].command)("2026-01-01", "2026-08-31"),
        vec![
            "transactions",
            "splits",
            "--since",
            "2026-01-01",
            "--until",
            "2026-08-31",
            "--all-accounts",
            "--json"
        ]
    );
}

/// The month windows: inclusive calendar-month bounds — including a leap
/// February — with months that start after `as_of` skipped (nothing to
/// fetch from a month that hasn't begun).
#[test]
fn month_windows_have_calendar_bounds_and_stop_at_as_of() {
    // A completed year seen from the next: all 12 windows, exact bounds.
    let full = month_windows(2026, "2027-04-15");
    assert_eq!(full.len(), 12);
    assert_eq!(full[0], ("2026-01-01".into(), "2026-01-31".into()));
    assert_eq!(full[1], ("2026-02-01".into(), "2026-02-28".into()));
    assert_eq!(full[3], ("2026-04-01".into(), "2026-04-30".into()));
    assert_eq!(full[11], ("2026-12-01".into(), "2026-12-31".into()));
    // A leap-year February runs through the 29th.
    let leap = month_windows(2024, "2025-01-01");
    assert_eq!(leap[1], ("2024-02-01".into(), "2024-02-29".into()));
    // Mid-year: months that haven't started are skipped; the month
    // containing as_of still runs to its calendar end (a future `until`
    // is harmless — there is nothing there yet).
    let ytd = month_windows(2026, "2026-08-24");
    assert_eq!(ytd.len(), 8);
    assert_eq!(ytd[7], ("2026-08-01".into(), "2026-08-31".into()));
    // A month boundary: on the 1st the new month's window runs.
    assert_eq!(month_windows(2026, "2026-02-01").len(), 2);
    // A future year has no windows at all.
    assert!(month_windows(2027, "2026-08-24").is_empty());
}

#[test]
fn paths_are_year_dir_then_provider() {
    assert_eq!(rel(2026, "schw"), "trades/2026/schw.json");
}

#[test]
fn assemble_stores_the_provider_dto_verbatim_under_its_schema() {
    let snap = assemble(
        "schw",
        2026,
        "2026-08-24",
        &[("brokerage-transaction-list/v1", txn_list())],
        &[],
    );
    assert_eq!(snap["schema"], TRADES_SCHEMA);
    assert_eq!(snap["provider"], "schw");
    assert_eq!(snap["year"], 2026);
    assert_eq!(snap["as_of"], "2026-08-24");
    assert_eq!(
        snap["sources"]["brokerage-transaction-list/v1"]["items"][0]["id"],
        "222"
    );
    // Money survives verbatim as string-decimal — never a float.
    assert_eq!(
        snap["sources"]["brokerage-transaction-list/v1"]["items"][0]["net_amount"]["amount"],
        "40400.00"
    );
}

#[test]
fn provider_trades_lifts_rows_reversed_and_counts_the_rest() {
    let snap = assemble(
        "schw",
        2026,
        "2026-08-24",
        &[("brokerage-transaction-list/v1", txn_list())],
        &[],
    );
    let pt = provider_trades(&snap).expect("a tagged capture lifts");
    assert_eq!(pt.provider, "schw");
    // Two TRADE rows lift; the newest-first feed is reversed so the
    // OPENING (older id) comes first.
    assert_eq!(pt.trades.len(), 2);
    assert_eq!(pt.trades[0].effect, Effect::Opening);
    assert_eq!(pt.trades[0].quantity, 400_000_000);
    assert_eq!(pt.trades[1].effect, Effect::Closing);
    assert_eq!(pt.trades[1].net_amount, Amount::parse("40400.00").unwrap());
    assert!(pt.trades[1].valid);
    // The dividend is a non-trade; the unknown position_effect is malformed.
    assert_eq!(pt.non_trade_rows, 1);
    assert_eq!(pt.malformed_rows, 1);
}

#[test]
fn a_non_capture_json_is_not_lifted() {
    assert!(provider_trades(&json!({ "provider": "schw", "note": "hi" })).is_none());
    assert!(provider_trades(&json!({ "schema": "tax-position/v1", "provider": "x" })).is_none());
}

/// A correctly-tagged capture whose payload sits under a schema this build
/// has no lift for (a future provider, a newer capture shape) must read
/// back LOUD — counted as an unreadable source, not dropped like an
/// impostor file. This is what keeps "add a registry row" from silently
/// zeroing that provider out of the realized figure.
#[test]
fn an_unknown_source_schema_is_counted_not_silently_dropped() {
    let snap = assemble(
        "futurebroker",
        2026,
        "2026-08-24",
        &[(
            "some-newer-transactions/v2",
            json!({ "schema": "some-newer-transactions/v2", "rows": [] }),
        )],
        &[],
    );
    let pt = provider_trades(&snap).expect("a tagged capture always lifts");
    assert_eq!(pt.provider, "futurebroker");
    assert!(pt.trades.is_empty());
    assert_eq!(pt.unreadable_sources, 1);
    // …and the engine names it.
    let r = crate::estimate::realized::compute(&[pt], "2026-12-31");
    assert!(r
        .warnings
        .iter()
        .any(|w| w.code == "realized_unreadable_capture"));
}

/// § 1256 detection end to end over stored captures: a schw OCC index
/// option (padded root) lifts to the canonical key the engine
/// recognizes, an ETF option does not, and NON-trade expiry rows on index
/// options (a schw RECEIVE_AND_DELIVER, an alp OPEXP activity) still
/// reach the detection through the lift's non-trade path.
#[test]
fn section_1256_instruments_are_detected_from_trade_and_non_trade_rows() {
    let schw_row = |symbol: &str, qty: &str, net: &str, effect: &str| {
        json!({ "date": "2026-03-02", "type": "TRADE", "status": "VALID",
                    "symbol": symbol, "quantity": qty, "position_effect": effect,
                    "net_amount": { "amount": net, "currency": "USD" } })
    };
    let schw = assemble(
        "schw",
        2026,
        "2026-08-24",
        &[(
            "brokerage-transaction-list/v1",
            json!({ "schema": "brokerage-transaction-list/v1", "items": [
                    schw_row("SPXW  261218C05000000", "-1", "900.00", "CLOSING"),
                    schw_row("SPXW  261218C05000000", "1", "-400.00", "OPENING"),
                    schw_row("SPY   261218C00500000", "1", "-100.00", "OPENING"),
                    { "date": "2026-02-20", "type": "RECEIVE_AND_DELIVER",
                      "symbol": "XSP   260220P00400000" },
                ] }),
        )],
        &[],
    );
    let alp = assemble(
        "alp",
        2026,
        "2026-08-24",
        &[(
            "transaction-list/v1",
            json!({ "schema": "transaction-list/v1", "items": [
                    { "id": "a9", "activity_type": "OPEXP", "date": "2026-01-16",
                      "symbol": "SPX260116C05000000", "qty": "1" },
                    { "id": "a10", "activity_type": "OPEXP", "date": "2026-01-16",
                      "symbol": "SPXL260116C00100000", "qty": "1" },
                ] }),
        )],
        &[],
    );
    let all: Vec<_> = [alp, schw].iter().filter_map(provider_trades).collect();
    let r = crate::estimate::realized::compute(&all, "2026-09-01");
    let got: Vec<(&str, &str, usize, usize)> = r
        .section_1256
        .instruments
        .iter()
        .map(|i| {
            (
                i.provider.as_str(),
                i.root.as_str(),
                i.trade_rows,
                i.non_trade_rows,
            )
        })
        .collect();
    assert_eq!(
        got,
        vec![
            ("alp", "SPX", 0, 1),
            ("schw", "SPXW", 2, 0),
            ("schw", "XSP", 0, 1)
        ]
    );
    assert_eq!(
        r.section_1256.matched_pl,
        crate::estimate::amount::Amount::parse("500.00").unwrap()
    );
    assert_eq!(
        r.section_1256.open_lots, 0,
        "the SPY lot is an equity option, not § 1256"
    );
    assert!(r.warnings.iter().any(|w| w.code == "realized_section_1256"));
}

/// The wash identities end to end over a stored capture: the lifts'
/// canonical option keys (`ROOT YYYY-MM-DD call|put STRIKE`) are what the
/// engine's identity classes parse. A stock loss followed by a call on
/// it washes under the default reading (Pub 550: "a contract or option
/// to buy"); a call loss followed by another strike's call washes only
/// under the broad one.
#[test]
fn lifted_option_keys_drive_both_wash_identities() {
    use crate::estimate::amount::Amount;
    use crate::estimate::realized::{compute, compute_with, WashIdentity};
    let row = |date: &str, symbol: &str, qty: &str, net: &str, effect: &str| {
        json!({ "date": date, "type": "TRADE", "status": "VALID",
                    "symbol": symbol, "quantity": qty, "position_effect": effect,
                    "net_amount": { "amount": net, "currency": "USD" } })
    };
    // The feed is newest-first; the lift reverses it.
    let schw = assemble(
        "schw",
        2026,
        "2026-06-30",
        &[(
            "brokerage-transaction-list/v1",
            json!({ "schema": "brokerage-transaction-list/v1", "items": [
                    row("2026-05-20", "WSHX  261218C00025000", "1", "-90.00", "OPENING"),
                    row("2026-05-11", "WSHX", "-100", "2000.00", "CLOSING"),
                    row("2026-05-01", "WSHX", "100", "-2300.00", "OPENING"),
                    row("2026-04-20", "WSHY  261218C00055000", "1", "-150.00", "OPENING"),
                    row("2026-04-10", "WSHY  261218C00050000", "-1", "120.00", "CLOSING"),
                    row("2026-04-01", "WSHY  261218C00050000", "1", "-320.00", "OPENING"),
                ] }),
        )],
        &[],
    );
    let all: Vec<_> = [schw].iter().filter_map(provider_trades).collect();
    let money = |s: &str| Amount::parse(s).unwrap();
    // Default: the WSHX stock loss (300) rides into the WSHX call; the
    // WSHY 50-strike loss (200) has no exact replacement.
    let exact = compute(&all, "2026-06-30");
    assert_eq!(exact.wash_sales.disallowed_total, money("300.00"));
    assert_eq!(exact.wash_sales.broad.disallowed_total, money("500.00"));
    // Broad: the 55-strike call replaces the 50-strike one too.
    let broad = compute_with(&all, "2026-06-30", WashIdentity::Broad);
    assert_eq!(broad.wash_sales.disallowed_total, money("500.00"));
    assert_eq!(broad.short_term, Amount::ZERO);
}

/// Month windows lifted into assembly `WindowSpan`s (each fetched on
/// `fetched`) — the shape a real capture records.
fn spans(year: u16, through: &str, fetched: &str) -> Vec<WindowSpan> {
    month_windows(year, through)
        .into_iter()
        .map(|(since, until)| WindowSpan {
            since,
            until,
            fetched: fetched.to_string(),
            warnings: Vec::new(),
        })
        .collect()
}

/// `capture_as_of` is the envelope `as_of` even when completed months
/// were reused from an older read; only a capture with no envelope date
/// falls back to its oldest window read.
#[test]
fn capture_as_of_is_the_envelope_date_not_a_reused_window_read() {
    let source = source_for("schw").unwrap();
    let mut spans = spans(2026, "2026-02-28", "2026-08-24");
    spans[0].fetched = "2026-07-01".into(); // January last fetched weeks ago
    let snap = assemble(
        "schw",
        2026,
        "2026-08-24",
        &[(
            source.commands[0].schema,
            json!({ "schema": source.commands[0].schema, "items": [] }),
        )],
        &spans,
    );
    assert_eq!(
        capture_as_of(&snap).as_deref(),
        Some("2026-08-24"),
        "a reused completed month does not age the capture"
    );
    assert_eq!(
        provider_trades(&snap).unwrap().as_of.as_deref(),
        Some("2026-08-24"),
        "the lifted trades carry their capture's date"
    );
    let mut no_envelope = snap.clone();
    no_envelope.as_object_mut().unwrap().remove("as_of");
    assert_eq!(capture_as_of(&no_envelope).as_deref(), Some("2026-07-01"));
    // No window record (hand-assembled): the envelope as_of.
    let plain = assemble(
        "schw",
        2026,
        "2026-08-01",
        &[(
            source.commands[0].schema,
            json!({ "schema": source.commands[0].schema, "items": [] }),
        )],
        &[],
    );
    assert_eq!(capture_as_of(&plain).as_deref(), Some("2026-08-01"));
}

/// A synthetic rhd two-feed capture: an equity round trip (+248 after
/// fees), a single-leg option round trip (+300), an expired-unclosed
/// short call (+150 unresolved), a roll with no executions (+25 on its
/// new short call, which expires unresolved), a cancelled
/// equity order and a stateless one. All values obvious dummies.
fn rhd_capture() -> Value {
    let equities = json!({
        "schema": "transaction-list/v1",
        "items": [
            { "id": "e3", "date": "2026-03-09T14:00:00Z", "symbol": "XYZR",
              "side": "sell", "cumulative_quantity": "10.00000000",
              "executed_notional": { "amount": "1250.00", "currency": "USD" },
              "fees": { "amount": "1.00", "currency": "USD" }, "state": "filled" },
            { "id": "e2", "date": "2026-03-05", "symbol": "XYZR", "side": "sell",
              "quantity": "5.00000000", "state": "cancelled" },
            { "id": "e1", "date": "2026-03-02", "symbol": "XYZR", "side": "buy",
              "cumulative_quantity": "10.00000000",
              "executed_notional": { "amount": "1000.00", "currency": "USD" },
              "fees": { "amount": "1.00", "currency": "USD" }, "state": "filled" },
            { "id": "e0", "date": "2026-02-27", "symbol": "XYZR", "side": "buy",
              "cumulative_quantity": "1.00000000",
              "executed_notional": { "amount": "100.00", "currency": "USD" } }
        ]
    });
    let options = json!({
        "schema": "option-order-list/v1",
        "items": [
            { "id": "o4", "date": "2026-06-15T10:00:00Z", "symbol": "UND",
              "state": "filled", "direction": "credit", "quantity": "1.00000",
              "processed_premium": { "amount": "25.00", "currency": "USD" },
              "legs": [
                { "side": "buy", "position_effect": "close", "option_type": "call",
                  "strike_price": { "amount": "55.00", "currency": "USD" },
                  "expiration_date": "2026-07-17", "ratio_quantity": 1 },
                { "side": "sell", "position_effect": "open", "option_type": "call",
                  "strike_price": { "amount": "60.00", "currency": "USD" },
                  "expiration_date": "2026-08-21", "ratio_quantity": 1 }
              ] },
            { "id": "o3", "date": "2026-05-10", "symbol": "UND", "state": "filled",
              "direction": "debit", "quantity": "2.00000",
              "processed_premium": { "amount": "-200.00", "currency": "USD" },
              "closing_strategy": "short_call",
              "legs": [
                { "side": "buy", "position_effect": "close", "option_type": "call",
                  "strike_price": { "amount": "100.00", "currency": "USD" },
                  "expiration_date": "2026-09-18", "ratio_quantity": 1 }
              ] },
            { "id": "o2", "date": "2026-05-01", "symbol": "UND", "state": "filled",
              "direction": "credit", "quantity": "2.00000",
              "processed_premium": { "amount": "500.00", "currency": "USD" },
              "opening_strategy": "short_call",
              "legs": [
                { "side": "sell", "position_effect": "open", "option_type": "call",
                  "strike_price": { "amount": "100.00", "currency": "USD" },
                  "expiration_date": "2026-09-18", "ratio_quantity": 1 }
              ] },
            { "id": "o1", "date": "2026-02-01", "symbol": "UND", "state": "filled",
              "direction": "credit", "quantity": "1.00000",
              "processed_premium": { "amount": "150.00", "currency": "USD" },
              "opening_strategy": "short_call",
              "legs": [
                { "side": "sell", "position_effect": "open", "option_type": "call",
                  "strike_price": { "amount": "50.00", "currency": "USD" },
                  "expiration_date": "2026-02-20", "ratio_quantity": 1 }
              ] }
        ]
    });
    assemble(
        "rhd",
        2026,
        "2026-08-24",
        &[
            ("transaction-list/v1", equities),
            ("option-order-list/v1", options),
        ],
        &[],
    )
}

/// Executed equity rows the CLI could not resolve a symbol for are left
/// out of the pairing but never silently: the warning names the
/// provider, their count and their net cash. A cancelled row with no
/// symbol executed nothing and is not counted.
#[test]
fn rhd_rows_without_a_symbol_are_named_with_their_cash() {
    let id = "00000000-0000-4000-8000-000000000001";
    let equities = json!({
        "schema": "transaction-list/v1",
        "items": [
            { "id": "e3", "date": "2026-07-09", "instrument_id": id, "side": "sell",
              "cumulative_quantity": "10.00000000", "state": "filled",
              "executed_notional": { "amount": "1250.00", "currency": "USD" },
              "fees": { "amount": "0.50", "currency": "USD" } },
            { "id": "e2", "date": "2026-07-09", "instrument_id": id, "side": "sell",
              "quantity": "0", "state": "cancelled" },
            { "id": "e1", "date": "2026-07-09", "instrument_id": id, "side": "buy",
              "cumulative_quantity": "10.00000000", "state": "filled",
              "executed_notional": { "amount": "1000.00", "currency": "USD" } },
            { "id": "e0", "date": "2026-03-02", "symbol": "XYZR", "side": "buy",
              "cumulative_quantity": "1.00000000", "state": "filled",
              "executed_notional": { "amount": "100.00", "currency": "USD" } }
        ]
    });
    let snap = assemble(
        "rhd",
        2026,
        "2026-08-24",
        &[("transaction-list/v1", equities)],
        &[],
    );
    let pt = provider_trades(&snap).expect("a tagged capture lifts");
    assert_eq!(pt.trades.len(), 1);
    assert_eq!((pt.malformed_rows, pt.unexecuted_rows), (0, 1));
    assert_eq!(pt.unidentified.rows, 2);
    assert_eq!(pt.unidentified.cash, Amount::parse("249.50").unwrap());
    let r = crate::estimate::realized::compute(&[pt], "2026-08-24");
    let w = r
        .warnings
        .iter()
        .find(|w| w.code == "realized_unidentified_rows")
        .expect("the rows are named");
    assert!(
        w.message.contains("rhd: 2 row(s), net cash $249.50"),
        "{}",
        w.message
    );
    assert!(r
        .warnings
        .iter()
        .all(|w| w.code != "realized_malformed_rows"));
}

/// The rhd equity lift derives its cash flow (unsigned notional signed by
/// side, fees subtracted), applies the state gate, and hands the engine
/// inferable rows — the whole path through `provider_trades` + `compute`.
#[test]
fn rhd_capture_lifts_both_feeds_and_computes_hand_checked_figures() {
    let pt = provider_trades(&rhd_capture()).expect("a tagged capture lifts");
    assert_eq!(pt.provider, "rhd");
    // 2 filled equity rows + 4 option rows, the roll lifting as its two
    // legs: 2 equity + 5 option trades.
    assert_eq!(pt.trades.len(), 7);
    assert_eq!(pt.unexecuted_rows, 1, "the cancelled sell");
    assert_eq!(
        pt.unknown_state_rows, 1,
        "the stateless buy is NOT dropped silently"
    );
    // The roll carries no executions: its premium is apportioned by rule.
    let tally = pt.leg_estimates[&crate::estimate::realized::LegEstimateCause::NoFills];
    assert_eq!(tally.orders, 1, "the roll");
    assert_eq!(tally.premium, Amount::parse("25.00").unwrap());
    assert!(pt.leg_estimate_note.is_some(), "the adapter names its rule");

    let r = crate::estimate::realized::compute(&[pt], "2026-08-24");
    // Equities: −1001 + 1249 = 248; options round trip: +500 − 200 = 300.
    assert_eq!(r.short_term, Amount::parse("548.00").unwrap());
    // The expired short call (+150), and the roll's new short call, which
    // carries the roll's credit (+25) and expired with no event.
    assert_eq!(r.unresolved_options, Amount::parse("175.00").unwrap());
    assert_eq!(r.unresolved_option_lots, 2);
    // The roll's closing leg names a contract this capture never opened:
    // an unmatched close at no cash.
    assert_eq!(r.unmatched_closes, 1);
    assert_eq!(r.excluded_cash_flow, Amount::ZERO);
    assert_eq!(r.open_cost_basis, Amount::ZERO);
    assert_eq!(
        r.sign_violations, 0,
        "derived cash is lift-validated instead"
    );
    let codes: Vec<&str> = r.warnings.iter().map(|w| w.code.as_str()).collect();
    assert!(codes.contains(&"realized_unresolved_options"));
    assert!(codes.contains(&"realized_unknown_state"));
    assert!(codes.contains(&"realized_option_legs_estimated"));
    // The ADAPTER names the provider-specific gap; it rides the engine's
    // data-worded warning through the caveat channel.
    let unresolved = r
        .warnings
        .iter()
        .find(|w| w.code == "realized_unresolved_options")
        .unwrap();
    assert!(
        unresolved
            .message
            .contains("predates its option-event-list/v1 feed"),
        "{}",
        unresolved.message
    );
}

/// The three rhd feeds end to end (P61): a covered call written against
/// shares bought through the equity feed, then assigned, and a long put
/// that expired — both seen only by the events feed. 100 shares for
/// 4,000; a call written for 150; assigned at 45 for 4,499.95 (net of
/// fees) → +649.95. A put bought for 60 and expired → −60. Total
/// +589.95, nothing open, nothing unresolved, and the Form 8949 rows
/// reconcile with the engine to the cent.
#[test]
fn rhd_option_events_resolve_through_the_capture_and_the_8949_rows() {
    let money = |a: &str| json!({ "amount": a, "currency": "USD" });
    let equities = json!({ "schema": "transaction-list/v1", "items": [
            { "id": "e1", "date": "2026-01-10", "symbol": "UND", "side": "buy",
              "state": "filled", "cumulative_quantity": "100.00000000",
              "executed_notional": money("4000.00") }
        ] });
    let leg = |side: &str, opt_type: &str, strike: &str| {
        json!({ "side": side, "position_effect": "open", "option_type": opt_type,
                    "strike_price": money(strike), "expiration_date": "2026-04-17",
                    "ratio_quantity": 1 })
    };
    let options = json!({ "schema": "option-order-list/v1", "items": [
            { "id": "o2", "date": "2026-02-03", "symbol": "UND", "state": "filled",
              "direction": "debit", "quantity": "1", "processed_premium": money("-60.00"),
              "legs": [leg("buy", "put", "25.00")] },
            { "id": "o1", "date": "2026-02-02", "symbol": "UND", "state": "filled",
              "direction": "credit", "quantity": "1", "processed_premium": money("150.00"),
              "legs": [leg("sell", "call", "45.00")] }
        ] });
    let event = |id: &str, kind: &str, opt_type: &str, strike: &str| {
        json!({ "id": id, "date": "2026-04-17", "event_type": kind,
                    "state": "confirmed", "symbol": "UND", "option_type": opt_type,
                    "strike_price": money(strike), "expiration_date": "2026-04-17",
                    "quantity": "1", "deliveries": [] })
    };
    let mut assignment = event("v2", "assignment", "call", "45.00");
    assignment["direction"] = json!("credit");
    assignment["cash_amount"] = money("4499.95");
    assignment["deliveries"] = json!([
        { "symbol": "UND", "side": "sell", "quantity": "100", "price": money("45.00") }
    ]);
    let mut expiration = event("v1", "expiration", "put", "25.00");
    expiration["cash_amount"] = money("0.00");
    let events = json!({ "schema": "option-event-list/v1",
                             "items": [assignment, expiration] });
    let capture = assemble(
        "rhd",
        2026,
        "2026-08-24",
        &[
            ("transaction-list/v1", equities),
            ("option-order-list/v1", options),
            ("option-event-list/v1", events),
            (
                RHD_ACATS_SCHEMA,
                json!({ "schema": RHD_ACATS_SCHEMA, "items": [] }),
            ),
            (
                RHD_SPLITS_SCHEMA,
                json!({ "schema": RHD_SPLITS_SCHEMA, "items": [] }),
            ),
        ],
        &[],
    );
    let pt = provider_trades(&capture).expect("a tagged capture lifts");
    assert_eq!(pt.malformed_rows, 0);
    assert_eq!(pt.trades.len(), 5);
    assert!(pt.caveat.is_none(), "every registered feed is present");
    let book = crate::export::rows::build(&[pt], "2026-08-24");
    let r = &book.realized;
    assert_eq!(r.short_term, Amount::parse("589.95").unwrap());
    assert_eq!(r.unresolved_option_lots, 0);
    assert!(r.open_lots.is_empty(), "{:?}", r.open_lots);
    assert!(book.agrees(), "{}", book.reconciliation());
    assert_eq!(book.rows.len(), 2);
    assert_eq!(book.rows_gain, Amount::parse("589.95").unwrap());
    let shares = book.rows.iter().find(|row| row.symbol == "UND").unwrap();
    assert_eq!(shares.proceeds, Amount::parse("4649.95").unwrap());
    assert_eq!(shares.basis, Amount::parse("4000.00").unwrap());
    let put = book.rows.iter().find(|row| row.symbol != "UND").unwrap();
    assert_eq!(put.sold, "2026-04-17", "expired on its expiry date");
    assert_eq!(put.proceeds, Amount::ZERO);
    assert_eq!(put.basis, Amount::parse("60.00").unwrap());
}

/// Same-day round trips whose feed lists the close as the older row
/// (rhd rows are date-only): each close waits for its opening, so the
/// written call and the stock leave no lot open and no close unmatched.
#[test]
fn rhd_same_day_closes_listed_first_still_pair() {
    let leg = |side: &str, effect: &str| {
        json!([{ "side": side, "position_effect": effect, "option_type": "call",
                     "strike_price": { "amount": "10.00", "currency": "USD" },
                     "expiration_date": "2026-12-18", "ratio_quantity": 1 }])
    };
    // Newest first, so the reversed feed replays the close first.
    let options = json!({ "schema": "option-order-list/v1", "items": [
            { "id": "o1", "date": "2026-05-01", "symbol": "UND", "state": "filled",
              "direction": "credit", "quantity": "1.00000",
              "processed_premium": { "amount": "90.00", "currency": "USD" },
              "legs": leg("sell", "open") },
            { "id": "o2", "date": "2026-05-01", "symbol": "UND", "state": "filled",
              "direction": "debit", "quantity": "1.00000",
              "processed_premium": { "amount": "-30.00", "currency": "USD" },
              "legs": leg("buy", "close") }
        ] });
    let equities = json!({ "schema": "transaction-list/v1", "items": [
            { "id": "e1", "date": "2026-05-01", "symbol": "XYZR", "side": "buy",
              "cumulative_quantity": "10.00000000", "state": "filled",
              "executed_notional": { "amount": "1000.00", "currency": "USD" } },
            { "id": "e2", "date": "2026-05-01", "symbol": "XYZR", "side": "sell",
              "cumulative_quantity": "10.00000000", "state": "filled",
              "executed_notional": { "amount": "1040.00", "currency": "USD" } }
        ] });
    let snap = assemble(
        "rhd",
        2026,
        "2026-08-24",
        &[
            ("transaction-list/v1", equities),
            ("option-order-list/v1", options),
        ],
        &[],
    );
    let pt = provider_trades(&snap).expect("a tagged capture lifts");
    let r = crate::estimate::realized::compute(&[pt], "2026-08-24");
    assert_eq!(r.unmatched_closes, 0);
    assert!(r.open_lots.is_empty(), "{:?}", r.open_lots);
    assert_eq!(r.short_term, Amount::parse("100.00").unwrap(), "60 + 40");
    let shorts: Vec<bool> = r.pairs.iter().map(|p| p.short_sale).collect();
    assert_eq!(shorts.iter().filter(|s| **s).count(), 1, "only the call");
}

/// A covered call rolled out a month and then assigned, end to end
/// through all three rhd feeds: 100 shares for 4,000; a call written for
/// 150; rolled by one order that buys it back at 0.90 (−90) and writes
/// the next month's at 2.10 (+210); the new call assigned for 4,499.95.
/// Old call +60; the new call's 210 joins the shares' amount realized,
/// +709.95. The year realizes +769.95, exactly its net trading cash, so
/// the flat-account check is silent, and the Form 8949 rows reconcile to
/// the cent. Without the executions the rule splits the roll differently
/// (the old call closes at no cash, the new one carries the +120), the
/// year's total is the same, and the estimate is named.
#[test]
fn an_rhd_roll_resolves_per_leg_through_the_8949_rows() {
    use crate::estimate::realized::{
        GapCause, HistoryGap, Holdings, LotHistory, NextYear, UnverifiedReason,
    };
    let money = |a: &str| json!({ "amount": a, "currency": "USD" });
    let leg = |side: &str, effect: &str, expiry: &str, fill: Option<&str>| {
        let mut leg = json!({ "side": side, "position_effect": effect,
                "option_type": "call", "strike_price": money("45.00"),
                "expiration_date": expiry, "ratio_quantity": 1 });
        if let Some(price) = fill {
            leg["executions"] = json!([{ "price": money(price), "quantity": "1",
                    "settlement_date": "2026-04-13", "timestamp": "2026-04-10T15:00:00Z" }]);
        }
        leg
    };
    let capture = |executions: bool| {
        let fill = |p: &'static str| executions.then_some(p);
        let options = json!({ "schema": "option-order-list/v1", "items": [
                { "id": "o2", "date": "2026-04-10T15:00:00Z", "symbol": "UND",
                  "state": "filled", "direction": "credit", "quantity": "1",
                  "processed_premium": money("120.00"),
                  "legs": [leg("buy", "close", "2026-04-17", fill("0.90")),
                           leg("sell", "open", "2026-05-15", fill("2.10"))] },
                { "id": "o1", "date": "2026-02-02", "symbol": "UND", "state": "filled",
                  "direction": "credit", "quantity": "1", "processed_premium": money("150.00"),
                  "legs": [leg("sell", "open", "2026-04-17", None)] }
            ] });
        let equities = json!({ "schema": "transaction-list/v1", "items": [
                { "id": "e1", "date": "2026-01-10", "symbol": "UND", "side": "buy",
                  "state": "filled", "cumulative_quantity": "100.00000000",
                  "executed_notional": money("4000.00") }
            ] });
        let events = json!({ "schema": "option-event-list/v1", "items": [
                { "id": "v1", "date": "2026-05-15", "event_type": "assignment",
                  "state": "confirmed", "symbol": "UND", "option_type": "call",
                  "strike_price": money("45.00"), "expiration_date": "2026-05-15",
                  "quantity": "1", "direction": "credit", "cash_amount": money("4499.95"),
                  "deliveries": [{ "symbol": "UND", "side": "sell", "quantity": "100",
                                   "price": money("45.00") }] }
            ] });
        let snap = assemble(
            "rhd",
            2026,
            "2026-08-24",
            &[
                ("transaction-list/v1", equities),
                ("option-order-list/v1", options),
                ("option-event-list/v1", events),
            ],
            &[],
        );
        let mut pt = provider_trades(&snap).expect("a tagged capture lifts");
        // The first capture this provider has: nothing to carry in.
        pt.history = Some(LotHistory {
            year: 2026,
            earlier: Vec::new(),
            gap: HistoryGap {
                year: 2025,
                cause: GapCause::Missing,
            },
            later: Vec::new(),
            next_year: NextYear::Missing,
            holdings: Holdings::Unverified(UnverifiedReason::NoCapture),
            feed_gaps: Vec::new(),
            earlier_wash_only: Vec::new(),
            later_wash_only: Vec::new(),
        });
        pt
    };
    let book = crate::export::rows::build(&[capture(true)], "2026-08-24");
    let r = &book.realized;
    assert!(book.agrees(), "{}", book.reconciliation());
    assert_eq!(r.short_term, Amount::parse("769.95").unwrap());
    assert_eq!(book.rows_gain, r.short_term, "the rows sum to the cent");
    assert_eq!((r.unresolved_option_lots, r.unmatched_closes), (0, 0));
    assert!(r.open_lots.is_empty(), "{:?}", r.open_lots);
    let check = r.history[0].cash_check.expect("flat at both ends");
    assert_eq!(check.net_cash, Amount::parse("769.95").unwrap());
    assert_eq!(check.difference(), Amount::ZERO);
    let codes: Vec<&str> = r.warnings.iter().map(|w| w.code.as_str()).collect();
    assert!(!codes.contains(&"realized_cash_check"), "{codes:?}");
    assert!(!codes.contains(&"realized_option_legs_estimated"));
    assert_eq!(book.rows.len(), 2);
    let old = book
        .rows
        .iter()
        .find(|row| row.symbol != "UND")
        .expect("the rolled-from call");
    assert_eq!(
        (old.proceeds, old.basis),
        (
            Amount::parse("150.00").unwrap(),
            Amount::parse("90.00").unwrap()
        ),
        "a short sale: written for 150, bought back for 90"
    );
    let shares = book.rows.iter().find(|row| row.symbol == "UND").unwrap();
    assert_eq!(shares.proceeds, Amount::parse("4709.95").unwrap());

    let book = crate::export::rows::build(&[capture(false)], "2026-08-24");
    let r = &book.realized;
    assert!(book.agrees(), "{}", book.reconciliation());
    assert_eq!(r.short_term, Amount::parse("769.95").unwrap());
    assert_eq!(book.rows_gain, r.short_term);
    let old = book.rows.iter().find(|row| row.symbol != "UND").unwrap();
    assert_eq!(old.basis, Amount::ZERO, "the rule closes it at no cash");
    let shares = book.rows.iter().find(|row| row.symbol == "UND").unwrap();
    assert_eq!(shares.proceeds, Amount::parse("4619.95").unwrap());
    let codes: Vec<&str> = r.warnings.iter().map(|w| w.code.as_str()).collect();
    assert!(codes.contains(&"realized_option_legs_estimated"));
    assert!(!codes.contains(&"realized_cash_check"));
}

/// The ACATS round trip through both captures: alp's activities hold
/// the buy, the ACATS share leg out, its cash leg and the outgoing
/// fee; rhd's every-account read holds the sale in a second individual
/// account (no ACATS record on the Robinhood side) and an IRA's trades.
/// The sale pairs against alp's basis and date, the fee is named and in
/// no figure, the IRA rows are left out, and the Form 8949 rows
/// reconcile.
#[test]
fn an_acats_move_from_alp_to_a_second_rhd_account_keeps_its_basis() {
    let money = |a: &str| json!({ "amount": a, "currency": "USD" });
    let alp = assemble(
        "alp",
        2026,
        "2026-10-01",
        &[(
            "transaction-list/v1",
            json!({ "schema": "transaction-list/v1", "items": [
                { "id": "a4", "activity_type": "FEE", "activity_sub_type": "ACATSOUT",
                  "date": "2026-09-18", "net_amount": "-25", "status": "executed" },
                { "id": "a3", "activity_type": "ACATC", "date": "2026-09-18",
                  "net_amount": "-10.00", "status": "executed" },
                { "id": "a2", "activity_type": "ACATS", "date": "2026-09-18",
                  "symbol": "SAMPL", "qty": "-10", "price": "130.00",
                  "net_amount": "0", "status": "executed" },
                { "id": "a1", "activity_type": "FILL", "transaction_time":
                  "2026-08-03T14:30:00Z", "type": "fill", "symbol": "SAMPL",
                  "side": "buy", "qty": "10", "price": "100.00" }
            ]}),
        )],
        &[],
    );
    let tagged = |row: Value, number: &str, kind: &str, default: bool| {
        let mut row = row;
        row["account_number"] = json!(number);
        row["account_kind"] = json!(kind);
        if default {
            row["account_default"] = json!(true);
        }
        row
    };
    let order = |id: &str, date: &str, symbol: &str, side: &str, notional: &str| {
        json!({ "id": id, "date": date, "symbol": symbol, "side": side,
                    "quantity": "10", "state": "filled",
                    "executed_notional": money(notional), "fees": money("0.00") })
    };
    // An IRA order with no state: it may be a purchase that washes a loss,
    // so it is counted, never dropped.
    let mut odd = order("r0", "2026-07-03", "OTHER", "buy", "100.00");
    odd.as_object_mut().unwrap().remove("state");
    // An IRA order of no quantity does not read, and one with no symbol
    // names no security: both counted, with the latter's cash.
    let mut empty = order("r5", "2026-07-04", "OTHER", "buy", "100.00");
    empty["quantity"] = json!("0");
    let nameless = order("r6", "2026-07-05", "", "buy", "250.00");
    let rhd = assemble(
        "rhd",
        2026,
        "2026-10-01",
        &[
            (
                "transaction-list/v1",
                json!({ "schema": "transaction-list/v1", "items": [
                    tagged(order("r3", "2026-09-21", "SAMPL", "sell", "1500.00"),
                           "SAMPLE02", "individual", false),
                    tagged(order("r2", "2026-07-02", "OTHER", "sell", "900.00"),
                           "SAMPLE03", "ira_roth", false),
                    tagged(order("r1", "2026-07-01", "OTHER", "buy", "800.00"),
                           "SAMPLE03", "ira_roth", false),
                    tagged(odd, "SAMPLE03", "ira_roth", false),
                    tagged(empty, "SAMPLE03", "ira_roth", false),
                    tagged(nameless, "SAMPLE03", "ira_roth", false)
                ]}),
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
                RHD_ACATS_SCHEMA,
                json!({ "schema": RHD_ACATS_SCHEMA, "items": [] }),
            ),
        ],
        &[],
    );
    let alp = provider_trades(&alp).expect("lifts");
    assert_eq!(alp.transfer_fees.len(), 1);
    assert_eq!(alp.transfer_fees[0].amount, Amount::parse("25.00").unwrap());
    let rhd = provider_trades(&rhd).expect("lifts");
    assert_eq!(rhd.sheltered_rows.get("ira_roth"), Some(&5));
    assert_eq!(rhd.unknown_state_rows, 1);
    assert_eq!(rhd.malformed_rows, 1);
    assert_eq!(rhd.unidentified.rows, 1);
    assert_eq!(rhd.unidentified.cash, Amount::parse("-250.00").unwrap());
    assert_eq!(rhd.trades.len(), 1);
    assert_eq!(rhd.trades[0].account.as_deref(), Some("SAMPLE02"));
    // The IRA's trades realize nothing here but stay for the wash-sale
    // look-back (Rev. Rul. 2008-5).
    let kept: Vec<(&str, bool)> = rhd
        .wash_only
        .iter()
        .map(|w| (w.trade.symbol.as_str(), w.retirement))
        .collect();
    assert_eq!(kept, [("OTHER", true), ("OTHER", true)]);
    let sources = [alp, rhd];
    let book = crate::export::rows::build(&sources, "2026-10-01");
    let r = &book.realized;
    assert_eq!(r.pairs.len(), 1, "{:?}", r.pairs);
    assert_eq!(r.pairs[0].provider, "rhd:SAMPLE02");
    assert_eq!(r.pairs[0].opened, "2026-08-03");
    assert_eq!(r.short_term, Amount::parse("500.00").unwrap());
    assert_eq!(r.unmatched_closes, 0);
    assert_eq!(
        r.transfers[0].found,
        crate::estimate::realized::TransferFound::Inferred
    );
    let codes: Vec<&str> = r.warnings.iter().map(|w| w.code.as_str()).collect();
    assert!(codes.contains(&"realized_transfer_fees"), "{codes:?}");
    // The IRA's rows are applied to the wash pass, so they are named in
    // its warning, not as rows it could not apply.
    assert!(!codes.contains(&"realized_sheltered_accounts"), "{codes:?}");
    let wash = r
        .warnings
        .iter()
        .find(|w| w.code == "realized_wash_sales")
        .expect("the wash scope");
    assert!(wash.message.contains("ira_roth: 5"), "{}", wash.message);
    assert!(!codes.contains(&"realized_cash_check"), "{:?}", r.warnings);
    assert!(book.agrees(), "{}", book.reconciliation());
    assert_eq!(book.rows.len(), 1);
    assert_eq!(book.rows[0].basis, Amount::parse("1000.00").unwrap());
}

/// The 529 plan's capture (tests/fixtures/brokerage/fpp-transactions.json)
/// keeps every row and books none: its trades realize nothing
/// (§ 529(c)(1)) and its purchases are no wash replacement. With the
/// plan's monthly buys retargeted to the symbol a taxable account sells
/// at a loss, inside the 61-day window, the loss stands.
#[test]
fn a_529_purchase_books_nothing_and_washes_no_taxable_loss() {
    let capture = |provider: &str, dto: Value| {
        assemble(
            provider,
            2026,
            "2026-10-01",
            &[("brokerage-transaction-list/v1", dto)],
            &[],
        )
    };
    let src = source_for("fpp").expect("fpp is a trade source");
    let argv = (src.commands[0].command)("2026-01-01", "2026-10-01").join(" ");
    assert_eq!(
        argv, "transactions list --since 2026-01-01 --until 2026-10-01 --json",
        "every row: fpp's --type vocabulary is its own"
    );
    let mut plan: Value = serde_json::from_str(include_str!(
        "../../tests/fixtures/brokerage/fpp-transactions.json"
    ))
    .unwrap();
    let rows = plan["items"].as_array().unwrap().len();
    for row in plan["items"].as_array_mut().unwrap() {
        if row["type"] == "TRADE" {
            row["symbol"] = json!("SAMPL");
            row["items"][0]["symbol"] = json!("SAMPL");
        }
    }
    let fpp = provider_trades(&capture("fpp", plan)).expect("lifts");
    assert!(fpp.trades.is_empty() && fpp.wash_only.is_empty());
    assert_eq!(fpp.education_rows.get("529"), Some(&rows));
    assert!(fpp.sheltered_rows.is_empty() && fpp.unstamped_rows.is_empty());

    // fid's taxable SAMPL lot (10 @ 60, 2026-03-02) sold at 45 on
    // 2026-08-20, a 150.00 loss, with the plan buying "SAMPL" on
    // 2026-08-08 and 2026-09-08. fid's own Roth buy of SAMPL is dropped,
    // so only the 529's purchases sit in the window.
    let mut taxable: Value = serde_json::from_str(include_str!(
        "../../tests/fixtures/brokerage/fid-trades.json"
    ))
    .unwrap();
    let items = taxable["items"].as_array_mut().unwrap();
    items.retain(|r| r["id"] != "fid-t4");
    let mut sale = items.iter().find(|r| r["id"] == "fid-t3").cloned().unwrap();
    sale["id"] = json!("fid-t5");
    sale["date"] = json!("2026-08-20");
    sale["symbol"] = json!("SAMPL");
    sale["quantity"] = json!("-10");
    sale["price"] = json!("45");
    sale["net_amount"]["amount"] = json!("450.00");
    sale["items"][0]["symbol"] = json!("SAMPL");
    sale["items"][0]["amount"] = json!("-10");
    sale["items"][0]["price"] = json!("45");
    items.insert(0, sale);
    let fid = provider_trades(&capture("fid", taxable)).expect("lifts");

    let book = crate::export::rows::build(&[fid, fpp], "2026-10-01");
    let r = &book.realized;
    // EXAMP's 50.00 gain and SAMPL's 150.00 loss, nothing disallowed.
    assert_eq!(r.short_term, Amount::parse("-100.00").unwrap());
    assert_eq!(r.wash_sales.disallowed_total, Amount::ZERO);
    assert_eq!(r.education_rows.get("529"), Some(&rows));
    let education = r
        .warnings
        .iter()
        .find(|w| w.code == "realized_education_accounts")
        .expect("the 529 rows are named");
    assert!(
        education.message.contains("529: 20"),
        "{}",
        education.message
    );
    assert!(
        education.message.contains("§ 529(c)(1)"),
        "{}",
        education.message
    );
}

/// An option event joins the share leg that moved 100 shares a
/// contract; with one candidate that day it joins that one (an adjusted
/// contract delivers another number); among several it joins none, so
/// the event closes at its own cash and each leg stays a plain trade.
#[test]
fn an_option_event_joins_its_share_leg_only_when_it_is_unambiguous() {
    // The lifts hand the join the canonical contract key; a raw OCC
    // symbol reads the same.
    for symbol in ["SAMPL 2026-03-20 call 55.00", "SAMPL 260320C00055000"] {
        joins_by_direction_and_strike(symbol);
    }
}

fn joins_by_direction_and_strike(symbol: &str) {
    use crate::estimate::realized::{parse_qty, CashSigning, Trade};
    let trade = |date: &str, symbol: &str, qty: &str, net: &str, effect: Effect| Trade {
        date: date.into(),
        time: None,
        symbol: symbol.into(),
        quantity: parse_qty(qty).unwrap(),
        net_amount: Amount::parse(net).unwrap(),
        effect,
        valid: true,
        expires: None,
        signing: CashSigning::Raw,
        delivery: None,
        account: None,
        transfer: None,
        split: None,
        restated: None,
        lot: None,
    };
    let event = || {
        let mut t = trade("2026-03-20", symbol, "1", "0", Effect::Closing);
        t.account = Some("1111".into());
        t
    };
    let leg = |qty: &str, cash: &str| {
        let mut t = trade("2026-03-20", "SAMPL", qty, cash, Effect::Closing);
        t.account = Some("1111".into());
        t
    };
    let join = |legs: &[(&str, &str)]| {
        let mut rows = vec![event()];
        rows.extend(legs.iter().map(|(q, c)| leg(q, c)));
        let share_legs: Vec<usize> = (1..rows.len()).collect();
        let unjoined = join_option_events(&mut rows, &[0], &share_legs);
        (rows, unjoined)
    };
    let (rows, unjoined) = join(&[("-50", "2750.00"), ("-100", "5500.00")]);
    assert_eq!((rows.len(), unjoined), (2, 0), "the 100-share leg joined");
    assert_eq!(rows[0].delivery.as_ref().unwrap().quantity, -100_000_000);
    let (rows, _) = join(&[("-120", "6600.00")]);
    assert_eq!(rows[0].delivery.as_ref().unwrap().quantity, -120_000_000);
    let (rows, unjoined) = join(&[("-50", "2750.00"), ("-70", "3850.00")]);
    assert_eq!((rows.len(), unjoined), (3, 1), "no pick among several");
    assert!(rows[0].delivery.is_none());
    let (rows, unjoined) = join(&[]);
    assert!(rows[0].delivery.is_none(), "no share leg: the event alone");
    assert_eq!(unjoined, 1);
    // Two 100-share legs that day (another series assigned too): the one
    // priced at this contract's 55 strike, wherever it sits in the feed.
    let (rows, _) = join(&[("-100", "6000.00"), ("-100", "5499.90")]);
    let joined = rows[0].delivery.as_ref().unwrap();
    assert_eq!(joined.net_amount, Amount::parse("5499.90").unwrap());
    // A call assigned delivers shares: a purchase of 100 that day (a put
    // assigned on the same underlying) is not its leg.
    let (rows, unjoined) = join(&[("100", "-5000.00"), ("-100", "5500.00")]);
    assert_eq!(unjoined, 0);
    assert_eq!(rows[0].delivery.as_ref().unwrap().quantity, -100_000_000);
    let (rows, unjoined) = join(&[("100", "-5500.00")]);
    assert!(rows[0].delivery.is_none(), "the wrong way: none");
    assert_eq!(unjoined, 1);
    // Several alike with none near the strike, or two equally near: none.
    let (_, unjoined) = join(&[("-100", "7000.00"), ("-100", "8000.00")]);
    assert_eq!(unjoined, 1, "none within 1% of 5,500.00");
    let (_, unjoined) = join(&[("-100", "5500.00"), ("-100", "5500.00")]);
    assert_eq!(unjoined, 1, "a tie is no pick");
}

/// etrd's reverse split as E*TRADE posts it: the old shares out with no
/// symbol and no ratio, the new whole shares in, and the cash in lieu two
/// days later under the same action id. The ratio is derived (1 for 40),
/// the cash sells the quarter share, and the expired call keeps its
/// premium: realized equals the account's trading cash.
#[test]
fn an_etrd_reverse_split_with_its_cash_days_later_reconciles() {
    use crate::estimate::realized::compute;
    let snap = assemble(
        "etrd",
        2026,
        "2026-12-01",
        &[(
            "brokerage-transaction-list/v1",
            serde_json::from_str(include_str!(
                "../../tests/fixtures/brokerage/etrd-trades-reverse-split.json"
            ))
            .unwrap(),
        )],
        &[],
    );
    let etrd = provider_trades(&snap).expect("lifts");
    assert_eq!(etrd.malformed_rows, 0);
    assert!(etrd.caveat.is_none(), "{:?}", etrd.caveat);
    let r = compute(&[etrd], "2026-12-31");
    // 1,020.00 + 3.00 − 2,550.37, and the call's 150.00.
    assert_eq!(r.short_term, Amount::parse("-1377.37").unwrap());
    assert!(r.open_lots.is_empty(), "{:?}", r.open_lots);
    assert_eq!(r.unresolved_option_lots, 0);
    let split = &r.splits[0];
    assert_eq!(split.date, "2026-06-08");
    assert!(split.derived);
    assert_eq!(split.ratio, crate::estimate::realized::Ratio::of(1, 40));
    assert_eq!(split.fraction, 250_000);
    assert!(split.problems.is_empty(), "{:?}", split.problems);
    let codes: Vec<&str> = r.warnings.iter().map(|w| w.code.as_str()).collect();
    for quiet in [
        "realized_cash_check",
        "realized_unresolved_options",
        "realized_splits",
        "realized_unmatched_closes",
    ] {
        assert!(!codes.contains(&quiet), "{quiet}: {:?}", r.warnings);
    }
}

/// A Robinhood forward split read through rhd's splits feed: 2.5
/// shares bought, split 4 for 1, and all 10 sold. The split restates
/// the buy as 10 shares at the same cost, so realized is the trading
/// cash, with no phantom short and no warning. The other account's
/// split restates only its own lot, which stays open at 4 shares.
#[test]
fn an_rhd_split_restates_each_accounts_lots_by_its_ratio() {
    use crate::estimate::realized::compute;
    let money = |a: &str| json!({ "amount": a, "currency": "USD" });
    let tag = |mut row: Value, account: &str| {
        row["account_number"] = json!(account);
        row["account_kind"] = json!("individual");
        if account == "SAMPLE01" {
            row["account_default"] = json!(true);
        }
        row
    };
    let order = |id: &str, date: &str, side: &str, qty: &str, cash: &str, account: &str| {
        tag(
            json!({ "id": id, "date": date, "symbol": "SAMPL", "side": side,
                    "state": "filled", "cumulative_quantity": qty,
                    "executed_notional": money(cash) }),
            account,
        )
    };
    let equities = json!({ "schema": "transaction-list/v1", "items": [
        order("e1", "2026-03-02", "buy", "2.50000000", "1000.00", "SAMPLE01"),
        order("e2", "2026-03-02", "buy", "1.00000000", "400.00", "SAMPLE02"),
        order("e3", "2026-07-01", "sell", "10.00000000", "1200.00", "SAMPLE01"),
    ] });
    let split = |id: &str, old: &str, new: &str, account: &str| {
        tag(
            json!({ "id": id, "date": "2026-05-14", "state": "paid",
                    "direction": "forward", "split_ratio": { "new": "4", "old": "1" },
                    "corporate_action_id": "00000000-0000-4000-8000-0000000000f5",
                    "symbol": "SAMPL",
                    "instrument_id": "00000000-0000-4000-8000-000000000001",
                    "old_shares": old, "new_shares": new,
                    "fractional_remainder": "0" }),
            account,
        )
    };
    let splits = json!({ "schema": RHD_SPLITS_SCHEMA, "items": [
        split("p1", "2.5", "10", "SAMPLE01"),
        split("p2", "1", "4", "SAMPLE02"),
    ] });
    let empty = |schema: &str| json!({ "schema": schema, "items": [] });
    let capture = assemble(
        "rhd",
        2026,
        "2026-12-01",
        &[
            ("transaction-list/v1", equities),
            ("option-order-list/v1", empty("option-order-list/v1")),
            ("option-event-list/v1", empty("option-event-list/v1")),
            (RHD_ACATS_SCHEMA, empty(RHD_ACATS_SCHEMA)),
            (RHD_SPLITS_SCHEMA, splits),
        ],
        &[],
    );
    let pt = provider_trades(&capture).expect("a tagged capture lifts");
    assert_eq!(pt.malformed_rows, 0);
    assert!(pt.caveat.is_none(), "{:?}", pt.caveat);
    let r = compute(&[pt], "2026-12-31");
    assert_eq!(r.short_term, Amount::parse("200.00").unwrap());
    assert!(r.phantom_lots.is_empty(), "{:?}", r.phantom_lots);
    assert_eq!(r.open_lots.len(), 1, "{:?}", r.open_lots);
    assert_eq!(r.splits.len(), 2);
    for split in &r.splits {
        assert_eq!(split.ratio, crate::estimate::realized::Ratio::of(4, 1));
        assert!(!split.derived, "the row states it");
        assert!(split.problems.is_empty(), "{:?}", split.problems);
    }
    let codes: Vec<&str> = r.warnings.iter().map(|w| w.code.as_str()).collect();
    for quiet in [
        "realized_cash_check",
        "realized_splits",
        "realized_phantom_lots",
        "realized_unmatched_closes",
    ] {
        assert!(!codes.contains(&quiet), "{quiet}: {:?}", r.warnings);
    }
}

/// A delivery row a CLI did not class in the family's words: none, or
/// a broker's own wording for an option event (an etrd before 0.2.0).
/// Other deliveries a CLI names (fid's `merger`, `redemption`) are not.
#[test]
fn an_option_event_in_a_brokers_own_words_is_unclassed() {
    for (activity, unclassed) in [
        (None, true),
        (Some("Option Expired"), true),
        (Some("Option Assigned"), true),
        (Some("Exercised"), true),
        (Some("expiration"), false),
        (Some("assignment"), false),
        (Some("exercise"), false),
        (Some("split"), false),
        (Some("merger"), false),
        (Some("redemption"), false),
    ] {
        assert_eq!(unclassed_delivery(activity), unclassed, "{activity:?}");
    }
}

/// A capture taken at an older shape of a feed (fid's TRADE-only read,
/// before revision 1 added its deliveries) is named, not read as a year
/// in which nothing was delivered; and delivery rows a CLI did not class
/// are named.
#[test]
fn a_capture_from_before_the_deliveries_read_says_so() {
    let mut snap = assemble(
        "fid",
        2026,
        "2026-12-01",
        &[(
            "brokerage-transaction-list/v1",
            serde_json::from_str(include_str!(
                "../../tests/fixtures/brokerage/fid-trades-reverse-split.json"
            ))
            .unwrap(),
        )],
        &[],
    );
    let current = provider_trades(&snap).unwrap();
    assert!(
        current.missing_feeds.is_empty(),
        "{:?}",
        current.missing_feeds
    );
    snap.as_object_mut().unwrap().remove("revisions");
    let old = provider_trades(&snap).unwrap();
    assert_eq!(
        old.missing_feeds,
        ["brokerage-transaction-list/v1 (revision 1)"]
    );
    assert!(
        old.caveat
            .as_deref()
            .is_some_and(|c| c.contains("older shape")
                && c.contains("tax pull --year 2026 --only trades --provider fid --force")),
        "{:?}",
        old.caveat
    );
    // A fid from before the corporate-action words: its delivery rows
    // carry no `activity_type`, and the capture says so.
    let mut items: Vec<Value> = snap["sources"]["brokerage-transaction-list/v1"]["items"]
        .as_array()
        .unwrap()
        .clone();
    for row in &mut items {
        if row["type"] == "RECEIVE_AND_DELIVER" {
            row.as_object_mut().unwrap().remove("activity_type");
        }
    }
    snap["sources"]["brokerage-transaction-list/v1"]["items"] = Value::Array(items);
    let skewed = provider_trades(&snap).unwrap();
    assert!(
        skewed
            .caveat
            .as_deref()
            .is_some_and(|c| c.contains("carry no `activity_type`")),
        "{:?}",
        skewed.caveat
    );
}

/// A fid account whose year holds a reverse split, two short calls that
/// expired and an assigned call (tests/fixtures/brokerage/
/// fid-trades-reverse-split.json): the split rescales the lots and sells
/// the half share for its cash, the expiries keep their premium as gain,
/// the assignment moves its premium into the shares' sale, and the
/// figure equals the account's net trading cash, so neither the cash
/// check nor the unresolved-options warning has anything to say.
#[test]
fn a_reverse_split_expiries_and_an_assignment_reconcile_to_the_trading_cash() {
    use crate::estimate::realized::{
        compute, GapCause, HeldBook, HistoryGap, Holdings, LotHistory, NextYear,
    };
    use std::collections::{BTreeMap, BTreeSet};
    let snap = assemble(
        "fid",
        2026,
        "2026-12-01",
        &[(
            "brokerage-transaction-list/v1",
            serde_json::from_str(include_str!(
                "../../tests/fixtures/brokerage/fid-trades-reverse-split.json"
            ))
            .unwrap(),
        )],
        &[],
    );
    let mut fid = provider_trades(&snap).expect("lifts");
    assert_eq!(fid.malformed_rows, 0);
    // The share leg joined its assignment: one event, no separate trade.
    let events: Vec<&Trade> = fid.trades.iter().filter(|t| t.delivery.is_some()).collect();
    assert_eq!(events.len(), 1);
    assert_eq!(events[0].delivery.as_ref().unwrap().quantity, -100_000_000);
    assert_eq!(fid.trades.len(), 13);
    // Nothing held at the year's last positions export.
    let held = HeldBook {
        as_of: "2026-12-01".into(),
        equities: BTreeMap::new(),
        options: Ok(BTreeMap::new()),
        unknown: BTreeSet::new(),
        accounts: BTreeMap::from([(
            "1111".to_string(),
            HeldBook {
                as_of: "2026-12-01".into(),
                equities: BTreeMap::new(),
                options: Ok(BTreeMap::new()),
                unknown: BTreeSet::new(),
                accounts: BTreeMap::new(),
                tagged: true,
                default_accounts: BTreeSet::new(),
            },
        )]),
        tagged: true,
        default_accounts: BTreeSet::new(),
    };
    fid.history = Some(LotHistory {
        year: 2026,
        earlier: Vec::new(),
        gap: HistoryGap {
            year: 2025,
            cause: GapCause::Missing,
        },
        later: Vec::new(),
        next_year: NextYear::Missing,
        holdings: Holdings::Snapshot(held),
        feed_gaps: Vec::new(),
        earlier_wash_only: Vec::new(),
        later_wash_only: Vec::new(),
    });
    let r = compute(&[fid], "2026-12-31");
    // EXLEV: 1,149.54 + 5.50 − 2,550.00; the calls: 150.00 + 60.00;
    // SAMPL: 5,500.00 + 120.00 − 5,000.00.
    assert_eq!(r.short_term, Amount::parse("-564.96").unwrap());
    assert_eq!(r.long_term, Amount::ZERO);
    assert_eq!(r.unresolved_options, Amount::ZERO);
    assert_eq!(r.unresolved_option_lots, 0);
    assert!(r.open_lots.is_empty(), "{:?}", r.open_lots);
    assert!(r.phantom_lots.is_empty(), "{:?}", r.phantom_lots);
    let codes: Vec<&str> = r.warnings.iter().map(|w| w.code.as_str()).collect();
    for quiet in [
        "realized_cash_check",
        "realized_unresolved_options",
        "realized_phantom_lots",
        "realized_splits",
        "realized_unmatched_closes",
        "realized_flat_open_lots",
    ] {
        assert!(!codes.contains(&quiet), "{quiet}: {:?}", r.warnings);
    }
    // The account's own book (the default book holds no row).
    let book = r
        .history
        .iter()
        .find(|h| h.provider != "fid")
        .expect("the account's book");
    let check = book.cash_check.as_ref().expect("checked");
    assert_eq!(check.realized, check.net_cash);
    assert_eq!(check.net_cash, Amount::parse("-564.96").unwrap());
}

/// The brokerage profile's account-tagged trades (tests/fixtures/
/// brokerage/): fid stamps every row, so its taxable account keeps its
/// own book and its Roth IRA's purchase is held for the wash-sale
/// look-back alone; etrd's rows name their account but not its tax
/// status (etrade-cli 0.1.0), so none is a realized trade, each is held
/// for the look-back, and they are counted and named.
#[test]
fn brokerage_rows_book_by_account_and_hold_sheltered_and_unstamped_ones_for_the_look_back() {
    let capture = |provider: &str, text: &str| {
        assemble(
            provider,
            2026,
            "2026-09-20",
            &[(
                "brokerage-transaction-list/v1",
                serde_json::from_str(text).unwrap(),
            )],
            &[],
        )
    };
    let fid = provider_trades(&capture(
        "fid",
        include_str!("../../tests/fixtures/brokerage/fid-trades.json"),
    ))
    .expect("lifts");
    let books: Vec<Option<&str>> = fid.trades.iter().map(|t| t.account.as_deref()).collect();
    assert_eq!(books, [Some("1111"); 3]);
    assert_eq!(fid.sheltered_rows.get("ira_roth"), Some(&1));
    assert_eq!(fid.wash_only.len(), 1);
    assert!(fid.wash_only[0].retirement);
    assert_eq!(fid.wash_only[0].trade.symbol, "SAMPL");
    assert_eq!(fid.wash_only[0].trade.date, "2026-09-10");
    assert_eq!(fid.wash_only[0].trade.account.as_deref(), Some("2222"));

    let etrd = provider_trades(&capture(
        "etrd",
        include_str!("../../tests/fixtures/brokerage/etrd-trades.json"),
    ))
    .expect("lifts");
    // etrd stamps its rows from the account list: the margin account's
    // buys book there, the Roth buy is sheltered, and the row naming an
    // account the list does not describe is unstated. The last two stay
    // for the wash look-back.
    let books: Vec<(&str, Option<&str>)> = etrd
        .trades
        .iter()
        .map(|t| (t.date.as_str(), t.account.as_deref()))
        .collect();
    assert_eq!(
        books,
        [
            ("2026-08-03", Some("dummyKey1111")),
            ("2026-09-01", Some("dummyKey1111"))
        ]
    );
    assert_eq!(etrd.sheltered_rows.get("rothira"), Some(&1));
    assert_eq!(etrd.unstamped_rows.get("unknown"), Some(&1));
    let kept: Vec<(&str, &str, bool)> = etrd
        .wash_only
        .iter()
        .map(|w| (w.trade.date.as_str(), w.trade.symbol.as_str(), w.retirement))
        .collect();
    assert_eq!(
        kept,
        [
            ("2026-04-06", "DUMMY", false),
            ("2026-05-04", "SAMPLE", true)
        ]
    );
    let codes: Vec<&str> = etrd.feed_warnings.iter().map(|w| w.code.as_str()).collect();
    assert_eq!(codes, ["account-unstamped"]);

    let book = crate::export::rows::build(&[fid, etrd], "2026-09-20");
    let r = &book.realized;
    // fid's EXAMP round trip, in its account's book: 150 − 100.
    assert_eq!(r.short_term, Amount::parse("50.00").unwrap());
    assert_eq!(r.pairs.len(), 1, "{:?}", r.pairs);
    assert_eq!(r.pairs[0].provider, "fid:1111");
    assert_eq!(r.unstamped_rows.get("unknown"), Some(&1));
    let codes: Vec<&str> = r.warnings.iter().map(|w| w.code.as_str()).collect();
    // No loss sits near the unstated DUMMY buy, so no purchase is named
    // as unapplied; the Roth rows are applied and the wash warning
    // names them.
    assert!(!codes.contains(&"realized_sheltered_accounts"), "{codes:?}");
    assert!(codes.contains(&"realized_unstamped_accounts"), "{codes:?}");
    assert!(codes.contains(&"realized_feed_warnings"), "{codes:?}");
    assert_eq!(r.wash_sales.disallowed_total, Amount::ZERO);

    // A short walk (tests/fixtures/brokerage/etrd-trades-short-read.json):
    // the rows read as before, and the figure names the CLI's warning.
    let short = provider_trades(&capture(
        "etrd",
        include_str!("../../tests/fixtures/brokerage/etrd-trades-short-read.json"),
    ))
    .expect("lifts");
    assert_eq!(short.trades.len(), 1);
    let codes: Vec<String> = short.feed_warnings.iter().map(|w| w.code.clone()).collect();
    assert_eq!(codes, ["short-read"]);
    let r = crate::export::rows::build(&[short], "2026-09-20").realized;
    let warned = r
        .warnings
        .iter()
        .find(|w| w.code == "realized_feed_warnings")
        .expect("the warning is named");
    assert!(
        warned.message.contains(
            "etrd transactions (short-read: E*TRADE reported 4 transactions for account \
                 …1111 and served 1) — a trade it missed is not in this figure"
        ),
        "{}",
        warned.message
    );
}

/// rhd's ACATS rows name their account's number but not whether it is
/// the default: a recorded incoming leg into the default account must
/// land in the default book beside that account's orders, so the sale
/// there pairs against the transferred lot instead of the leg opening
/// a book of its own.
#[test]
fn a_default_account_acats_leg_joins_the_default_book() {
    let money = |a: &str| json!({ "amount": a, "currency": "USD" });
    let rhd = assemble(
        "rhd",
        2026,
        "2026-10-01",
        &[
            (
                "transaction-list/v1",
                json!({ "schema": "transaction-list/v1", "items": [
                    { "id": "r1", "date": "2026-03-09", "symbol": "SAMPL",
                      "side": "sell", "quantity": "10", "state": "filled",
                      "executed_notional": money("1500.00"), "fees": money("0.00"),
                      "account_number": "SAMPLE01", "account_kind": "individual",
                      "account_default": true }
                ]}),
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
                RHD_ACATS_SCHEMA,
                json!({ "schema": RHD_ACATS_SCHEMA, "items": [
                    { "id": "t1", "date": "2026-03-04", "state": "settled",
                      "direction": "incoming", "account_number": "SAMPLE01",
                      "account_kind": "individual",
                      "assets": [{ "asset_type": "equity", "symbol": "SAMPL",
                                   "quantity": "10", "direction": "long" }] }
                ]}),
            ),
        ],
        &[],
    );
    let rhd = provider_trades(&rhd).expect("lifts");
    assert_eq!(rhd.trades.len(), 2);
    assert!(rhd.default_accounts.contains("SAMPLE01"));
    let alp = assemble(
        "alp",
        2026,
        "2026-10-01",
        &[(
            "transaction-list/v1",
            json!({ "schema": "transaction-list/v1", "items": [
                { "id": "a2", "activity_type": "ACATS", "date": "2026-03-02",
                  "symbol": "SAMPL", "qty": "-10", "net_amount": "0" },
                { "id": "a1", "activity_type": "FILL", "transaction_time":
                  "2026-02-03T14:30:00Z", "type": "fill", "symbol": "SAMPL",
                  "side": "buy", "qty": "10", "price": "100.00" }
            ]}),
        )],
        &[],
    );
    let alp = provider_trades(&alp).expect("lifts");
    let r = crate::estimate::realized::compute(&[alp, rhd], "2026-10-01");
    assert_eq!(r.providers, ["alp", "rhd"]);
    assert_eq!(r.pairs.len(), 1, "{:?}", r.pairs);
    assert_eq!(r.pairs[0].provider, "rhd");
    assert_eq!(r.short_term, Amount::parse("500.00").unwrap());
    assert_eq!(
        r.transfers[0].found,
        crate::estimate::realized::TransferFound::Recorded
    );
}

/// alp fills carry their execution time: a day replays by it, whatever
/// the feed's order, so the buy precedes the sell that closes it. A
/// short sale with no buy that day still opens a short.
#[test]
fn alp_fills_replay_by_execution_time() {
    let fill = |id: &str, time: &str, symbol: &str, side: &str, price: &str| {
        json!({ "id": id, "activity_type": "FILL", "transaction_time": time,
                    "type": "fill", "symbol": symbol, "side": side, "qty": "2",
                    "price": price })
    };
    let snap = assemble(
        "alp",
        2026,
        "2026-08-24",
        &[(
            "transaction-list/v1",
            json!({ "schema": "transaction-list/v1", "items": [
                    fill("a1", "2026-04-01T13:00:00Z", "XYZ", "buy", "50.00"),
                    fill("a2", "2026-04-01T15:00:00Z", "XYZ", "sell", "55.00"),
                    fill("a3", "2026-04-02T15:00:00Z", "QRS", "sell_short", "20.00"),
                    fill("a4", "2026-04-01T14:00:00Z", "XYZ", "buy", "52.00")
                ] }),
        )],
        &[],
    );
    let pt = provider_trades(&snap).expect("a tagged capture lifts");
    let r = crate::estimate::realized::compute(&[pt], "2026-08-24");
    assert_eq!(r.unmatched_closes, 0);
    // The sale takes the 13:00 lot (100.00): +10.00; the 14:00 lot stays.
    assert_eq!(r.short_term, Amount::parse("10.00").unwrap());
    let open: Vec<(&str, bool)> = r
        .open_lots
        .iter()
        .map(|l| (l.symbol.as_str(), l.short))
        .collect();
    assert_eq!(open, vec![("QRS", true), ("XYZ", false)]);
    assert_eq!(r.open_lots[1].cost, Amount::parse("104.00").unwrap());
}

/// The dispatch is provider-QUALIFIED: a capture from an unregistered
/// provider whose feed happens to reuse a family-generic schema name
/// (`transaction-list/v1` — sfi/m1f emit it too) is unreadable-LOUD,
/// never mis-read under another provider's contract.
#[test]
fn a_foreign_providers_generic_schema_is_not_misread() {
    let snap = assemble(
        "someotherbank",
        2026,
        "2026-08-24",
        &[(
            "transaction-list/v1",
            json!({ "schema": "transaction-list/v1", "items": [
                    { "id": "1", "date": "2026-03-01", "state": "filled" }
                ] }),
        )],
        &[],
    );
    let pt = provider_trades(&snap).expect("tagged capture lifts");
    assert_eq!(pt.unreadable_sources, 1, "no reader claimed the payload");
    assert!(pt.trades.is_empty());
    assert_eq!(pt.malformed_rows, 0, "not misread as malformed rhd rows");
}

/// SoFi Invest's year as sfi posts it: options opened, closed and expired,
/// a share round trip, a put assigned with its share leg, and a reverse
/// split whose ratio SoFi does not state. Realized equals the trading cash,
/// every lot closes, and the split's ratio is derived.
#[test]
fn an_sfi_year_with_an_assignment_and_a_reverse_split_reconciles() {
    use crate::estimate::realized::compute;
    let snap = assemble(
        "sfi",
        2026,
        "2026-12-01",
        &[(
            "brokerage-transaction-list/v1",
            serde_json::from_str(include_str!(
                "../../tests/fixtures/brokerage/sfi-trades.json"
            ))
            .unwrap(),
        )],
        &[],
    );
    let sfi = provider_trades(&snap).expect("lifts");
    assert_eq!(sfi.malformed_rows, 0);
    assert!(sfi.caveat.is_none(), "{:?}", sfi.caveat);
    let r = compute(&[sfi], "2026-12-31");
    // The year's trading cash, fees included.
    assert_eq!(r.short_term, Amount::parse("1240.88").unwrap());
    assert!(r.open_lots.is_empty(), "{:?}", r.open_lots);
    assert_eq!(r.unresolved_option_lots, 0);
    let split = &r.splits[0];
    assert_eq!(split.date, "2026-06-01");
    assert!(split.derived);
    assert_eq!(split.ratio, crate::estimate::realized::Ratio::of(1, 5));
    assert!(split.problems.is_empty(), "{:?}", split.problems);
    let codes: Vec<&str> = r.warnings.iter().map(|w| w.code.as_str()).collect();
    for quiet in [
        "realized_cash_check",
        "realized_unresolved_options",
        "realized_splits",
        "realized_unmatched_closes",
    ] {
        assert!(!codes.contains(&quiet), "{quiet}: {:?}", r.warnings);
    }
}

/// sfi's trades are SoFi Invest's, read under `sfi invest`: the profile's
/// rows and deliveries, every row naming its account, and the account list
/// the stored months are checked against.
#[test]
fn sfi_reads_invest_trades_and_deliveries() {
    let sfi = source_for("sfi").expect("registered");
    assert_eq!(sfi.commands.len(), 1);
    assert_eq!(sfi.commands[0].schema, "brokerage-transaction-list/v1");
    assert_eq!(
        (sfi.commands[0].command)("2026-01-01", "2026-12-31"),
        vec![
            "invest",
            "transactions",
            "list",
            "--since",
            "2026-01-01",
            "--until",
            "2026-12-31",
            "--type",
            "TRADE",
            "--type",
            "RECEIVE_AND_DELIVER",
            "--json"
        ]
    );
    assert!(sfi.account.is_some_and(|a| a.tag.is_some()));
    assert_eq!(
        sfi.account_list,
        Some(&["invest", "accounts", "list", "--json"][..])
    );
}

/// A dated feed reads as it stands; a whole-history feed keeps the
/// capture's year, and a capture naming none leaves the feed out by name.
#[test]
fn a_whole_history_feed_is_scoped_to_its_captures_year() {
    let wfr = source_for("wfr").unwrap();
    let rhd = source_for("rhd").unwrap();
    let dated = Some(&rhd.commands[0]);
    let whole = Some(&wfr.commands[0]);
    let with_year = serde_json::json!({ "year": 2026 });
    let yearless = serde_json::json!({});
    assert_eq!(capture_year(dated, &with_year), Ok(None));
    assert_eq!(capture_year(dated, &yearless), Ok(None));
    assert_eq!(capture_year(None, &yearless), Ok(None));
    assert_eq!(capture_year(whole, &with_year), Ok(Some(2026)));
    assert_eq!(capture_year(whole, &yearless), Err(wfr.commands[0].schema));
}

/// wfr's two tax-lot feeds are whole-history: the collector reads each once
/// per pull (README, data contract), and the reader leaves a feed read once
/// per window out (`realized_repeated_feed`).
#[test]
fn wealthfronts_lot_feeds_answer_every_year_at_once() {
    let wfr = source_for("wfr").unwrap();
    assert_eq!(wfr.commands.len(), 2);
    for c in wfr.commands {
        assert!(c.whole_history, "{}", c.schema);
        assert!(c.day_keys.is_empty(), "{}", c.schema);
    }
}
