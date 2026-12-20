use super::*;
use serde_json::json;

#[test]
fn rhd_dividends_read_with_symbol_and_withholding() {
    let dto = json!({
        "schema": "dividend-list/v1",
        "items": [
            { "id": "a", "date": "2026-07-07", "symbol": "SAMPL",
              "amount": { "amount": "12.34", "currency": "USD" },
              "withholding": { "amount": "0.00", "currency": "USD" },
              "state": "reinvested" }
        ]
    });
    let rows = read_rhd_dividends(&dto, "rhd").expect("reads");
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].symbol.as_deref(), Some("SAMPL"));
    assert_eq!(rows[0].kind, IncomeKind::Dividend);
    assert_eq!(rows[0].amount, Amount::parse("12.34").unwrap());
}

#[test]
fn interest_direction_signs_the_amount_and_unknown_refuses_downstream() {
    let dto = json!({
        "schema": "interest-list/v1",
        "items": [
            { "id": "1", "date": "2026-07-31", "direction": "credit",
              "amount": { "amount": "4.00", "currency": "USD" } },
            { "id": "2", "date": "2026-08-31", "direction": "debit",
              "amount": { "amount": "1.00", "currency": "USD" } },
            { "id": "3", "date": "2026-08-31", "direction": "sideways",
              "amount": { "amount": "2.00", "currency": "USD" } }
        ]
    });
    let rows = read_interest_list(&dto, "sfi").expect("reads");
    // The shared reader names the REAL provider on every row — the
    // refusal messages downstream quote it.
    assert!(rows.iter().all(|r| r.provider == "sfi"));
    assert_eq!(rows[0].amount, Amount::parse("4.00").unwrap());
    assert_eq!(rows[1].amount, Amount::parse("-1.00").unwrap());
    assert!(matches!(rows[2].kind, IncomeKind::Unclassified(_)));
}

#[test]
fn schw_rows_classify_by_description_and_fail_closed() {
    let dto = json!({
        "schema": "brokerage-transaction-list/v1",
        "items": [
            { "id": "1", "date": "2026-08-20", "type": "DIVIDEND_OR_INTEREST",
              "description": "SCHWAB1 INT 07/20-08/19",
              "net_amount": { "amount": "12.34", "currency": "USD" }, "items": [] },
            { "id": "2", "date": "2026-08-21", "type": "DIVIDEND_OR_INTEREST",
              "description": "CASH DIVIDEND",
              "net_amount": { "amount": "56.78", "currency": "USD" },
              "items": [{ "symbol": "SGOV" }] },
            { "id": "3", "date": "2026-08-22", "type": "DIVIDEND_OR_INTEREST",
              "description": "MYSTERY",
              "net_amount": { "amount": "1.00", "currency": "USD" }, "items": [] }
        ]
    });
    let rows = read_brokerage_income(&dto, "schw").expect("reads");
    assert_eq!(rows[0].kind, IncomeKind::Interest);
    assert_eq!(rows[1].kind, IncomeKind::Dividend);
    assert_eq!(rows[1].symbol.as_deref(), Some("SGOV"));
    assert!(matches!(rows[2].kind, IncomeKind::Unclassified(_)));
    // A fund-name description is that security's distribution: the
    // shape that first tripped fail-closed.
    let fund = json!({
        "schema": "brokerage-transaction-list/v1",
        "items": [
            { "id": "f1", "date": "2026-08-05", "type": "DIVIDEND_OR_INTEREST",
              "description": "EXAMPLE SHORT MATURITY ACTIVE EXCHANGE-TRADED FUND",
              "net_amount": { "amount": "50.00", "currency": "USD" },
              "items": [{ "symbol": "CURRENCY_USD", "asset_type": "CURRENCY" }] },
            { "id": "f2", "date": "2026-08-17", "type": "DIVIDEND_OR_INTEREST",
              "description": "BANK INT 010126-013126 SCHWAB BANK",
              "net_amount": { "amount": "0.10", "currency": "USD" },
              "items": [{ "symbol": "CURRENCY_USD", "asset_type": "CURRENCY" }] }
        ]
    });
    let rows = read_brokerage_income(&fund, "schw").expect("reads");
    assert_eq!(rows[0].kind, IncomeKind::Dividend);
    assert_eq!(rows[0].symbol, None, "CURRENCY_USD is not a paying symbol");
    assert_eq!(rows[1].kind, IncomeKind::Interest);
    // A row that escaped the server-side type filter refuses the read.
    let bad = json!({
        "schema": "brokerage-transaction-list/v1",
        "items": [ { "id": "x", "type": "TRADE",
                     "net_amount": { "amount": "1.00", "currency": "USD" } } ]
    });
    assert!(read_brokerage_income(&bad, "schw").is_err());
}

/// etrd's and fid's income rows (tests/fixtures/brokerage/): each
/// classed by the broker's own activity wording and stamped by its
/// account, read row by row. etrd stamps each row from its account list;
/// a row naming an account the list does not describe is unstamped, and
/// `analyze` sets it aside with a note.
#[test]
fn etrd_and_fid_rows_class_by_activity_and_carry_their_account() {
    let read = |provider: &str, text: &str| {
        read_brokerage_income(&serde_json::from_str(text).unwrap(), provider).expect("reads")
    };
    let fid = read(
        "fid",
        include_str!("../../tests/fixtures/brokerage/fid-income.json"),
    );
    let got: Vec<(&str, Option<&str>, &IncomeKind, &AccountTax)> = fid
        .iter()
        .map(|r| (r.date.as_str(), r.symbol.as_deref(), &r.kind, &r.account))
        .collect();
    assert_eq!(
        got,
        [
            (
                "2026-09-01",
                Some("SAMPL"),
                &IncomeKind::Dividend,
                &AccountTax::Household
            ),
            (
                "2026-08-31",
                Some("SPAXX"),
                &IncomeKind::Dividend,
                &AccountTax::Household
            ),
            (
                "2026-08-15",
                Some("SAMPL"),
                &IncomeKind::Dividend,
                &AccountTax::Retirement
            ),
        ]
    );
    assert_eq!(fid[1].amount, Amount::parse("0.85").unwrap());

    let etrd = read(
        "etrd",
        include_str!("../../tests/fixtures/brokerage/etrd-income.json"),
    );
    assert_eq!(etrd[0].kind, IncomeKind::Dividend);
    assert_eq!(etrd[0].symbol.as_deref(), Some("DUMMY"));
    assert_eq!(etrd[1].kind, IncomeKind::Interest);
    assert_eq!(etrd[1].symbol, None);
    // Stamped from the account list, except the row naming an account
    // the list does not describe.
    let accounts: Vec<&AccountTax> = etrd.iter().map(|r| &r.account).collect();
    assert_eq!(
        accounts,
        [
            &AccountTax::Household,
            &AccountTax::Household,
            &AccountTax::Unstamped
        ]
    );
    // A broker off the profile is not read as one.
    assert!(read_brokerage_income(&json!({ "items": [] }), "rhd").is_err());
}

/// fid's typed distribution rows (tests/fixtures/brokerage/
/// fid-income-distributions.json) land by their 1099-DIV box through
/// the shared reader and the fills' aggregate readers: the long-term
/// capital-gain distribution reaches `capital_gain_distributions`, not
/// the dividends; the short-term one is in `ordinary_dividends`; the
/// tax-exempt interest is its own figure, not taxable interest; the
/// return of capital is in no figure; the Roth IRA's row counts
/// nowhere. A row of a type the read did not ask for refuses it.
#[test]
fn fid_distribution_rows_land_by_their_1099_div_box() {
    let mut dto: Value = serde_json::from_str(include_str!(
        "../../tests/fixtures/brokerage/fid-income-distributions.json"
    ))
    .unwrap();
    // The fixture's last row is a FEE the server's type filter leaves
    // out (the fake CLI drops it); served anyway, it refuses the read.
    let err = read_brokerage_income(&dto, "fid").unwrap_err();
    assert!(err.contains("a row of type `FEE` (fid-d1)"), "{err}");
    dto["items"]
        .as_array_mut()
        .unwrap()
        .retain(|r| r["type"] != "FEE");

    let rows = read_brokerage_income(&dto, "fid").expect("reads");
    let kinds: Vec<(&str, &IncomeKind)> = rows.iter().map(|r| (r.date.as_str(), &r.kind)).collect();
    assert_eq!(
        kinds,
        [
            ("2026-08-31", &IncomeKind::Interest),
            ("2026-08-03", &IncomeKind::TaxExemptInterest),
            ("2026-07-15", &IncomeKind::ReturnOfCapital),
            ("2026-07-01", &IncomeKind::TaxExemptInterest),
            ("2026-06-30", &IncomeKind::CapitalGainLong),
            ("2026-06-30", &IncomeKind::CapitalGainShort),
            ("2026-06-30", &IncomeKind::CapitalGainLong),
            ("2026-06-30", &IncomeKind::Dividend),
        ]
    );

    let snap = json!({ "schema": INCOME_SCHEMA, "provider": "fid", "year": 2026,
                           "as_of": "2026-09-20",
                           "sources": { "brokerage-transaction-list/v1": dto } });
    let (summed, _) = analyze(&[&snap]).expect("sums");
    let dollars = |s: &str| Amount::parse(s).unwrap();
    assert_eq!(
        summed.ordinary_dividends,
        dollars("14.00"),
        "10.00 + 4.00 short-term"
    );
    assert_eq!(
        summed.short_term_capital_gain_distributions,
        dollars("4.00")
    );
    assert_eq!(
        summed.capital_gain_distributions,
        dollars("25.00"),
        "the Roth's 9.00 out"
    );
    assert_eq!(summed.tax_exempt_interest, dollars("6.00"));
    assert_eq!(summed.interest, dollars("0.50"));
    assert_eq!(summed.return_of_capital, dollars("7.00"));
    assert_eq!(
        summed.dividends_by_symbol,
        vec![("EXETF".to_string(), dollars("14.00"))]
    );

    // The fills' readers.
    let snaps = [&snap];
    assert_eq!(
        dividends_total(&snaps, "2026-09-20").as_deref(),
        Some("14.00")
    );
    assert_eq!(
        capital_gain_distributions_total(&snaps, "2026-09-20").as_deref(),
        Some("25.00")
    );
    assert_eq!(
        tax_exempt_interest_total(&snaps, "2026-09-20").as_deref(),
        Some("6.00")
    );

    // The plain fixture's figures are what they were: no distribution.
    let plain = json!({ "schema": INCOME_SCHEMA, "provider": "fid", "year": 2026,
            "as_of": "2026-09-20",
            "sources": { "brokerage-transaction-list/v1": serde_json::from_str::<Value>(
                include_str!("../../tests/fixtures/brokerage/fid-income.json")).unwrap() } });
    let plain = [&plain];
    assert_eq!(
        dividends_total(&plain, "2026-09-20").as_deref(),
        Some("3.85")
    );
    assert_eq!(
        capital_gain_distributions_total(&plain, "2026-09-20").as_deref(),
        Some("0.00")
    );
    for reader in [
        foreign_tax_paid_total,
        backup_withholding_total,
        private_activity_bond_interest_total,
    ] {
        assert_eq!(reader(&plain, "2026-09-20").as_deref(), Some("0.00"));
    }
}

/// fid's `TAX_WITHHOLDING` rows land by their 1099 box, each amount the
/// tax (the negated cash flow): foreign tax paid (box 7) is
/// `foreign_tax_paid`, federal withholding (box 4) `backup_withholding`,
/// state withholding is counted and named in no figure, and a Roth
/// IRA's foreign tax counts nowhere. The dividends they were withheld
/// from count gross. The tax-exempt interest's private activity part is
/// priced by the catalog: VTEB's published 0%, EXMUX unknown.
#[test]
fn fid_tax_withholding_rows_land_by_their_1099_box() {
    let dto: Value = serde_json::from_str(include_str!(
        "../../tests/fixtures/brokerage/fid-income-withholding.json"
    ))
    .unwrap();
    let rows = read_brokerage_income(&dto, "fid").expect("reads");
    let dollars = |s: &str| Amount::parse(s).unwrap();
    let tax: Vec<(&IncomeKind, Amount)> = rows
        .iter()
        .filter(|r| r.kind.is_tax_withheld())
        .map(|r| (&r.kind, r.amount))
        .collect();
    assert_eq!(
        tax,
        [
            (&IncomeKind::ForeignTax, dollars("1.20")),
            (&IncomeKind::ForeignTax, dollars("0.30")),
            (&IncomeKind::StateWithholding(None), dollars("0.40")),
            (&IncomeKind::BackupWithholding, dollars("1.92")),
        ]
    );

    let snap = json!({ "schema": INCOME_SCHEMA, "provider": "fid", "year": 2026,
                           "as_of": "2026-09-20",
                           "sources": { "brokerage-transaction-list/v1": dto } });
    let (summed, _) = analyze(&[&snap]).expect("sums");
    assert_eq!(
        summed.ordinary_dividends,
        dollars("16.00"),
        "gross, Roth out"
    );
    assert_eq!(
        summed.foreign_tax_paid,
        dollars("1.20"),
        "the Roth's 0.30 out"
    );
    assert_eq!(summed.backup_withholding, dollars("1.92"));
    assert_eq!(summed.state_withholding, dollars("0.40"));
    assert_eq!(summed.tax_exempt_interest, dollars("15.00"));
    assert_eq!(
        summed.dividends_by_symbol,
        vec![("EXINT".to_string(), dollars("16.00"))],
        "tax rows are in no symbol's income"
    );
    let notes = summed.notes.join("\n");
    for says in [
        "$1.20 of foreign tax paid at source",
        "$1.92 of federal income tax withheld",
        "state income tax withheld is in no federal figure: $0.40 naming no state \
             (1099-DIV box 16, 1099-INT box 17)",
    ] {
        assert!(notes.contains(says), "{says}: {notes}");
    }

    let snaps = [&snap];
    assert_eq!(
        foreign_tax_paid_total(&snaps, "2026-09-20").as_deref(),
        Some("1.20")
    );
    assert_eq!(
        backup_withholding_total(&snaps, "2026-09-20").as_deref(),
        Some("1.92")
    );
    assert_eq!(
        private_activity_bond_interest_total(&snaps, "2026-09-20").as_deref(),
        Some("0.00")
    );
    let pa = private_activity_of(&summed);
    assert_eq!(pa.unknown(), dollars("3.00"));
    assert_eq!(pa.unknown_named(), ["EXMUX ($3.00)"]);
}

/// A feed its CLI warned may be incomplete (fid's history gap) sums as
/// before, and the income analysis names the warning.
#[test]
fn a_warned_income_feed_is_named_beside_the_sum() {
    let mut dto: Value = serde_json::from_str(include_str!(
        "../../tests/fixtures/brokerage/fid-income.json"
    ))
    .unwrap();
    let snap = |dto: &Value| {
        json!({ "schema": INCOME_SCHEMA, "provider": "fid", "year": 2026,
                    "as_of": "2026-09-20",
                    "sources": { "brokerage-transaction-list/v1": dto } })
    };
    let (quiet, _) = analyze(&[&snap(&dto)]).expect("sums");
    assert!(!quiet.notes.iter().any(|n| n.contains("may be incomplete")));
    dto["warnings"] = json!([{ "code": "history-gap",
            "message": "no imported history covers 2026-01-01..2026-02-28 for account …1111" }]);
    let (warned, _) = analyze(&[&snap(&dto)]).expect("sums");
    assert_eq!(warned.ordinary_dividends, quiet.ordinary_dividends);
    let notes = warned.notes.join(" | ");
    assert!(
        notes.contains(
            "fid transactions (history-gap: no imported history covers \
                 2026-01-01..2026-02-28 for account …1111) — a dividend or interest payment \
                 it missed is not in these figures"
        ),
        "{notes}"
    );
}

/// etrd stamps each transaction row from its account list, and serves a
/// row naming an account the list does not describe unstamped, under
/// `account-unstamped` (`Brokerage::sets_aside_unstamped`): that row is
/// set aside with a note, its stamped rows sum, and the other providers'
/// figures stand. A stamped custodial etrd row still refuses, and so does
/// an unstamped row from a broker that stamps every row (fid).
#[test]
fn an_unstampable_etrd_row_is_set_aside_not_refused() {
    let snap = |cli: &str, dto: Value| {
        json!({ "schema": INCOME_SCHEMA, "provider": cli, "year": 2026,
                    "as_of": "2026-09-20",
                    "sources": { "brokerage-transaction-list/v1": dto } })
    };
    let fixture = |text: &str| -> Value { serde_json::from_str(text).unwrap() };
    let etrd = snap(
        "etrd",
        fixture(include_str!(
            "../../tests/fixtures/brokerage/etrd-income.json"
        )),
    );
    let fid = snap(
        "fid",
        fixture(include_str!(
            "../../tests/fixtures/brokerage/fid-income.json"
        )),
    );
    let (both, _) = analyze(&[&fid, &etrd]).expect("one unstamped etrd row refuses nothing");
    let (fid_only, _) = analyze(&[&fid]).expect("sums");
    // etrd's stamped 6.00 dividend counts; its unstamped 2.00 does not.
    assert_eq!(
        both.ordinary_dividends,
        fid_only.ordinary_dividends + Amount::parse("6.00").unwrap()
    );
    let notes = both.notes.join(" | ");
    assert!(
        notes.contains(
            "1 income row(s) from etrd totaling $2.00 are set aside and in neither figure"
        ),
        "{notes}"
    );
    assert!(!fid_only
        .notes
        .iter()
        .any(|n| n.contains("set aside and in neither")));

    // A stamped custodial etrd row is no unstampable row: it refuses.
    let mut custodial = fixture(include_str!(
        "../../tests/fixtures/brokerage/etrd-income.json"
    ));
    custodial["items"][0]["registration"] = json!("CUSTODIAL");
    let err = analyze(&[&snap("etrd", custodial)]).unwrap_err();
    assert!(err.join(" ").contains("CUSTODIAL"), "{err:?}");
    // fid stamps every row, so an unstamped fid row refuses.
    let mut bare = fixture(include_str!(
        "../../tests/fixtures/brokerage/fid-income.json"
    ));
    bare["items"][0]
        .as_object_mut()
        .unwrap()
        .remove("is_retirement");
    assert!(analyze(&[&snap("fid", bare)]).is_err());
}

/// The 529 plan's CLI is on the brokerage profile but has no income
/// feed: a 529's earnings are not income (§ 529(c)(1)), so `tax pull`
/// runs no income capture for it.
#[test]
fn the_529_plan_has_no_income_capture() {
    assert!(source_for("fpp").is_none());
    assert!(brokerage_source(&crate::brokerage::FPP).commands.is_empty());
    // A 529 row that reaches the summation anyway (fid's 529 account)
    // is education savings: in neither taxable figure, and named.
    let mut one: Value = serde_json::from_str(include_str!(
        "../../tests/fixtures/brokerage/fid-income.json"
    ))
    .unwrap();
    let mut item = one["items"][0].clone();
    item["registration"] = json!("EDUCATION_529");
    item["account_kind"] = json!("529");
    item["is_retirement"] = json!(false);
    one["items"] = json!([item]);
    let rows = read_brokerage_income(&one, "fid").expect("reads");
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].account, AccountTax::Education529);
    let summed = investment_income::sum(&rows).expect("sums");
    assert!(summed.interest.is_zero() && summed.ordinary_dividends.is_zero());
    assert!(
        summed
            .notes
            .iter()
            .any(|n| n.contains("529 education accounts")),
        "{:?}",
        summed.notes
    );
}

#[test]
fn every_broker_on_the_brokerage_profile_reads_the_typed_income_feed() {
    for b in crate::brokerage::BROKERAGES
        .iter()
        .filter(|b| b.income_feed != crate::brokerage::IncomeFeed::None)
    {
        let src = INCOME_SOURCES
            .iter()
            .find(|s| s.source_cli == b.cli)
            .unwrap_or_else(|| panic!("{} registered", b.cli));
        assert_eq!(src.commands.len(), 1);
        assert_eq!(src.commands[0].schema, "brokerage-transaction-list/v1");
        let argv = (src.commands[0].command)("2026-01-01", "2026-09-20");
        let mut want = vec![
            "transactions",
            "list",
            "--since",
            "2026-01-01",
            "--until",
            "2026-09-20",
        ];
        for t in b.income_feed.types() {
            want.extend(["--type", t]);
        }
        want.push("--json");
        assert_eq!(argv, want, "{}", b.cli);
    }
    // schw and etrd keep the one combined type; fid asks for its
    // distribution types in the same read.
    let argv = |cli: &str| (source_for(cli).unwrap().commands[0].command)("a", "b").join(" ");
    assert!(argv("schw").ends_with("--until b --type DIVIDEND_OR_INTEREST --json"));
    assert!(argv("etrd").ends_with("--until b --type DIVIDEND_OR_INTEREST --json"));
    assert!(argv("fid").ends_with(
        "--type DIVIDEND_OR_INTEREST --type CAPITAL_GAIN_DISTRIBUTION \
             --type TAX_EXEMPT_INTEREST --type RETURN_OF_CAPITAL --type TAX_WITHHOLDING --json"
    ));
}

/// Every registered source is placed: fid's and vgd's types and alp's codes name
/// each distribution's box; the others do not. A new source lands here,
/// so the MA layer's per-box reading is chosen for it, not defaulted.
#[test]
fn every_source_says_whether_its_feed_names_the_distribution_box() {
    let named: Vec<&str> = INCOME_SOURCES
        .iter()
        .map(|s| s.source_cli)
        .filter(|cli| names_distribution_boxes(cli))
        .collect();
    assert_eq!(named, ["alp", "fid", "vgd"]);
    assert_eq!(
        source_clis(),
        ["rhd", "sfi", "alp", "m1f", "schw", "etrd", "fid", "vgd"],
        "a new income source: decide `names_distribution_boxes` for it"
    );
}

/// The alp income reader: verbatim Alpaca activities — DIV/INT sum,
/// DIVNRA becomes a withholding-only row (gross stays gross), and every
/// other subtype refuses via Unclassified.
#[test]
fn alp_activities_classify_by_type_and_fail_closed_on_subtypes() {
    let dto = json!({
        "schema": "dividend-list/v1",
        "items": [
            { "id": "d1", "activity_type": "DIV", "date": "2026-06-01",
              "net_amount": "3.25", "symbol": "SAMPA" },
            { "id": "i1", "activity_type": "INT", "date": "2026-06-30",
              "net_amount": "1.75" },
            { "id": "w1", "activity_type": "DIVNRA", "date": "2026-06-01",
              "net_amount": "-0.30", "symbol": "SAMPA" },
            { "id": "c1", "activity_type": "DIVCGL", "date": "2026-12-15",
              "net_amount": "9.99" },
            { "id": "c2", "activity_type": "DIVCGS", "date": "2026-12-15",
              "net_amount": "1.11" },
            { "id": "x1", "activity_type": "DIVTXEX", "date": "2026-06-01",
              "net_amount": "2.22" },
            { "id": "r1", "activity_type": "DIVROC", "date": "2026-06-01",
              "net_amount": "3.33" },
            { "id": "f1", "activity_type": "DIVFT", "date": "2026-06-01",
              "net_amount": "-0.10" }
        ]
    });
    let rows = read_alp_income(&dto, "alp").expect("reads");
    assert_eq!(rows[0].kind, IncomeKind::Dividend);
    assert_eq!(rows[0].amount, Amount::parse("3.25").unwrap());
    assert_eq!(rows[0].symbol.as_deref(), Some("SAMPA"));
    assert_eq!(rows[1].kind, IncomeKind::Interest);
    // DIVNRA: withholding only — the dividend gross is NOT reduced.
    assert_eq!(rows[2].kind, IncomeKind::Dividend);
    assert_eq!(rows[2].amount, Amount::ZERO);
    assert_eq!(rows[2].withholding, Amount::parse("0.30").unwrap());
    // Alpaca's distribution codes land by their 1099-DIV box.
    let kinds: Vec<&IncomeKind> = rows[3..7].iter().map(|r| &r.kind).collect();
    assert_eq!(
        kinds,
        [
            &IncomeKind::CapitalGainLong,
            &IncomeKind::CapitalGainShort,
            &IncomeKind::TaxExemptInterest,
            &IncomeKind::ReturnOfCapital
        ]
    );
    // A subtype never seen live still refuses.
    assert!(matches!(rows[7].kind, IncomeKind::Unclassified(_)));
    assert!(rows.iter().all(|r| r.provider == "alp"));
}

/// The registry invariant behind the capture's duplicate-schema refusal:
/// no shipped source may carry two feeds under one schema key (the
/// envelope's `sources` map would silently drop one).
#[test]
fn every_income_source_stores_each_feed_under_a_unique_schema_key() {
    for source in INCOME_SOURCES {
        let mut seen: Vec<&str> = Vec::new();
        for command in source.commands {
            assert!(
                !seen.contains(&command.schema),
                "`{}` carries two feeds under `{}`",
                source.source_cli,
                command.schema
            );
            seen.push(command.schema);
        }
    }
}

/// The m1f row shape, as m1-cli `dividends list --json` emits it
/// (dummy values).
fn m1f_row(registration: &str, is_retirement: Option<bool>, cents: &str) -> Value {
    let mut row = json!({
        "id": "act-000000001",
        "date": "2026-06-30",
        "symbol": "VTI",
        "amount": { "amount": cents, "currency": "USD" },
        "description": "Dividend",
        "account_id": "acct-sample-1",
        "account_name": "Dummy (sample)",
        "registration": registration
    });
    if let Some(flag) = is_retirement {
        row["is_retirement"] = json!(flag);
    }
    row
}

#[test]
fn m1f_is_registered_with_the_dividend_feed() {
    let source = source_for("m1f").expect("m1f is an income source");
    assert_eq!(source.commands.len(), 1);
    let cmd = &source.commands[0];
    assert_eq!(cmd.schema, "dividend-list/v1");
    assert_eq!(
        (cmd.command)("2026-01-01", "2026-12-31"),
        [
            "dividends",
            "list",
            "--since",
            "2026-01-01",
            "--until",
            "2026-12-31",
            "--json"
        ]
    );
}

#[test]
fn m1f_dividends_split_taxable_from_retirement_and_fail_closed() {
    let dto = json!({
        "schema": "dividend-list/v1",
        "truncated": false,
        "items": [
            m1f_row("INDIVIDUAL", Some(false), "1.25"),
            m1f_row("JOINT", Some(false), "0.75"),
            m1f_row("ROTH_IRA", Some(true), "4.00"),
            m1f_row("TRADITIONAL_IRA", Some(true), "3.00"),
            m1f_row("CUSTODIAL", Some(false), "9.00"),
            m1f_row("INDIVIDUAL", None, "2.00"),
        ]
    });
    let rows = read_m1f_dividends(&dto, "m1f").expect("reads");
    // The reader states the class it read; the account is a separate fact.
    assert!(rows.iter().all(|r| r.kind == IncomeKind::Dividend));
    let accounts: Vec<&AccountTax> = rows.iter().map(|r| &r.account).collect();
    assert_eq!(
        accounts,
        [
            &AccountTax::Household,
            &AccountTax::Household,
            &AccountTax::Retirement,
            &AccountTax::Retirement,
            &AccountTax::NotHousehold("CUSTODIAL".into()),
            &AccountTax::Unstamped,
        ]
    );
    assert_eq!(rows[0].symbol.as_deref(), Some("VTI"));
    assert_eq!(rows[0].amount, Amount::parse("1.25").unwrap());

    // Only the taxable accounts reach the figure; the IRA income is noted.
    let taxable_only: Vec<IncomeRow> = rows[..4].to_vec();
    let income = crate::estimate::investment_income::sum(&taxable_only).expect("sums");
    assert_eq!(income.ordinary_dividends, Amount::parse("2.00").unwrap());
    assert!(income.notes.iter().any(|n| n.contains("$7.00")));
    // The custodial and unstamped rows each refuse the whole summation.
    let refusals = crate::estimate::investment_income::sum(&rows).expect_err("refuses");
    assert_eq!(refusals.len(), 2, "{refusals:?}");
    assert!(refusals[0].contains("CUSTODIAL"));
    assert!(refusals[1].contains("retirement-account flag"));
}

#[test]
fn a_non_dividend_description_refuses_even_in_a_taxable_account() {
    let mut row = m1f_row("INDIVIDUAL", Some(false), "5.00");
    row["description"] = json!("Capital Gain Distribution");
    let dto = json!({ "schema": "dividend-list/v1", "items": [row] });
    let rows = read_m1f_dividends(&dto, "m1f").expect("reads");
    assert!(matches!(&rows[0].kind, IncomeKind::Unclassified(e) if e.contains("Capital Gain")));
}

#[test]
fn a_page_capped_m1f_feed_refuses() {
    let dto = json!({ "schema": "dividend-list/v1", "truncated": true, "items": [] });
    let err = read_m1f_dividends(&dto, "m1f").unwrap_err();
    assert!(err.contains("truncated"), "{err}");
}

/// An sfi capture holding both feeds: the rows and the provider's own
/// total (dummy values).
fn sfi_capture(as_of: &str, provider_ytd: Option<(u16, &str)>) -> Value {
    let mut sources = json!({
        "interest-list/v1": { "schema": "interest-list/v1", "items": [
            { "id": "s1", "date": "2026-07-31",
              "amount": { "amount": "10.00", "currency": "USD" } },
            { "id": "s2", "date": "2026-08-31",
              "amount": { "amount": "10.00", "currency": "USD" } } ] }
    });
    if let Some((year, ytd)) = provider_ytd {
        sources["interest-ytd/v1"] = json!({
            "schema": "interest-ytd/v1", "year": year,
            "ytd": { "amount": ytd, "currency": "USD" },
            "source": "provider_estimate"
        });
    }
    json!({
        "schema": INCOME_SCHEMA, "provider": "sfi", "year": 2026,
        "as_of": as_of, "sources": sources
    })
}

#[test]
fn sfi_carries_its_own_total_as_an_optional_cross_check_feed() {
    let source = source_for("sfi").expect("sfi is an income source");
    let ytd = source
        .commands
        .iter()
        .find(|c| c.schema == "interest-ytd/v1")
        .expect("the cross-check feed");
    assert!(matches!(ytd.read, FeedRead::InterestYtd(_)));
    assert_eq!(
        (ytd.command)("2026-01-01", "2026-12-31"),
        ["interest", "ytd", "--year", "2026", "--json"]
    );
}

#[test]
fn the_provider_total_is_read_but_never_summed() {
    let snap = sfi_capture("2026-09-10", Some((2026, "25.00")));
    // rows_of skips the cross-check feed: two rows, not three.
    assert_eq!(rows_of(&snap).expect("reads").len(), 2);
    assert_eq!(
        provider_ytd_of(&snap).expect("reads"),
        Some(ProviderYtd {
            year: 2026,
            amount: Amount::parse("25.00").unwrap(),
            source: "provider_estimate".into(),
        })
    );
    // A capture without the feed (a failed or older read) has none.
    let bare = sfi_capture("2026-09-10", None);
    assert_eq!(provider_ytd_of(&bare).expect("reads"), None);
    // A stored total with no Money `ytd` is loud.
    let mut torn = snap.clone();
    torn["sources"]["interest-ytd/v1"]["ytd"] = json!(null);
    assert!(provider_ytd_of(&torn).unwrap_err().contains("ytd"));
}

#[test]
fn the_projection_reads_each_capture_by_its_own_date_and_total() {
    let sfi = sfi_capture("2026-09-10", Some((2026, "25.00")));
    let (income, p) = analyze(&[&sfi]).expect("projects");
    // 20.00 through Aug 31 (243 days) → 30.04; sfi's own 25.00 sits
    // between the rows and the projection.
    assert_eq!(p.ytd, income.interest);
    assert_eq!(p.projected, Amount::parse("30.04").unwrap());
    let check = p.streams[0].cross_check.as_ref().expect("checked");
    assert_eq!(
        check.status,
        investment_income::CrossCheckStatus::ProviderAhead
    );
    assert_eq!(
        projected_interest_total(&[&sfi], "ignored").as_deref(),
        Some("30.04")
    );
    // Captured after the year closed: the rows are exact.
    let closed = sfi_capture("2027-01-04", None);
    assert_eq!(
        analyze(&[&closed]).expect("projects").1.projected,
        Amount::parse("20.00").unwrap()
    );
    // Captures from two tax years never mix.
    let mut other = sfi_capture("2026-09-10", None);
    other["year"] = json!(2025);
    other["provider"] = json!("rhd");
    other["sources"]["dividend-list/v1"] = json!({ "schema": "dividend-list/v1", "items": [] });
    let err = analyze(&[&sfi, &other]).unwrap_err();
    assert!(err[0].contains("more than one tax year"), "{err:?}");
    // One provider captured twice is a caller error, never a double count.
    let err = analyze(&[&sfi, &sfi]).unwrap_err();
    assert!(err[0].contains("two income captures for `sfi`"), "{err:?}");
}

#[test]
fn rows_of_dispatches_by_provider_and_schema_and_fails_loud() {
    let snapshot = json!({
        "schema": INCOME_SCHEMA,
        "provider": "rhd",
        "year": 2026,
        "as_of": "2026-08-27",
        "sources": {
            "dividend-list/v1": { "schema": "dividend-list/v1", "items": [
                { "id": "a", "date": "2026-07-07", "symbol": "SAMPL",
                  "amount": { "amount": "12.34", "currency": "USD" } } ] },
            "interest-list/v1": { "schema": "interest-list/v1", "items": [
                { "id": "b", "date": "2026-07-31", "direction": "credit",
                  "amount": { "amount": "4.00", "currency": "USD" } } ] }
        }
    });
    let rows = rows_of(&snapshot).expect("reads both feeds");
    assert_eq!(rows.len(), 2);
    // An unknown schema in the envelope is loud, never silently empty.
    let unknown = json!({
        "schema": INCOME_SCHEMA, "provider": "rhd",
        "sources": { "mystery/v1": {} }
    });
    let err = rows_of(&unknown).expect_err("no reader");
    assert!(err.contains("mystery/v1"), "{err}");
}

/// Every row feed of a provider is required: a capture missing one, or
/// with none at all, refuses rather than reading as no income.
#[test]
fn a_capture_missing_a_row_feed_refuses() {
    let interest_only = json!({
        "schema": INCOME_SCHEMA, "provider": "rhd", "year": 2026, "as_of": "2026-09-10",
        "sources": { "interest-list/v1": { "schema": "interest-list/v1", "items": [] } }
    });
    let err = rows_of(&interest_only).unwrap_err();
    assert!(err.contains("lacks `dividend-list/v1`"), "{err}");
    let mut empty = interest_only.clone();
    empty["sources"] = json!({});
    assert!(rows_of(&empty).is_err());
    // sfi's own total is optional: its row feed alone reads.
    assert!(rows_of(&sfi_capture("2026-09-10", None)).is_ok());
}

/// A withholding that is there but not a Money amount refuses, as a bad
/// amount does; an absent or null one is none.
#[test]
fn a_malformed_withholding_refuses() {
    let row = |withholding: Value| {
        let mut item = json!({ "id": "d1", "date": "2026-06-01", "symbol": "SAMPA",
            "amount": { "amount": "3.25", "currency": "USD" } });
        if !withholding.is_null() {
            item["withholding"] = withholding;
        }
        read_rhd_dividends(&json!({ "items": [item] }), "rhd")
    };
    assert_eq!(row(Value::Null).unwrap()[0].withholding, Amount::ZERO);
    assert_eq!(
        row(json!({ "amount": "0.30", "currency": "USD" })).unwrap()[0].withholding,
        Amount::parse("0.30").unwrap()
    );
    let err = row(json!("0.30")).unwrap_err();
    assert!(err.contains("withholding"), "{err}");
    assert!(row(json!({ "amount": "0.301", "currency": "USD" })).is_err());
}
