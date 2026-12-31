use super::*;
use crate::estimate::realized::ProviderTrades;
use serde_json::json;

/// A whole-history feed's row keeps only the trades dated in the
/// capture's year: one leg of a lot sold the next year, none of another
/// year's, and a row that lifted to no trade as it is, to be counted.
#[test]
fn dated_in_keeps_the_years_trades_and_passes_the_rest() {
    let t = |date: &str| Trade {
        date: date.into(),
        time: None,
        symbol: "AAA".into(),
        quantity: 1_000_000,
        net_amount: Amount::ZERO,
        effect: Effect::Opening,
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
    let legs = |a: &str, b: &str| Lifted::Legs {
        trades: vec![t(a), t(b)],
        estimated: None,
    };
    let Some(Lifted::Legs { trades, .. }) = legs("2025-11-03", "2026-01-20").dated_in(2026) else {
        panic!("the sale leg stays");
    };
    assert_eq!(trades.len(), 1);
    assert_eq!(trades[0].date, "2026-01-20");
    assert!(legs("2025-11-03", "2025-12-01").dated_in(2026).is_none());
    assert!(Lifted::Trade(t("2025-11-03")).dated_in(2026).is_none());
    assert!(Lifted::OptionEvent(t("2027-01-04"))
        .dated_in(2026)
        .is_none());
    assert!(matches!(
        Lifted::ShareLeg(t("2026-05-05")).dated_in(2026),
        Some(Lifted::ShareLeg(_))
    ));
    assert!(matches!(
        Lifted::Malformed.dated_in(2026),
        Some(Lifted::Malformed)
    ));
    assert!(matches!(
        Lifted::NonTrade.dated_in(2026),
        Some(Lifted::NonTrade)
    ));
}

/// An rhd split payment lifts to two legs of one action carrying the
/// row's ratio: the old shares out, the new in. A split onto another
/// instrument takes the old one's symbol, or its id when the ticker
/// did not resolve. A row that moved nothing or does not read is never
/// a split of nothing.
#[test]
fn an_rhd_split_payment_lifts_to_its_two_legs() {
    let base = json!({ "id": "p1", "date": "2026-03-10", "state": "paid",
                           "split_ratio": { "new": "1", "old": "10" },
                           "corporate_action_id": "s1", "symbol": "TESTF",
                           "instrument_id": "new-id", "old_shares": "150",
                           "new_shares": "15" });
    let legs = |row: &Value| match lift_rhd_split_row(row) {
        Lifted::Legs { trades, estimated } => {
            assert!(estimated.is_none());
            trades
        }
        _ => panic!("a paid split is two legs"),
    };
    let t = legs(&base);
    assert_eq!(t.len(), 2);
    assert_eq!(
        (t[0].symbol.as_str(), t[0].quantity),
        ("TESTF", -150_000_000)
    );
    assert_eq!((t[1].symbol.as_str(), t[1].quantity), ("TESTF", 15_000_000));
    for leg in &t {
        assert_eq!(leg.effect, Effect::Split);
        assert_eq!(leg.net_amount, Amount::ZERO);
        let s = leg.split.as_ref().unwrap();
        assert_eq!(s.action.as_deref(), Some("s1"));
        assert_eq!(s.ratio, realized::Ratio::of(1, 10));
        assert!(!s.cash_in_lieu);
    }
    let mut moved = base.clone();
    moved["old_instrument_id"] = json!("old-id");
    assert_eq!(legs(&moved)[0].symbol, "instrument old-id");
    moved["old_symbol"] = json!("SAMPL");
    assert_eq!(legs(&moved)[0].symbol, "SAMPL");

    let with = |k: &str, v: Value| {
        let mut r = base.clone();
        r[k] = v;
        lift_rhd_split_row(&r)
    };
    assert!(matches!(
        with("state", json!("pending")),
        Lifted::Unexecuted
    ));
    assert!(matches!(with("state", Value::Null), Lifted::UnknownState));
    for (k, v) in [
        ("old_shares", json!("0")),
        ("new_shares", Value::Null),
        ("split_ratio", json!({ "new": "0", "old": "1" })),
        ("split_ratio", Value::Null),
        ("date", Value::Null),
    ] {
        assert!(matches!(with(k, v.clone()), Lifted::Malformed), "{k} {v}");
    }
    let mut nameless = base.clone();
    nameless.as_object_mut().unwrap().remove("symbol");
    nameless.as_object_mut().unwrap().remove("instrument_id");
    assert!(matches!(lift_rhd_split_row(&nameless), Lifted::Malformed));
}

/// The brokerage profile's `RECEIVE_AND_DELIVER` rows: each kind lifts
/// to its event, and a row missing what its kind needs is malformed,
/// never read as zero.
#[test]
fn brokerage_delivery_rows_lift_by_kind_and_refuse_what_they_cannot_read() {
    let row = |extra: Value| {
        let mut r = json!({ "id": "d1", "date": "2026-03-20",
                                "type": "RECEIVE_AND_DELIVER" });
        for (k, v) in extra.as_object().unwrap() {
            r[k] = v.clone();
        }
        lift_brokerage_row(&r)
    };
    let call = "SAMPL 260320C00055000";
    let Lifted::Trade(t) = row(json!({ "activity_type": "expiration",
                                           "symbol": call, "quantity": "-2" }))
    else {
        panic!("an expiry is a trade");
    };
    assert_eq!((t.effect, t.quantity), (Effect::Expiration, 2_000_000));
    let event = |kind: &str, net: Value| {
        let mut r = json!({ "activity_type": kind, "symbol": call, "quantity": "1" });
        if !net.is_null() {
            r["net_amount"] = net;
        }
        row(r)
    };
    let Lifted::OptionEvent(a) = event("assignment", Value::Null) else {
        panic!("an assignment is an option event");
    };
    let Lifted::OptionEvent(x) = event("exercise", json!({"amount": "0.00"})) else {
        panic!("an exercise is an option event");
    };
    // A writer's contracts come back in; a holder's go out.
    assert_eq!((a.quantity, x.quantity), (1_000_000, -1_000_000));
    assert_eq!(a.effect, Effect::Closing);
    assert!(matches!(
        event("assignment", json!({"amount": "n/a"})),
        Lifted::Malformed
    ));
    for bad in [
        json!({ "activity_type": "expiration", "quantity": "2" }),
        json!({ "activity_type": "expiration", "symbol": call, "quantity": "0" }),
        json!({ "activity_type": "assignment", "symbol": call }),
        json!({ "activity_type": "cash_in_lieu", "symbol": "SAMPL" }),
        json!({ "activity_type": "split", "symbol": "SAMPL", "quantity": "0" }),
    ] {
        assert!(matches!(row(bad.clone()), Lifted::Malformed), "{bad}");
    }
    assert!(matches!(
        row(json!({ "activity_type": "Transfer of security" })),
        Lifted::NonTrade
    ));
    let Lifted::Trade(cash) = row(json!({ "activity_type": "cash_in_lieu",
            "symbol": "SAMPL", "corporate_action_id": "x",
            "net_amount": {"amount": "5.50", "currency": "USD"} }))
    else {
        panic!("cash in lieu is a split row");
    };
    assert_eq!((cash.effect, cash.quantity), (Effect::Split, 0));
    assert!(cash.split.as_ref().is_some_and(|s| s.cash_in_lieu));
}

/// alp's transfer activities: the ACATS share leg is a transfer signed
/// as the wire signs it (negative out), the outgoing-transfer fee is a
/// positive fee, and every other fee and the ACATC cash leg are
/// non-trade rows.
#[test]
fn alp_transfer_activities_lift_to_transfers_and_the_fee() {
    let out = json!({ "id": "a1", "activity_type": "ACATS", "date": "2026-03-02",
                          "symbol": "SAMPL", "qty": "-4", "price": "130.00",
                          "net_amount": "0" });
    let Lifted::Trade(t) = lift_alp_activity_row(&out) else {
        panic!("an ACATS share leg is a transfer");
    };
    assert_eq!(t.effect, Effect::Transfer);
    assert_eq!(t.quantity, -4_000_000);
    assert_eq!(
        t.net_amount,
        Amount::ZERO,
        "the price is a valuation, not cash"
    );
    assert_eq!(t.date, "2026-03-02");
    assert_eq!(t.transfer.and_then(|l| l.reference).as_deref(), Some("a1"));
    let mut zero = out.clone();
    zero["qty"] = json!("0");
    assert!(matches!(lift_alp_activity_row(&zero), Lifted::Malformed));
    for key in ["symbol", "date", "qty"] {
        let mut missing = out.clone();
        missing.as_object_mut().unwrap().remove(key);
        assert!(
            matches!(lift_alp_activity_row(&missing), Lifted::Malformed),
            "{key}"
        );
    }

    let fee = json!({ "id": "a2", "activity_type": "FEE",
                          "activity_sub_type": "ACATSOUT", "date": "2026-03-02",
                          "net_amount": "-25" });
    let Lifted::TransferFee { amount, date, .. } = lift_alp_activity_row(&fee) else {
        panic!("the outgoing-transfer fee is named");
    };
    assert_eq!(amount, Amount::parse("25.00").unwrap());
    assert_eq!(date, "2026-03-02");
    let mut regulatory = fee.clone();
    regulatory["activity_sub_type"] = json!("REG");
    assert!(matches!(
        lift_alp_activity_row(&regulatory),
        Lifted::NonTrade
    ));
    let cash = json!({ "id": "a3", "activity_type": "ACATC", "date": "2026-03-02",
                           "net_amount": "-10.00" });
    assert!(matches!(lift_alp_activity_row(&cash), Lifted::NonTrade));
}

/// rhd's ACATS listing: a settled transfer's long equity legs are
/// transfer rows signed by direction; a pending or rejected one moved
/// nothing, a missing state is unknown, a short leg and a cash leg are
/// not shares held, and an unresolved symbol keeps the instrument id.
#[test]
fn rhd_acats_rows_lift_to_signed_transfer_legs() {
    let row = json!({ "id": "t1", "date": "2026-03-02", "state": "settled",
    "direction": "outgoing", "assets": [
        { "asset_type": "equity", "symbol": "SAMPL", "quantity": "3",
          "direction": "long" },
        { "asset_type": "equity", "symbol": "SHRT", "quantity": "1",
          "direction": "short" },
        { "asset_type": "cash", "quantity": "1.50", "direction": "long",
          "currency": "USD" }
    ]});
    let Lifted::Trade(t) = lift_rhd_acats_row(&row) else {
        panic!("one long equity leg lifts to one transfer");
    };
    assert_eq!(t.effect, Effect::Transfer);
    assert_eq!(t.quantity, -3_000_000);
    assert_eq!(t.symbol, "SAMPL");
    assert_eq!(t.transfer.and_then(|l| l.reference).as_deref(), Some("t1"));
    let mut incoming = row.clone();
    incoming["direction"] = json!("incoming");
    incoming["assets"][0]["symbol"] = json!(null);
    incoming["assets"][0]["instrument_id"] = json!("00000000-0000-4000-8000-000000000001");
    let Lifted::Trade(t) = lift_rhd_acats_row(&incoming) else {
        panic!("an incoming leg lifts");
    };
    assert_eq!(t.quantity, 3_000_000);
    assert_eq!(t.symbol, "instrument 00000000-0000-4000-8000-000000000001");
    for state in ["pending", "rejected"] {
        let mut unsettled = row.clone();
        unsettled["state"] = json!(state);
        assert!(matches!(lift_rhd_acats_row(&unsettled), Lifted::Unexecuted));
    }
    let mut stateless = row.clone();
    stateless.as_object_mut().unwrap().remove("state");
    assert!(matches!(
        lift_rhd_acats_row(&stateless),
        Lifted::UnknownState
    ));
    let mut zero = row.clone();
    zero["assets"][0]["quantity"] = json!("0");
    assert!(matches!(lift_rhd_acats_row(&zero), Lifted::Malformed));
    for direction in [json!("sideways"), json!(null)] {
        let mut odd = row.clone();
        odd["direction"] = direction;
        assert!(matches!(lift_rhd_acats_row(&odd), Lifted::Malformed));
    }
    let mut cash_only = row.clone();
    cash_only["assets"] = json!([{ "asset_type": "cash", "quantity": "2.00" }]);
    assert!(matches!(lift_rhd_acats_row(&cash_only), Lifted::NonTrade));
}

/// The alp FILL lift: cash derived exactly (price × qty, signed by
/// side), dates truncated from the activity datetime, non-FILL
/// activities non-trade, and the malformed shapes named.
#[test]
fn alp_fill_rows_derive_signed_cash_and_pass_non_trades_through() {
    let buy = json!({
        "id": "a1", "activity_type": "FILL",
        "transaction_time": "2026-04-01T14:30:00Z", "type": "fill",
        "price": "100.00", "qty": "10", "side": "buy", "symbol": "SAMPA"
    });
    let Lifted::Trade(t) = lift_alp_fill_row(&buy) else {
        panic!("a FILL must lift");
    };
    assert_eq!(t.date, "2026-04-01");
    assert_eq!(
        t.time.as_ref().map(ToString::to_string).as_deref(),
        Some("2026-04-01T14:30:00.000000000Z")
    );
    assert_eq!(t.quantity, 10_000_000);
    assert_eq!(t.net_amount, Amount::parse("-1000.00").unwrap());
    assert_eq!(t.effect, Effect::Infer);
    assert_eq!(t.signing, CashSigning::DerivedAtLift);

    // A fractional sell: 0.5 × 123.45 = 61.725 → 61.73 (half away).
    let sell = json!({
        "id": "a2", "activity_type": "FILL",
        "transaction_time": "2026-04-02T10:00:00Z", "type": "partial_fill",
        "price": "123.45", "qty": "0.5", "side": "sell", "symbol": "SAMPA"
    });
    let Lifted::Trade(t) = lift_alp_fill_row(&sell) else {
        panic!("a partial fill is an execution slice");
    };
    assert_eq!(t.quantity, -500_000);
    assert_eq!(t.net_amount, Amount::parse("61.73").unwrap());

    // Sub-cent fill prices are Alpaca's normal precision, not a malformed
    // row: 3 × 12.3456 = 37.0368 → $37.04, rounded once on the product.
    // (A cents-only parse dropped these BUYs, losing the lot's basis.)
    let sub_cent = json!({
        "id": "a2b", "activity_type": "FILL",
        "transaction_time": "2026-02-19T15:00:00Z", "type": "fill",
        "price": "12.3456", "qty": "3", "side": "buy", "symbol": "SAMPL"
    });
    let Lifted::Trade(t) = lift_alp_fill_row(&sub_cent) else {
        panic!("a sub-cent price is provider precision, not malformed");
    };
    assert_eq!(t.quantity, 3_000_000);
    assert_eq!(t.net_amount, Amount::parse("-37.04").unwrap());

    // An OPTION fill (unpadded OCC symbol): the contract multiplier
    // applies — 2 contracts × $1.50/share × 100 = $300.00 — and the
    // symbol normalizes to the cross-brokerage identity with expiry.
    let opt = json!({
        "id": "a3", "activity_type": "FILL",
        "transaction_time": "2026-05-01T10:00:00Z", "type": "fill",
        "price": "1.50", "qty": "2", "side": "sell",
        "symbol": "SAMPA260619C00055000"
    });
    let Lifted::Trade(t) = lift_alp_fill_row(&opt) else {
        panic!("an option FILL must lift");
    };
    assert_eq!(t.symbol, "SAMPA 2026-06-19 call 55.00");
    assert_eq!(t.expires.as_deref(), Some("2026-06-19"));
    assert_eq!(t.quantity, -2_000_000, "quantity stays in contracts");
    assert_eq!(
        t.net_amount,
        Amount::parse("300.00").unwrap(),
        "per-share price × 100-share contracts — the 100x understatement guard"
    );

    // Every non-FILL activity is non-trade HERE (income owns DIV/INT).
    let div = json!({ "id": "d", "activity_type": "DIV", "net_amount": "3.25" });
    assert!(matches!(lift_alp_fill_row(&div), Lifted::NonTrade));

    // A FILL missing its price is malformed — counted, never guessed.
    let bad = json!({
        "id": "x", "activity_type": "FILL",
        "transaction_time": "2026-04-01T00:00:00Z",
        "qty": "1", "side": "buy", "symbol": "SAMPA"
    });
    assert!(matches!(lift_alp_fill_row(&bad), Lifted::Malformed));
}

/// OCC symbols normalize to the SAME canonical contract identity the rhd
/// lift builds — the requirement that makes wash-sale matching and pair
/// keys work across brokerages — and carry their expiry; equities pass
/// through verbatim with none.
#[test]
fn occ_symbols_normalize_to_the_cross_brokerage_contract_identity() {
    assert_eq!(
        normalize_occ_symbol("QQQ  260819C00570000"),
        (
            "QQQ 2026-08-19 call 570.00".to_string(),
            Some("2026-08-19".to_string())
        )
    );
    assert_eq!(
        normalize_occ_symbol("F     261218P00012500"),
        (
            "F 2026-12-18 put 12.50".to_string(),
            Some("2026-12-18".to_string())
        )
    );
    // A half-dollar-thousandths strike keeps its precision.
    assert_eq!(
        normalize_occ_symbol("XYZ   270115C00007505").0,
        "XYZ 2027-01-15 call 7.505"
    );
    // Equities (and anything non-OCC) pass through verbatim, no expiry.
    assert_eq!(normalize_occ_symbol("QQQ"), ("QQQ".to_string(), None));
    assert_eq!(normalize_occ_symbol("BRK.B"), ("BRK.B".to_string(), None));
}

/// The SAME contract lifted from BOTH providers' realistic payloads keys
/// byte-identically — the invariant cross-brokerage wash matching and
/// pairing rest on. schw arrives as an OCC symbol (strike in
/// thousandths); rhd arrives as leg fields whose strike Money can carry
/// any decimal padding ("570", "570.0000") and whose type casing is not
/// load-bearing.
#[test]
fn schw_and_rhd_lifts_key_the_same_contract_identically() {
    let schw = json!({ "type": "TRADE", "date": "2026-08-01",
            "symbol": "QQQ  260819C00570000", "quantity": "-1",
            "position_effect": "CLOSING",
            "net_amount": { "amount": "125.00", "currency": "USD" } });
    let Lifted::Trade(schw_trade) = lift_brokerage_row(&schw) else {
        panic!("schw row lifts");
    };
    assert_eq!(schw_trade.expires.as_deref(), Some("2026-08-19"));
    for (strike, opt_type) in [("570.0000", "call"), ("570", "Call"), ("570.00", "CALL")] {
        let rhd = json!({ "date": "2026-08-01T14:00:00Z", "symbol": "QQQ",
                "state": "filled", "direction": "debit", "quantity": "1.00000000",
                "processed_premium": { "amount": "-120.00", "currency": "USD" },
                "legs": [{ "side": "buy", "position_effect": "open",
                           "option_type": opt_type,
                           "strike_price": { "amount": strike, "currency": "USD" },
                           "expiration_date": "2026-08-19", "ratio_quantity": 1 }] });
        let Lifted::Trade(rhd_trade) = lift_rhd_option_row(&rhd) else {
            panic!("rhd row lifts ({strike}/{opt_type})");
        };
        assert_eq!(schw_trade.symbol, rhd_trade.symbol, "{strike}/{opt_type}");
        assert_eq!(rhd_trade.symbol, "QQQ 2026-08-19 call 570.00");
    }
    // A non-ASCII symbol cannot panic the byte-offset OCC parse — it
    // falls back verbatim like every other non-OCC shape.
    assert_eq!(
        normalize_occ_symbol("QQQ  260819C0057000é").0,
        "QQQ  260819C0057000é"
    );
}

/// The lift-level validation rails, row by row: direction/premium
/// disagreement, a missing side, and a negative magnitude are Malformed
/// (excluded + counted, the engine warns) — never guessed.
#[test]
fn rhd_lift_validation_fails_closed_row_by_row() {
    // Premium signed AGAINST its direction: the signing is checkable and
    // a disagreement must not be mis-signed into the total.
    let bad_direction = json!({ "date": "2026-05-01", "symbol": "UND",
            "state": "filled", "direction": "debit", "quantity": "1.0",
            "processed_premium": { "amount": "100.00", "currency": "USD" },
            "legs": [{ "side": "buy", "position_effect": "open", "option_type": "call",
                       "strike_price": { "amount": "10.00", "currency": "USD" },
                       "expiration_date": "2026-12-18", "ratio_quantity": 1 }] });
    assert!(matches!(
        lift_rhd_option_row(&bad_direction),
        Lifted::Malformed
    ));
    // A filled equity row with no side cannot be signed.
    let no_side = json!({ "date": "2026-05-01", "symbol": "X", "state": "filled",
            "cumulative_quantity": "1.0",
            "executed_notional": { "amount": "10.00", "currency": "USD" } });
    assert!(matches!(lift_rhd_equity_row(&no_side), Lifted::Malformed));
    // A negative "magnitude" is a lie by contract.
    let neg = json!({ "date": "2026-05-01", "symbol": "X", "side": "buy",
            "state": "filled", "cumulative_quantity": "1.0",
            "executed_notional": { "amount": "-10.00", "currency": "USD" } });
    assert!(matches!(lift_rhd_equity_row(&neg), Lifted::Malformed));
    // A whole row with no symbol is unidentified, with its signed cash
    // (a sell: proceeds less fees); one missing more stays Malformed.
    let no_symbol = json!({ "date": "2026-05-01", "side": "sell", "state": "filled",
            "instrument_id": "00000000-0000-4000-8000-000000000001",
            "cumulative_quantity": "2.0",
            "executed_notional": { "amount": "20.00", "currency": "USD" },
            "fees": { "amount": "0.05", "currency": "USD" } });
    match lift_rhd_equity_row(&no_symbol) {
        Lifted::Unidentified(cash) => assert_eq!(cash, Amount::parse("19.95").unwrap()),
        other => panic!(
            "expected unidentified, got {:?}",
            std::mem::discriminant(&other)
        ),
    }
    let mut bare = no_symbol.clone();
    bare.as_object_mut().unwrap().remove("side");
    assert!(matches!(lift_rhd_equity_row(&bare), Lifted::Malformed));
    // Fees fold into the derived cash: the notional and a 1.25 fee.
    let buy = json!({ "date": "2026-05-01", "symbol": "X", "side": "buy",
            "state": "filled", "cumulative_quantity": "10.0",
            "executed_notional": { "amount": "1000.00", "currency": "USD" },
            "fees": { "amount": "1.25", "currency": "USD" } });
    match lift_rhd_equity_row(&buy) {
        Lifted::Trade(t) => {
            assert_eq!(t.net_amount, Amount::parse("-1001.25").unwrap());
            assert_eq!(t.quantity, 10_000_000);
            assert!(matches!(t.effect, Effect::Infer));
            assert_eq!(t.signing, CashSigning::DerivedAtLift);
        }
        other => panic!("expected a trade, got {:?}", std::mem::discriminant(&other)),
    }
}

/// A cancelled order that executed part of itself still traded those
/// shares or contracts: the executed quantity and figure lift. One that
/// executed nothing stays unexecuted, and a resting one too.
#[test]
fn rhd_partial_fills_on_cancelled_orders_lift() {
    let money = |a: &str| json!({ "amount": a, "currency": "USD" });
    for state in ["cancelled", "partially_filled_rest_cancelled"] {
        let partial = json!({ "date": "2026-08-03", "symbol": "X", "side": "buy",
                "state": state, "quantity": "40",
                "executed_notional": money("400.00") });
        let Lifted::Trade(t) = lift_rhd_equity_row(&partial) else {
            panic!("a partial fill is executed ({state})");
        };
        assert_eq!(
            (t.quantity, t.net_amount),
            (40_000_000, Amount::parse("-400.00").unwrap())
        );
    }
    let empty = json!({ "date": "2026-08-03", "symbol": "X", "side": "buy",
            "state": "cancelled", "quantity": "0" });
    assert!(matches!(lift_rhd_equity_row(&empty), Lifted::Unexecuted));
    let resting = json!({ "date": "2026-08-03", "symbol": "X", "side": "buy",
            "state": "confirmed", "quantity": "5" });
    assert!(matches!(lift_rhd_equity_row(&resting), Lifted::Unexecuted));

    let option = json!({ "date": "2026-08-03", "symbol": "UND", "state": "cancelled",
            "direction": "credit", "quantity": "2", "processed_premium": money("80.00"),
            "legs": [{ "side": "sell", "position_effect": "open", "option_type": "call",
                       "strike_price": money("10.00"), "expiration_date": "2026-09-18",
                       "ratio_quantity": 1 }] });
    let Lifted::Trade(t) = lift_rhd_option_row(&option) else {
        panic!("a partially filled option order is executed");
    };
    assert_eq!(t.quantity, -2_000_000);
}

/// The rhd option-events lift, row by row: each event type's trade
/// shape, the state gate, and the shapes that fail closed.
#[test]
fn rhd_option_events_lift_by_type_and_fail_closed() {
    let money = |a: &str| json!({ "amount": a, "currency": "USD" });
    let row = |kind: &str, deliveries: Value, cash: &str| {
        json!({ "id": "v", "date": "2026-04-17", "event_type": kind,
                    "state": "confirmed", "symbol": "UND", "option_type": "call",
                    "strike_price": money("40.0000"), "expiration_date": "2026-04-17",
                    "quantity": "2", "cash_amount": money(cash), "deliveries": deliveries })
    };
    let leg = |side: &str, shares: &str| {
        json!([{ "symbol": "UND", "side": side, "quantity": shares,
                     "price": money("40.00") }])
    };
    let lifted = |v: &Value| match lift_rhd_option_event_row(v) {
        Lifted::Trade(t) => t,
        _ => panic!("lifts: {v}"),
    };

    // Expiration: unsigned contracts, no cash, the engine picks the side.
    let t = lifted(&row("expiration", json!([]), "0.00"));
    assert_eq!(
        t.symbol, "UND 2026-04-17 call 40.00",
        "keys like the orders"
    );
    assert_eq!((t.quantity, t.effect), (2_000_000, Effect::Expiration));
    assert_eq!(t.net_amount, Amount::ZERO);
    assert_eq!(t.expires.as_deref(), Some("2026-04-17"));
    assert!(t.delivery.is_none());

    // Exercise: closes a long (sell-to-close sign), shares received.
    let t = lifted(&row("exercise", leg("buy", "200"), "-8000.00"));
    assert_eq!((t.quantity, t.effect), (-2_000_000, Effect::Closing));
    assert_eq!(t.net_amount, Amount::ZERO, "no gain on the option");
    let d = t.delivery.expect("the share leg");
    assert_eq!((d.symbol.as_str(), d.quantity), ("UND", 200_000_000));
    assert_eq!(d.net_amount, Amount::parse("-8000.00").unwrap());

    // Assignment: closes a short, shares delivered for the net cash.
    let t = lifted(&row("assignment", leg("sell", "200"), "7999.90"));
    assert_eq!(t.quantity, 2_000_000);
    let d = t.delivery.expect("the share leg");
    assert_eq!(d.quantity, -200_000_000);
    assert_eq!(d.net_amount, Amount::parse("7999.90").unwrap());

    // Cash-settled exercise: the holder's cash closes the option.
    let t = lifted(&row("exercise", json!([]), "500.00"));
    assert_eq!(
        (t.quantity, t.net_amount),
        (-2_000_000, Amount::parse("500.00").unwrap())
    );
    assert!(t.delivery.is_none());

    // The state gate: only `confirmed` happened; absent is unknown.
    let mut pending = row("expiration", json!([]), "0.00");
    pending["state"] = json!("pending");
    assert!(matches!(
        lift_rhd_option_event_row(&pending),
        Lifted::Unexecuted
    ));
    pending.as_object_mut().unwrap().remove("state");
    assert!(matches!(
        lift_rhd_option_event_row(&pending),
        Lifted::UnknownState
    ));

    // Fail closed: shares received for cash in, an unknown type, a
    // missing contract detail, two share legs, a missing settlement
    // (never read as zero) on a share event and on a cash-settled one.
    let no_cash = |deliveries: Value| {
        let mut v = row("exercise", deliveries, "0.00");
        v.as_object_mut().unwrap().remove("cash_amount");
        v
    };
    let bad = [
        no_cash(leg("buy", "200")),
        no_cash(json!([])),
        row("exercise", leg("buy", "200"), "8000.00"),
        row("assignment", leg("sell", "200"), "-7999.90"),
        row("rollover", json!([]), "0.00"),
        {
            let mut v = row("expiration", json!([]), "0.00");
            v.as_object_mut().unwrap().remove("strike_price");
            v
        },
        row(
            "exercise",
            json!([{ "symbol": "UND", "side": "buy", "quantity": "100" },
                       { "symbol": "UND", "side": "buy", "quantity": "100" }]),
            "-8000.00",
        ),
    ];
    for v in &bad {
        assert!(
            matches!(lift_rhd_option_event_row(v), Lifted::Malformed),
            "{v}"
        );
    }
}

fn amt(s: &str) -> Amount {
    Amount::parse(s).unwrap()
}

/// A synthetic rhd option leg; `fills` are `(price per share, contracts)`
/// and become the leg's `executions` when any are given.
fn leg(side: &str, effect: &str, expiry: &str, strike: &str, fills: &[(&str, &str)]) -> Value {
    let mut leg = json!({ "side": side, "position_effect": effect, "option_type": "call",
            "strike_price": { "amount": strike, "currency": "USD" },
            "expiration_date": expiry, "ratio_quantity": 1 });
    if !fills.is_empty() {
        leg["executions"] = fills
            .iter()
            .map(|(price, qty)| {
                json!({ "price": { "amount": price, "currency": "USD" }, "quantity": qty,
                            "settlement_date": "2026-06-02",
                            "timestamp": "2026-06-01T14:00:05Z" })
            })
            .collect();
    }
    leg
}

fn order(date: &str, premium: &str, qty: &str, legs: Vec<Value>) -> Value {
    let direction = if premium.starts_with('-') {
        "debit"
    } else {
        "credit"
    };
    json!({ "date": date, "symbol": "UND", "state": "filled", "direction": direction,
                "quantity": qty, "processed_premium": { "amount": premium, "currency": "USD" },
                "legs": legs })
}

/// `(contract, signed contracts, cash, effect)` of each lifted leg, and
/// the estimate.
type LiftedLeg = (String, i64, Amount, Effect);

fn legs_of(row: &Value) -> (Vec<LiftedLeg>, Option<LegEstimate>) {
    match lift_rhd_option_row(row) {
        Lifted::Legs { trades, estimated } => (
            trades
                .into_iter()
                .map(|t| (t.symbol, t.quantity, t.net_amount, t.effect))
                .collect(),
            estimated,
        ),
        _ => panic!("a multi-leg order lifts leg by leg: {row}"),
    }
}

fn estimate(premium: &str, cause: LegEstimateCause) -> Option<LegEstimate> {
    Some(LegEstimate {
        premium: amt(premium),
        cause,
    })
}

const OLD: &str = "UND 2026-09-18 call 50.00";
const NEW: &str = "UND 2026-10-16 call 50.00";

/// A roll priced by its legs' own executions: each leg trades its own
/// contract at its own fills, the closing leg first, and the legs sum
/// to the order's premium. A small remainder (fees) lands on the
/// closing leg. Fills that cannot price the legs fall back to the rule,
/// and the estimate says why.
#[test]
fn a_roll_splits_by_each_legs_executions() {
    let roll = |premium: &str, close_fills: &[(&str, &str)]| {
        order(
            "2026-06-01T14:00:05Z",
            premium,
            "2",
            vec![
                leg("buy", "open", "2026-10-16", "50.00", &[("3.50", "2")]),
                leg("sell", "close", "2026-09-18", "50.00", close_fills),
            ],
        )
    };
    // Sell-to-close 2 at 2.00 (+400), buy-to-open 2 at 3.50 (−700).
    let (legs, estimated) = legs_of(&roll("-300.00", &[("2.00", "1"), ("2.00", "1")]));
    assert_eq!(estimated, None, "priced by executions");
    assert_eq!(
        legs,
        vec![
            (OLD.into(), -2_000_000, amt("400.00"), Effect::Closing),
            (NEW.into(), 2_000_000, amt("-700.00"), Effect::Opening),
        ]
    );
    // A 4-cent fee in the premium: the closing leg bears it.
    let (legs, estimated) = legs_of(&roll("-300.04", &[("2.00", "2")]));
    assert_eq!(estimated, None);
    assert_eq!(legs[0].2, amt("399.96"));
    assert_eq!(legs[1].2, amt("-700.00"));
    // Each way the fills can fail to price the legs, named.
    let cases = [
        (
            "-320.00",
            &[("2.00", "2")][..],
            LegEstimateCause::OffPremium,
        ),
        (
            "-300.00",
            &[("2.00", "1")][..],
            LegEstimateCause::PartialFills,
        ),
        ("-300.00", &[][..], LegEstimateCause::NoFills),
        ("-300.00", &[("two", "2")][..], LegEstimateCause::BadFill),
    ];
    for (premium, fills, cause) in cases {
        let (_, estimated) = legs_of(&roll(premium, fills));
        assert_eq!(estimated, estimate(premium, cause), "{cause:?}");
    }
    // Fills whose remainder would push a leg against its side: a sold
    // leg filled at nothing cannot bear a debit remainder.
    let (_, estimated) = legs_of(&roll("-700.10", &[("0.00", "2")]));
    assert_eq!(
        estimated,
        estimate("-700.10", LegEstimateCause::AgainstSide)
    );
}

/// The fallback rule without executions: the net rides the legs whose
/// side runs with it (a debit on the bought legs, a credit on the sold
/// ones), the opening ones among them when any open, by contracts;
/// every other leg trades at no premium. The legs always sum to the
/// premium, and no leg's cash runs against its side.
#[test]
fn the_fallback_apportions_the_net_by_rule() {
    let short_roll = |premium: &str| {
        order(
            "2026-06-01",
            premium,
            "1",
            vec![
                leg("buy", "close", "2026-09-18", "50.00", &[]),
                leg("sell", "open", "2026-10-16", "50.00", &[]),
            ],
        )
    };
    // A credit roll: the new short carries the credit, the old closes at
    // no cash (as if it lapsed).
    let (legs, estimated) = legs_of(&short_roll("40.00"));
    assert_eq!(estimated, estimate("40.00", LegEstimateCause::NoFills));
    assert_eq!(
        legs,
        vec![
            (OLD.into(), 1_000_000, Amount::ZERO, Effect::Closing),
            (NEW.into(), -1_000_000, amt("40.00"), Effect::Opening),
        ]
    );
    // A debit roll: only the buy-to-close can pay it.
    let (legs, _) = legs_of(&short_roll("-30.00"));
    assert_eq!(legs[0].2, amt("-30.00"));
    assert_eq!(legs[1].2, Amount::ZERO);
    // A 1×2 ratio spread opened for a debit: the bought leg pays it all.
    let mut ratio = order(
        "2026-06-01",
        "-100.00",
        "1",
        vec![
            leg("buy", "open", "2026-10-16", "50.00", &[]),
            leg("sell", "open", "2026-10-16", "55.00", &[]),
        ],
    );
    ratio["legs"][1]["ratio_quantity"] = json!(2);
    let (legs, _) = legs_of(&ratio);
    assert_eq!(legs[0].1, 1_000_000);
    assert_eq!(legs[1].1, -2_000_000, "the ratio scales the leg");
    assert_eq!((legs[0].2, legs[1].2), (amt("-100.00"), Amount::ZERO));
    // Two bought legs share a debit by contracts.
    let strangle = order(
        "2026-06-01",
        "-90.00",
        "3",
        vec![
            leg("buy", "open", "2026-10-16", "50.00", &[]),
            leg("buy", "open", "2026-10-16", "45.00", &[]),
        ],
    );
    let (legs, _) = legs_of(&strangle);
    assert_eq!((legs[0].2, legs[1].2), (amt("-45.00"), amt("-45.00")));
    // A credit no leg can receive is a shape the rule cannot honor.
    let impossible = order(
        "2026-06-01",
        "20.00",
        "1",
        vec![
            leg("buy", "open", "2026-10-16", "50.00", &[]),
            leg("buy", "close", "2026-09-18", "50.00", &[]),
        ],
    );
    assert!(matches!(
        lift_rhd_option_row(&impossible),
        Lifted::Malformed
    ));
    // An effect that is neither open nor close is never guessed.
    let mut odd = short_roll("40.00");
    odd["legs"][0]["position_effect"] = json!("adjust");
    assert!(matches!(lift_rhd_option_row(&odd), Lifted::Malformed));
}

/// Per-leg lots pair across orders: a vertical spread opened as one
/// order and closed one leg at a time, and a roll whose rolled-from
/// contract an earlier single-leg order opened. The year realizes
/// exactly the cash the orders moved, leg by leg.
#[test]
fn per_leg_lots_pair_with_single_leg_orders() {
    let single = |date: &str, premium: &str, side: &str, effect: &str, expiry: &str| {
        order(
            date,
            premium,
            "1",
            vec![leg(side, effect, expiry, "50.00", &[])],
        )
    };
    let rows = [
        // Long call bought, rolled out a month, the new one sold.
        single("2026-05-01", "-300.00", "buy", "open", "2026-09-18"),
        order(
            "2026-06-01",
            "-150.00",
            "1",
            vec![
                leg("sell", "close", "2026-09-18", "50.00", &[("2.00", "1")]),
                leg("buy", "open", "2026-10-16", "50.00", &[("3.50", "1")]),
            ],
        ),
        single("2026-07-01", "420.00", "sell", "close", "2026-10-16"),
        // A call spread opened as one order, its legs closed apart.
        order(
            "2026-07-06",
            "-120.00",
            "1",
            vec![
                leg("buy", "open", "2026-12-18", "60.00", &[("2.00", "1")]),
                leg("sell", "open", "2026-12-18", "65.00", &[("0.80", "1")]),
            ],
        ),
        {
            let mut close = single("2026-08-03", "-30.00", "buy", "close", "2026-12-18");
            close["legs"][0]["strike_price"]["amount"] = json!("65.00");
            close
        },
        {
            let mut close = single("2026-08-04", "260.00", "sell", "close", "2026-12-18");
            close["legs"][0]["strike_price"]["amount"] = json!("60.00");
            close
        },
    ];
    let mut trades = Vec::new();
    for row in &rows {
        match lift_rhd_option_row(row) {
            Lifted::Trade(t) => trades.push(t),
            Lifted::Legs { trades: legs, .. } => trades.extend(legs),
            _ => panic!("lifts: {row}"),
        }
    }
    let r = crate::estimate::realized::compute(
        &[ProviderTrades {
            provider: "rhd".into(),
            trades,
            ..ProviderTrades::default()
        }],
        "2026-12-31",
    );
    assert_eq!(r.unmatched_closes, 0);
    assert_eq!(r.unresolved_option_lots, 0);
    assert!(r.open_lots.is_empty(), "{:?}", r.open_lots);
    // Roll: −300 + 200 = −100 on the old call; −350 + 420 = +70 on the
    // new. Spread: −200 + 260 = +60 long; +80 − 30 = +50 short.
    assert_eq!(r.short_term, amt("80.00"));
    assert_eq!(r.pairs.len(), 4);
    let cash: Amount = rows
        .iter()
        .map(|row| money_amount(row.get("processed_premium")).unwrap())
        .sum();
    assert_eq!(cash, r.short_term, "the year realizes the cash it moved");
}
