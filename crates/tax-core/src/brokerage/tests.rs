use super::*;
use serde_json::json;

#[test]
fn every_broker_on_the_profile_is_found_by_its_cli() {
    for cli in ["schw", "etrd", "fid", "vgd", "lnc", "fpp"] {
        assert_eq!(profile(cli).map(|b| b.cli), Some(cli));
    }
    assert!(profile("rhd").is_none(), "rhd has its own DTOs");
}

#[test]
fn etrd_rows_are_classed_by_e_trade_wording() {
    let row = |wording: &str, kind: Option<&str>| {
        let mut r = json!({ "type": "DIVIDEND_OR_INTEREST", "activity_type": wording,
                                "description": "DUMMY CORP" });
        if let Some(k) = kind {
            r["income_kind"] = json!(k);
        }
        etrd_income(&r)
    };
    assert_eq!(
        row("Qualified Dividend", Some("dividend")),
        IncomeKind::Dividend
    );
    assert_eq!(row("Dividend Reinvestment", None), IncomeKind::Dividend);
    assert_eq!(
        row("Interest Income", Some("interest")),
        IncomeKind::Interest
    );
    // etrd files a capital-gain distribution under dividend: the
    // wording's term decides the box, and no term refuses.
    assert_eq!(
        row("Long Term Cap Gain", Some("dividend")),
        IncomeKind::CapitalGainLong
    );
    assert_eq!(
        row("ST Capital Gain Distribution", Some("dividend")),
        IncomeKind::CapitalGainShort
    );
    assert!(matches!(
        row("Capital Gain", Some("dividend")),
        IncomeKind::Unclassified(e) if e.contains("term")
    ));
    assert_eq!(row("Return Of Capital", None), IncomeKind::ReturnOfCapital);
    assert_eq!(
        row("Tax Exempt Interest", Some("interest")),
        IncomeKind::TaxExemptInterest
    );
    assert_eq!(
        row("Tax-Exempt Dividend", Some("dividend")),
        IncomeKind::TaxExemptInterest
    );
    // Margin interest is an expense, and a muni payment with no exempt
    // word may be a taxable muni's.
    for wording in [
        "Margin Interest",
        "Muni Bond Interest",
        "Municipal Interest",
    ] {
        assert!(matches!(
            row(wording, Some("interest")),
            IncomeKind::Unclassified(_)
        ));
    }
    // A security's name in the wording states no term, no return of
    // capital, no exempt interest and no muni payment.
    for (name_only, stated) in [
        ("Sample Short Term Bond Fund Cap Gain", "dividend"),
        ("Sample Long-Term Treasury ETF Cap Gain", "dividend"),
    ] {
        assert!(
            matches!(row(name_only, Some(stated)), IncomeKind::Unclassified(ref e) if e.contains("term")),
            "{name_only}"
        );
    }
    assert_eq!(
        row("Sample Fund ST Cap Gain Dist", Some("dividend")),
        IncomeKind::CapitalGainShort
    );
    assert_eq!(row("LT Cap Gain", None), IncomeKind::CapitalGainLong);
    for name_only in [
        "Dividend Sample Total Return Capital Fund",
        "Dividend Sample Tax-Exempt Bond Fund",
        "Dividend Sample Municipal Bond Fund",
    ] {
        assert_eq!(
            row(name_only, Some("dividend")),
            IncomeKind::Dividend,
            "{name_only}"
        );
    }
    assert_eq!(
        row("Interest Sample Tax-Exempt Reserves", Some("interest")),
        IncomeKind::Interest
    );
    // The stated class must agree with the wording.
    assert!(matches!(
        row("Dividend", Some("interest")),
        IncomeKind::Unclassified(_)
    ));
    assert!(matches!(
        row("Long Term Cap Gain", Some("interest")),
        IncomeKind::Unclassified(_)
    ));
    // No wording: the description decides, as Schwab's does.
    let bare = json!({ "type": "DIVIDEND_OR_INTEREST",
                           "description": "DUMMY CORP QUALIFIED DIVIDEND" });
    assert_eq!(etrd_income(&bare), IncomeKind::Dividend);
}

#[test]
fn fid_rows_are_classed_by_their_activity() {
    let row = |activity: &str| fid_income(&json!({ "activity_type": activity }));
    assert_eq!(row("dividend"), IncomeKind::Dividend);
    assert_eq!(row("interest"), IncomeKind::Interest);
    assert!(matches!(row("reinvestment"), IncomeKind::Unclassified(_)));
    assert!(matches!(
        fid_income(&json!({})),
        IncomeKind::Unclassified(_)
    ));
    // fid's own distribution types, each under the type it belongs to.
    let typed =
        |t: &str, activity: &str| fid_income(&json!({ "type": t, "activity_type": activity }));
    for (t, activity, kind) in [
        ("DIVIDEND_OR_INTEREST", "dividend", IncomeKind::Dividend),
        (
            "CAPITAL_GAIN_DISTRIBUTION",
            "capital_gain_long",
            IncomeKind::CapitalGainLong,
        ),
        (
            "CAPITAL_GAIN_DISTRIBUTION",
            "capital_gain_short",
            IncomeKind::CapitalGainShort,
        ),
        (
            "TAX_EXEMPT_INTEREST",
            "tax_exempt_interest",
            IncomeKind::TaxExemptInterest,
        ),
        (
            "RETURN_OF_CAPITAL",
            "return_of_capital",
            IncomeKind::ReturnOfCapital,
        ),
    ] {
        assert_eq!(typed(t, activity), kind, "{t} {activity}");
    }
    // An activity under another type's name refuses.
    assert!(matches!(
        typed("DIVIDEND_OR_INTEREST", "capital_gain_long"),
        IncomeKind::Unclassified(e) if e.contains("DIVIDEND_OR_INTEREST")
    ));
}

/// Schwab's description reading names a distribution only by its phrase;
/// a fund's name keeps reading as its dividend.
#[test]
fn schw_descriptions_name_fund_distributions_by_phrase() {
    let read = |d: &str| income_by_description(&json!({ "description": d }));
    assert_eq!(read("LONG TERM CAP GAIN"), IncomeKind::CapitalGainLong);
    assert_eq!(
        read("SAMPLE FUND ST CAP GAIN DIST"),
        IncomeKind::CapitalGainShort
    );
    assert!(matches!(
        read("SAMPLE FUND CAP GAIN"),
        IncomeKind::Unclassified(_)
    ));
    assert_eq!(
        read("RETURN OF CAPITAL SAMPLE TRUST"),
        IncomeKind::ReturnOfCapital
    );
    assert_eq!(read("MUNI EXEMPT INT"), IncomeKind::TaxExemptInterest);
    // A fund name with "tax-exempt" in it is that fund's dividend; with
    // an interest word as well it reads as both classes and refuses.
    assert_eq!(read("SAMPLE TAX-EXEMPT BOND ETF"), IncomeKind::Dividend);
    assert!(matches!(
        read("SAMPLE TAX-EXEMPT INTEREST FUND"),
        IncomeKind::Unclassified(_)
    ));
    // Capital and gain apart are a name, not the phrase.
    assert_eq!(
        read("SAMPLE CAPITAL APPRECIATION GAIN FUND"),
        IncomeKind::Dividend
    );
    // The term is read beside the phrase, never from the fund's name.
    assert_eq!(read("LT CAP GAIN"), IncomeKind::CapitalGainLong);
    assert_eq!(read("CAP GAIN DIST LT"), IncomeKind::CapitalGainLong);
    assert_eq!(
        read("SAMPLE TREASURY FUND CAPITAL GAIN SHORT TERM"),
        IncomeKind::CapitalGainShort
    );
    assert_eq!(
        read("LT CAP GAIN SAMPLE CAPITAL GAINS FUND"),
        IncomeKind::CapitalGainLong
    );
    for name_only in [
        "SAMPLE SHORT TERM BOND FUND CAP GAIN",
        "SAMPLE LONG-TERM TREASURY ETF CAP GAIN",
        "CAP GAIN SAMPLE SHORT TERM BOND FUND",
        "CAP GAIN DIST SAMPLE LT TREASURY ETF",
    ] {
        assert!(
            matches!(read(name_only), IncomeKind::Unclassified(ref e) if e.contains("term")),
            "{name_only}"
        );
    }
    // A term stated both ways beside the phrase refuses.
    assert!(matches!(
        read("LT CAP GAIN ST"),
        IncomeKind::Unclassified(_)
    ));
    // Return of capital needs its "of"; "tax-exempt" in a name is no
    // "EXEMPT INT".
    assert_eq!(
        read("SAMPLE TOTAL RETURN CAPITAL FUND"),
        IncomeKind::Dividend
    );
    assert_eq!(read("SAMPLE TAX-EXEMPT RESERVES INT"), IncomeKind::Interest);
    // The shapes read before distributions were classed are unchanged.
    assert_eq!(read("CASH DIVIDEND"), IncomeKind::Dividend);
    assert_eq!(read("BANK INT 010126-013126"), IncomeKind::Interest);
}

/// A 529 plan's CLI has no income feed and keeps every transaction row;
/// every other broker reads its income and its `TRADE` rows (fid its
/// `RECEIVE_AND_DELIVER` ones too).
#[test]
fn the_529_plan_reads_no_income_and_every_transaction() {
    assert!(FPP.income_feed.types().is_empty());
    assert_eq!(FPP.transactions, TransactionFeed::Every);
    assert!(matches!(
        (FPP.income)(&json!({})),
        IncomeKind::Unclassified(_)
    ));
    for b in [&SCHW, &ETRD, &FID, &VGD] {
        // fid's and etrd's trades come with their deliveries: expiries,
        // exercises, assignments and splits.
        let want = if matches!(b.cli, "fid" | "etrd") {
            TransactionFeed::TradesAndDeliveries
        } else {
            TransactionFeed::Trades
        };
        assert_eq!(b.transactions, want, "{}", b.cli);
        assert!(!b.income_feed.types().is_empty(), "{}", b.cli);
    }
}

/// lnc reads no income and only `TRADE` rows; its plans stamp as
/// retirement and are not IRAs, its IRAs are, and a row it could not
/// tell is not counted as the household's taxable account.
#[test]
fn lnc_reads_plans_as_retirement_with_no_income() {
    assert!(LNC.income_feed.types().is_empty());
    assert_eq!(LNC.transactions, TransactionFeed::Trades);
    match (LNC.income)(&json!({})) {
        IncomeKind::Unclassified(why) => assert!(why.contains("retirement plan"), "{why}"),
        other => panic!("{other:?}"),
    }
    assert_eq!(
        ira_positions::fid_ira("EMPLOYER_PLAN"),
        Some(ira_positions::IraClass::NotIra)
    );
    assert_eq!(
        ira_positions::fid_ira("ROTH_IRA"),
        Some(ira_positions::IraClass::Roth)
    );
    let plan = json!({ "registration": "EMPLOYER_PLAN", "is_retirement": true });
    assert_eq!((stamps::LNC.tax)(&plan), (stamps::FID.tax)(&plan));
    let odd = json!({ "registration": "INDIVIDUAL", "is_retirement": false });
    assert_ne!((stamps::LNC.tax)(&odd), (stamps::FID.tax)(&odd));
}

/// vgd's income rows read by fid's words, named as vgd's; a capital
/// gain with no term refuses; its stamp is fid's.
#[test]
fn vgd_reads_as_fid_does() {
    let row = |t: &str, a: &str| json!({ "type": t, "activity_type": a });
    assert!(matches!(
        vgd_income(&row("CAPITAL_GAIN_DISTRIBUTION", "capital_gain_long")),
        IncomeKind::CapitalGainLong
    ));
    assert!(matches!(
        vgd_income(&row("DIVIDEND_OR_INTEREST", "dividend")),
        IncomeKind::Dividend
    ));
    match vgd_income(&row("CAPITAL_GAIN_DISTRIBUTION", "capital_gain")) {
        IncomeKind::Unclassified(why) => assert!(why.starts_with("vgd row"), "{why}"),
        other => panic!("{other:?}"),
    }
    assert_eq!(
        ira_positions::fid_ira("EMPLOYER_PLAN"),
        Some(ira_positions::IraClass::NotIra)
    );
    let plan = json!({ "registration": "EMPLOYER_PLAN", "is_retirement": true });
    assert_eq!((stamps::VGD.tax)(&plan), (stamps::FID.tax)(&plan));
    let taxable = json!({ "registration": "INDIVIDUAL", "is_retirement": false });
    assert_eq!((stamps::VGD.tax)(&taxable), (stamps::FID.tax)(&taxable));
}

#[test]
fn only_fid_and_vgd_ask_for_their_distribution_types() {
    assert_eq!(SCHW.income_feed.types(), ["DIVIDEND_OR_INTEREST"]);
    assert_eq!(ETRD.income_feed.types(), ["DIVIDEND_OR_INTEREST"]);
    assert_eq!(VGD.income_feed.types(), FID.income_feed.types());
    assert_eq!(
        FID.income_feed.types(),
        [
            "DIVIDEND_OR_INTEREST",
            "CAPITAL_GAIN_DISTRIBUTION",
            "TAX_EXEMPT_INTEREST",
            "RETURN_OF_CAPITAL",
            "TAX_WITHHOLDING"
        ]
    );
}

/// fid's `TAX_WITHHOLDING` activities, each its own kind under that type
/// only.
#[test]
fn fid_tax_withholding_activities_are_their_own_kinds() {
    let typed =
        |t: &str, activity: &str| fid_income(&json!({ "type": t, "activity_type": activity }));
    for (activity, kind) in [
        ("foreign_tax", IncomeKind::ForeignTax),
        ("federal_withholding", IncomeKind::BackupWithholding),
        ("state_withholding", IncomeKind::StateWithholding(None)),
        ("nonresident_tax", IncomeKind::NonresidentWithholding),
    ] {
        assert!(kind.is_tax_withheld());
        assert_eq!(typed("TAX_WITHHOLDING", activity), kind, "{activity}");
        assert!(matches!(
            typed("DIVIDEND_OR_INTEREST", activity),
            IncomeKind::Unclassified(_)
        ));
    }
    assert!(!IncomeKind::Dividend.is_tax_withheld());
}

/// Tax withheld read by its phrase, on Schwab's descriptions and
/// E*TRADE's wording: a fund's name with "tax" in it names none, and a
/// tax withheld of no stated kind refuses.
#[test]
fn tax_withheld_is_read_by_its_phrase() {
    let read = |d: &str| income_by_description(&json!({ "description": d }));
    for (description, kind) in [
        ("FOREIGN TAX PAID SAMPLE INTL ETF", IncomeKind::ForeignTax),
        ("FOREIGN TAX WITHHELD", IncomeKind::ForeignTax),
        ("BACKUP WITHHOLDING", IncomeKind::BackupWithholding),
        ("FED TAX W/H SAMPLE CORP", IncomeKind::BackupWithholding),
        ("FEDERAL TAX WITHHELD", IncomeKind::BackupWithholding),
        ("STATE TAX W/H", IncomeKind::StateWithholding(None)),
        ("NRA TAX ADJ", IncomeKind::NonresidentWithholding),
        ("NON-RESIDENT TAX", IncomeKind::NonresidentWithholding),
    ] {
        assert_eq!(read(description), kind, "{description}");
    }
    assert!(matches!(
        read("TAX WITHHELD"),
        IncomeKind::Unclassified(e) if e.contains("does not state")
    ));
    for name_only in [
        "SAMPLE TAX MANAGED FUND",
        "SAMPLE FOREIGN TAX-ADVANTAGED FUND",
        "SAMPLE TAX-EXEMPT BOND ETF",
    ] {
        assert_eq!(read(name_only), IncomeKind::Dividend, "{name_only}");
    }

    let etrd = |wording: &str, kind: &str| {
        etrd_income(
            &json!({ "type": "DIVIDEND_OR_INTEREST", "activity_type": wording,
                                 "income_kind": kind, "description": "DUMMY CORP" }),
        )
    };
    assert_eq!(
        etrd("Foreign Tax Paid On Dividend", "dividend"),
        IncomeKind::ForeignTax
    );
    assert_eq!(
        etrd("Backup Withholding On Interest", "interest"),
        IncomeKind::BackupWithholding
    );
}

/// The state a state-tax row names, read beside its phrase: before it or
/// after it, by code or by name, never from the security's name or
/// symbol, and never when the wording names none or two.
#[test]
fn a_state_tax_row_names_its_state_beside_the_phrase() {
    let state = |row: Value| named_state(&row);
    for (description, want) in [
        ("STATE TAX W/H MA", Some("MA")),
        ("MA STATE TAX W/H", Some("MA")),
        ("STATE TAX WITHHELD - MASSACHUSETTS", Some("MA")),
        ("NEW YORK STATE TAX WITHHELD", Some("NY")),
        ("WEST VIRGINIA STATE TAX W/H", Some("WV")),
        ("STATE TAX W/H (Cash)", None),
        ("STATE TAX W/H", None),
        ("STATE TAX W/H MA NY", Some("MA")),
        ("NY STATE TAX W/H MA", None),
        ("MASSACHUSETTS MUNI FUND DIVIDEND", None),
    ] {
        assert_eq!(
            state(json!({ "description": description })).as_deref(),
            want,
            "{description}"
        );
    }
    // fid's shape: the security's name and its symbol are taken out, so
    // neither reads as the state; the state beside the phrase still does.
    let fid = |description: &str, security: &str, symbol: &str| {
        state(
            json!({ "description": description, "security_description": security,
                          "symbol": symbol, "activity_type": "state_withholding",
                          "items": [{ "symbol": symbol }] }),
        )
    };
    assert_eq!(
        fid(
            "STATE TAX W/H MASSACHUSETTS MUNI FUND (EXMAX) (Cash)",
            "MASSACHUSETTS MUNI FUND",
            "EXMAX"
        ),
        None
    );
    assert_eq!(
        fid(
            "STATE TAX W/H SAMPLE CARD CO (MA) (Cash)",
            "SAMPLE CARD CO",
            "MA"
        ),
        None,
        "a ticker that spells a code"
    );
    assert_eq!(
        fid(
            "STATE TAX W/H MA EXAMPLE INTERNATIONAL ETF (EXINT) (Cash)",
            "EXAMPLE INTERNATIONAL ETF",
            "EXINT"
        )
        .as_deref(),
        Some("MA")
    );
    // etrd's wording is read too.
    assert_eq!(
        state(json!({ "activity_type": "MA State Tax Withholding",
                          "description": "DUMMY CORP" }))
        .as_deref(),
        Some("MA")
    );
}
