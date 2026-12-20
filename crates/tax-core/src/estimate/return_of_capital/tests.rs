use super::*;
use crate::estimate::account_tax::AccountTax;
use crate::estimate::holdings::TaxLot;

fn roc(provider: &str, symbol: Option<&str>, date: &str, cents: i64) -> IncomeRow {
    IncomeRow {
        provider: provider.into(),
        date: date.into(),
        symbol: symbol.map(str::to_string),
        kind: IncomeKind::ReturnOfCapital,
        amount: Amount::from_cents(cents),
        withholding: Amount::ZERO,
        account: AccountTax::Household,
    }
}

fn position(symbol: &str, qty: &str, basis_cents: i64) -> SymbolPosition {
    SymbolPosition {
        provider: "fid".into(),
        symbol: symbol.into(),
        quantity: Some(qty.into()),
        market_value: None,
        cost_basis: Some(Amount::from_cents(basis_cents)),
        unrealized: None,
        basis_known: true,
        lots: Vec::new(),
        as_of: None,
        account: AccountTax::Household,
    }
}

fn lot(acquired: &str, qty: &str, basis_cents: i64) -> TaxLot {
    TaxLot {
        acquired: Some(acquired.into()),
        quantity: Some(qty.into()),
        cost_basis: Some(Amount::from_cents(basis_cents)),
        market_value: None,
        unrealized: None,
    }
}

fn snap<'a>(date: &'a str, rows: &'a [SymbolPosition]) -> Side<'a> {
    Side::Capture(Snapshot {
        date,
        rows: Some(rows),
    })
}

/// A 2026 payment checked with nothing known of the years around it.
fn chk(p: &Payment, before: Side, after: Side) -> Check {
    check(p, &window(2026, p, &Neighbours::default()), before, after)
}

#[test]
fn payments_are_the_households_by_symbol() {
    let mut ira = roc("fid", Some("SMPLT"), "2026-03-15", 500);
    ira.account = AccountTax::Retirement;
    let rows = [
        roc("fid", Some("SMPLT"), "2026-06-15", 700),
        roc("fid", Some("SMPLT"), "2026-03-15", 700),
        ira,
        roc("etrd", None, "2026-04-01", 300),
        IncomeRow {
            kind: IncomeKind::Dividend,
            ..roc("fid", Some("SMPLT"), "2026-03-15", 900)
        },
    ];
    let (payments, no_symbol) = payments(&rows);
    assert_eq!(
        payments,
        [Payment {
            provider: "fid".into(),
            symbol: "SMPLT".into(),
            amount: Amount::from_cents(1_400),
            dates: vec!["2026-03-15".into(), "2026-06-15".into()],
        }]
    );
    assert_eq!(no_symbol, [("etrd".to_string(), Amount::from_cents(300))]);
}

#[test]
fn the_bracket_is_strictly_around_the_payments() {
    let p = Payment {
        provider: "fid".into(),
        symbol: "SMPLT".into(),
        amount: Amount::from_cents(1_400),
        dates: vec!["2026-03-15".into(), "2026-06-15".into()],
    };
    let dates: Vec<String> = ["2026-07-01", "2026-06-15", "2026-03-15", "2026-03-01"]
        .map(String::from)
        .to_vec();
    let w = window(2026, &p, &Neighbours::default());
    assert_eq!(
        bracket(&dates, &p, &w),
        (Pick::At("2026-03-01"), Pick::At("2026-07-01"))
    );
    // A capture on the last payment's day is not after it.
    assert_eq!(
        bracket(&dates[1..], &p, &w),
        (Pick::At("2026-03-01"), Pick::Missing)
    );
    assert_eq!(
        bracket(&dates[..3], &p, &w),
        (Pick::Missing, Pick::At("2026-07-01"))
    );
}

fn payment() -> Payment {
    Payment {
        provider: "fid".into(),
        symbol: "SMPLT".into(),
        amount: Amount::from_cents(2_000),
        dates: vec!["2026-03-15".into()],
    }
}

/// A position compared whole: unchanged quantity, unchanged basis is
/// named; a basis that fell is not; a changed quantity cannot be read.
#[test]
fn a_whole_position_is_compared_when_its_quantity_held() {
    let p = payment();
    let before = [position("SMPLT", "100", 500_000)];
    let same = [position("SMPLT", "100", 500_000)];
    let c = chk(&p, snap("2026-03-01", &before), snap("2026-04-01", &same));
    assert_eq!(
        c.outcome,
        Outcome::NotMoved {
            unmoved: vec![Unmoved {
                acquired: None,
                quantity: "100".into(),
                basis: Amount::from_cents(500_000),
            }]
        }
    );
    let n = notes(&[c], &[], &[]).join("\n");
    for says in [
        "$20.00 of return of capital (1099-DIV box 3) was paid on SMPLT at fid (2026-03-15)",
        "did not fall between its positions captures of 2026-03-01 and 2026-04-01",
        "the position (100 shares, basis $5000.00)",
        "§ 301(c)(2), § 1016(a)(4)",
        "No lot is adjusted here",
    ] {
        assert!(n.contains(says), "{says}: {n}");
    }

    let fell = [position("SMPLT", "100", 498_000)];
    let c = chk(&p, snap("2026-03-01", &before), snap("2026-04-01", &fell));
    assert_eq!(
        c.outcome,
        Outcome::Moved {
            drop: Amount::from_cents(2_000)
        }
    );
    assert!(notes(&[c], &[], &[]).is_empty());

    let bought = [position("SMPLT", "110", 560_000)];
    let c = chk(&p, snap("2026-03-01", &before), snap("2026-04-01", &bought));
    let Outcome::Unchecked { reason } = &c.outcome else {
        panic!("{c:?}")
    };
    assert!(reason.contains("100 to 110 shares"), "{reason}");
}

/// Lots matched by acquisition date and quantity: each lot that kept
/// its basis is named; a lot bought or sold between is not compared.
#[test]
fn published_lots_are_compared_one_by_one() {
    let p = payment();
    let with_lots = |lots: Vec<TaxLot>| SymbolPosition {
        provider: "etrd".into(),
        lots,
        ..position("SMPLT", "150", 0)
    };
    let before = [with_lots(vec![
        lot("2025-01-10", "100", 500_000),
        lot("2025-06-01", "50", 300_000),
    ])];
    let after = [with_lots(vec![
        lot("2025-01-10", "100", 498_700),
        lot("2025-06-01", "50", 300_000),
        lot("2026-03-20", "10", 60_000),
    ])];
    let p = Payment {
        provider: "etrd".into(),
        ..p
    };
    let c = chk(&p, snap("2026-03-01", &before), snap("2026-04-01", &after));
    assert_eq!(c.moved_lots, 1);
    assert_eq!(
        c.outcome,
        Outcome::NotMoved {
            unmoved: vec![Unmoved {
                acquired: Some("2025-06-01".into()),
                quantity: "50".into(),
                basis: Amount::from_cents(300_000),
            }]
        }
    );
    assert!(notes(&[c], &[], &[])[0]
        .contains("the lot acquired 2025-06-01 (50 shares, basis $3000.00)"));

    // No lot in both captures: nothing to read.
    let sold = [with_lots(vec![lot("2026-03-20", "10", 60_000)])];
    let c = chk(&p, snap("2026-03-01", &before), snap("2026-04-01", &sold));
    assert_eq!(c.outcome.status(), "unchecked");
}

/// Lots that cannot be told apart (one acquisition date, one quantity), or
/// that state no basis, are not compared; when no compared lot stayed
/// flat, the check is unchecked rather than moved, since a lot whose basis
/// did not fall could be among them.
#[test]
fn lots_that_cannot_be_compared_never_read_as_moved() {
    let p = Payment {
        provider: "etrd".into(),
        ..payment()
    };
    let with_lots = |lots: Vec<TaxLot>| SymbolPosition {
        provider: "etrd".into(),
        lots,
        ..position("SMPLT", "250", 0)
    };
    let twins = |basis: i64| {
        vec![
            lot("2025-01-10", "100", 500_000),
            lot("2025-06-01", "50", basis),
            lot("2025-06-01", "50", basis),
        ]
    };
    let before = [with_lots(twins(300_000))];
    let fell = [with_lots(vec![
        lot("2025-01-10", "100", 498_700),
        lot("2025-06-01", "50", 300_000),
        lot("2025-06-01", "50", 300_000),
    ])];
    let c = chk(&p, snap("2026-03-01", &before), snap("2026-04-01", &fell));
    let Outcome::Unchecked { reason } = &c.outcome else {
        panic!("{:?}", c.outcome);
    };
    assert!(
        reason.contains("1 lot(s) fell, but 2 lot(s) of the earlier capture could not be compared"),
        "{reason}"
    );

    // A lot with no basis in the earlier capture is not compared either.
    let mut no_basis = lot("2025-06-01", "50", 0);
    no_basis.cost_basis = None;
    let before = [with_lots(vec![lot("2025-01-10", "100", 500_000), no_basis])];
    let c = chk(&p, snap("2026-03-01", &before), snap("2026-04-01", &fell));
    assert_eq!(c.outcome.status(), "unchecked");

    // Ambiguous only in the later capture: the earlier lot is not compared.
    let before = [with_lots(vec![
        lot("2025-01-10", "100", 500_000),
        lot("2025-06-01", "50", 300_000),
    ])];
    let c = chk(&p, snap("2026-03-01", &before), snap("2026-04-01", &fell));
    assert_eq!(c.outcome.status(), "unchecked");

    // A lot the later capture states no basis for is not compared either.
    let mut later_no_basis = lot("2025-06-01", "50", 0);
    later_no_basis.cost_basis = None;
    let later = [with_lots(vec![
        lot("2025-01-10", "100", 498_700),
        later_no_basis,
    ])];
    let c = chk(&p, snap("2026-03-01", &before), snap("2026-04-01", &later));
    assert_eq!(c.outcome.status(), "unchecked");

    // Every lot compared and fallen: moved.
    let after = [with_lots(vec![
        lot("2025-01-10", "100", 498_700),
        lot("2025-06-01", "50", 299_000),
    ])];
    let c = chk(&p, snap("2026-03-01", &before), snap("2026-04-01", &after));
    assert_eq!(
        c.outcome,
        Outcome::Moved {
            drop: Amount::from_cents(2_300)
        }
    );
}

/// The holes are named, never read as a basis that moved or did not.
#[test]
fn what_the_captures_cannot_answer_is_unchecked() {
    let p = payment();
    let before = [position("SMPLT", "100", 500_000)];
    let reason = |c: Check| match c.outcome {
        Outcome::Unchecked { reason } => reason,
        other => panic!("{other:?}"),
    };
    assert!(reason(chk(&p, Side::Missing, snap("2026-04-01", &before)))
        .contains("no positions capture of fid is from before 2026-03-15"));
    assert!(reason(chk(&p, snap("2026-03-01", &before), Side::Missing))
        .contains("from after 2026-03-15"));
    // fid's newest capture serves an export from before the payment.
    let mut stale = position("SMPLT", "100", 500_000);
    stale.as_of = Some("2026-03-10".into());
    let c = chk(
        &p,
        snap("2026-03-01", &before),
        snap("2026-04-01", &[stale]),
    );
    assert_eq!(c.after.as_deref(), Some("2026-03-10"));
    assert!(reason(c).contains("is as of 2026-03-10, not after 2026-03-15"));
    // Sold before the newest capture.
    assert!(reason(chk(
        &p,
        snap("2026-03-01", &before),
        snap("2026-04-01", &[])
    ))
    .contains("holds no SMPLT"));
    // No basis at the broker.
    let mut unknown = position("SMPLT", "100", 500_000);
    unknown.basis_known = false;
    assert!(reason(chk(
        &p,
        snap("2026-03-01", &before),
        snap("2026-04-01", &[unknown])
    ))
    .contains("no cost basis"));
    // An unreadable capture.
    let unread = Side::Capture(Snapshot {
        date: "2026-04-01",
        rows: None,
    });
    assert!(reason(chk(&p, snap("2026-03-01", &before), unread))
        .contains("capture of 2026-04-01 could not be read"));
    // A retirement position is not the household's to compare.
    let mut ira = position("SMPLT", "100", 500_000);
    ira.account = AccountTax::Retirement;
    assert!(reason(chk(
        &p,
        snap("2026-03-01", &[ira]),
        snap("2026-04-01", &before)
    ))
    .contains("holds no SMPLT"));

    let n = notes(&[], &[("etrd".into(), Amount::from_cents(300))], &[]);
    assert_eq!(
        n,
        [
            "$3.00 of return of capital at etrd names no symbol, so no position's basis can \
              be checked against it"
        ]
    );
}

/// An unreadable positions store costs the check, not the surface:
/// every payment is listed unchecked, with the read's error, and the
/// read is named under `unread` with its code. The notes name it once,
/// through each payment, while a neighbouring year's miss gets its own.
#[test]
fn an_unreadable_positions_store_leaves_each_payment_unchecked() {
    let checks = unread_checks(&[payment()], "listing failed");
    assert_eq!(checks.len(), 1);
    assert_eq!(checks[0].outcome.status(), "unchecked");
    let store = Unread {
        code: UnreadCode::PositionsStore,
        path: Some("positions/".into()),
        error: "listing failed".into(),
        sentence: "the positions captures could not be read (listing failed)".into(),
    };
    let neighbour = Unread {
        code: UnreadCode::NeighbourIncome,
        path: None,
        error: "torn".into(),
        sentence: "the 2025 income capture of fid could not be read".into(),
    };
    assert_eq!(
        notes(&checks, &[], &[store.clone(), neighbour.clone()]),
        [
            "the 2025 income capture of fid could not be read",
            "$20.00 of return of capital paid on SMPLT at fid (2026-03-15) is not checked \
              against the broker's basis: the positions captures could not be read (listing \
              failed)"
        ]
    );
    let v = value(&checks, &[], &[store, neighbour]);
    assert_eq!(v["payments"][0]["status"], "unchecked");
    assert!(v["payments"][0]["before"].is_null());
    assert_eq!(
        v["unread"],
        json!([
            { "code": "positions_store", "path": "positions/", "error": "listing failed" },
            { "code": "neighbour_income", "error": "torn" },
        ])
    );
    assert_eq!(value(&[], &[], &[])["unread"], json!([]));
}

/// A missing quantity and a missing basis are told apart, each named
/// with the capture it is missing from.
#[test]
fn a_missing_quantity_and_a_missing_basis_are_named_apart() {
    let p = payment();
    let before = [position("SMPLT", "100", 500_000)];
    let reason = |c: Check| match c.outcome {
        Outcome::Unchecked { reason } => reason,
        other => panic!("{other:?}"),
    };
    let mut no_qty = position("SMPLT", "100", 500_000);
    no_qty.quantity = None;
    let r = reason(chk(
        &p,
        snap("2026-03-01", &before),
        snap("2026-04-01", &[no_qty]),
    ));
    assert_eq!(r, "the capture of 2026-04-01 states no quantity for it");
    let mut no_basis = position("SMPLT", "100", 500_000);
    no_basis.cost_basis = None;
    let r = reason(chk(
        &p,
        snap("2026-03-01", &[no_basis]),
        snap("2026-04-01", &before),
    ));
    assert_eq!(r, "the capture of 2026-03-01 states no cost basis for it");
}

/// The store's part, as `positions::return_of_capital_checks` does it:
/// the window, the bracket, then the check over the captures `rows`.
fn checked(
    year: u16,
    p: &Payment,
    n: &Neighbours,
    captures: &[(&str, &[SymbolPosition])],
) -> Check {
    let w = window(year, p, n);
    let mut dates: Vec<String> = captures.iter().map(|(d, _)| d.to_string()).collect();
    dates.sort_by(|a, b| b.cmp(a));
    let (before, after) = bracket(&dates, p, &w);
    let side = |pick: Pick| match pick {
        Pick::At(d) => {
            let rows = captures.iter().find(|(c, _)| *c == d).map(|(_, r)| *r);
            Side::Capture(Snapshot {
                date: captures.iter().find(|(c, _)| *c == d).unwrap().0,
                rows,
            })
        }
        Pick::Missing => Side::Missing,
        Pick::Outside(d) => Side::Outside(captures.iter().find(|(c, _)| *c == d).unwrap().0),
    };
    check(p, &w, side(before), side(after))
}

/// A capture from a later tax year can already reflect that year's
/// return of capital: it never stands in for this year's "after".
#[test]
fn a_later_years_capture_does_not_check_this_years_payment() {
    let p = Payment {
        dates: vec!["2026-07-15".into()],
        ..payment()
    };
    let held = [position("SMPLT", "110", 110_000)];
    // The broker lowered the basis by the 2027 return of capital only.
    let dropped = [position("SMPLT", "110", 109_000)];
    let none = Neighbours::default();
    let c = checked(
        2026,
        &p,
        &none,
        &[("2026-07-01", &held), ("2027-03-01", &dropped)],
    );
    assert_eq!(c.outcome.status(), "unchecked", "{c:?}");
    let Outcome::Unchecked { reason } = &c.outcome else {
        unreachable!()
    };
    assert!(
        reason.contains(
            "the only positions capture of fid after 2026-07-15 is from 2027-03-01, which \
                 falls in a later tax year past 2027-02-15"
        ),
        "{reason}"
    );
    assert_eq!(c.after.as_deref(), Some("2027-03-01"));

    // Inside the season, but after the next year's payment on the symbol.
    let next = Neighbours {
        next: vec![Payment {
            dates: vec!["2027-01-10".into()],
            ..payment()
        }],
        ..Neighbours::default()
    };
    let c = checked(
        2026,
        &p,
        &next,
        &[("2026-07-01", &held), ("2027-01-20", &dropped)],
    );
    let Outcome::Unchecked { reason } = &c.outcome else {
        panic!("{c:?}")
    };
    assert!(
        reason.contains("on or after the next return of capital on SMPLT (2027-01-10)"),
        "{reason}"
    );
    // Before the next payment, inside the season: compared.
    let c = checked(
        2026,
        &p,
        &next,
        &[("2026-07-01", &held), ("2027-01-05", &dropped)],
    );
    assert_eq!(c.outcome.status(), "moved", "{c:?}");
    // A capture inside the year is taken over a later one.
    let c = checked(
        2026,
        &p,
        &none,
        &[
            ("2026-07-01", &held),
            ("2026-09-01", &held),
            ("2027-03-01", &dropped),
        ],
    );
    assert_eq!(c.outcome.status(), "not_moved", "{c:?}");
    assert_eq!(c.after.as_deref(), Some("2026-09-01"));
}

/// A "before" capture counts only after the prior year's adjustment
/// season (through February 15) where the prior year paid a return of
/// capital on the symbol or its income captures were not read: a later
/// capture can show the broker posting the prior year's adjustment,
/// which is not this year's payment. A prior year read with none on the
/// symbol leaves the whole prior year.
#[test]
fn a_before_capture_counts_only_after_the_prior_years_adjustment_season() {
    let p = Payment {
        dates: vec!["2026-07-15".into()],
        ..payment()
    };
    // The broker posts the 2025 adjustment between the two captures:
    // the drop is 2025's, not the 2026 payment's.
    let held = [position("SMPLT", "100", 100_000)];
    let fell = [position("SMPLT", "100", 99_000)];
    let late_2025: [(&str, &[SymbolPosition]); 2] = [("2025-12-20", &held), ("2026-08-01", &fell)];
    let january: [(&str, &[SymbolPosition]); 2] = [("2026-01-20", &held), ("2026-08-01", &fell)];
    let reason = |c: Check| match c.outcome {
        Outcome::Unchecked { reason } => reason,
        other => panic!("{other:?}"),
    };
    // Nothing known of 2025 at fid: a 2025 payment, and its pending
    // adjustment, cannot be ruled out.
    let unread = Neighbours::default();
    for captures in [&late_2025, &january] {
        let r = reason(checked(2026, &p, &unread, captures));
        assert!(
            r.contains(
                "on or before 2026-02-15, and no 2025 income capture of fid shows \
                            whether SMPLT paid a return of capital in 2025"
            ),
            "{r}"
        );
        assert!(r.contains("no capture before the payment is clean"), "{r}");
    }
    // fid's 2025 captures read, with a return of capital on SMPLT.
    let mut paid = Neighbours::default();
    paid.prior_providers.insert("fid".into());
    paid.prior = vec![Payment {
        dates: vec!["2025-06-20".into(), "2025-09-20".into()],
        ..payment()
    }];
    for captures in [&late_2025, &january] {
        let r = reason(checked(2026, &p, &paid, captures));
        assert!(
            r.contains(
                "on or before 2026-02-15: the broker's adjustment for the return of \
                            capital of 2025-09-20 on SMPLT may still have been pending"
            ),
            "{r}"
        );
    }
    // The season's last day is still inside it; the day after is clean.
    let on = [("2026-02-15", &held[..]), ("2026-08-01", &fell[..])];
    assert_eq!(checked(2026, &p, &paid, &on).outcome.status(), "unchecked");
    let after = [("2026-02-16", &held[..]), ("2026-08-01", &fell[..])];
    let c = checked(2026, &p, &paid, &after);
    assert_eq!(c.outcome.status(), "moved", "{c:?}");
    assert_eq!(c.before.as_deref(), Some("2026-02-16"));
    // A newer capture inside the window is taken over an older one.
    let both = [
        ("2025-12-20", &held[..]),
        ("2026-03-01", &held[..]),
        ("2026-08-01", &fell[..]),
    ];
    assert_eq!(
        checked(2026, &p, &paid, &both).before.as_deref(),
        Some("2026-03-01")
    );
    // A payment inside the season leaves no clean "before" at all.
    let early = Payment {
        dates: vec!["2026-01-15".into()],
        ..payment()
    };
    let r = reason(checked(2026, &early, &paid, &late_2025));
    assert!(
        r.contains("before 2026-01-15 is as of 2025-12-20, on or before 2026-02-15"),
        "{r}"
    );
    // Read, with no 2025 return of capital on SMPLT: nothing is pending,
    // so the late-2025 capture is compared.
    let mut none = paid.clone();
    none.prior.clear();
    assert_eq!(
        checked(2026, &p, &none, &late_2025).outcome.status(),
        "moved"
    );
    // ...but not one from before the prior year.
    let r = reason(checked(
        2026,
        &p,
        &none,
        &[("2024-12-01", &held), ("2026-08-01", &fell)],
    ));
    assert!(
        r.contains("is as of 2024-12-01, more than a tax year earlier"),
        "{r}"
    );
    // A self-dated export older than the floor is outside it too.
    let mut stale = position("SMPLT", "100", 100_000);
    stale.as_of = Some("2026-02-01".into());
    let stale = [stale];
    let r = reason(checked(
        2026,
        &p,
        &paid,
        &[("2026-03-01", &stale), ("2026-08-01", &fell)],
    ));
    assert!(
        r.contains("is as of 2026-02-01, on or before 2026-02-15: the broker's adjustment"),
        "{r}"
    );
}

#[test]
fn sales_of_shares_held_through_a_payment_are_named() {
    let payments = [Payment {
        provider: "fid".into(),
        symbol: "SMPLT".into(),
        amount: Amount::from_cents(2_000),
        dates: vec!["2026-03-15".into(), "2026-06-15".into()],
    }];
    let pair = |opened: &str, closed: &str| Pair {
        provider: "fid:1111".into(),
        symbol: "SMPLT".into(),
        opened: opened.into(),
        closed: closed.into(),
        quantity: 10_000_000,
        open_cash: Amount::ZERO,
        close_cash: Amount::ZERO,
        short_sale: false,
        term: crate::estimate::realized::Term::Short,
        section_1256: None,
        wash_disallowed: Amount::ZERO,
        wash_basis: Amount::ZERO,
        wash_tacked_days: 0,
        span: crate::estimate::realized::Span::Year,
        transfer: false,
        restated: None,
    };
    let sold = sold_across(
        &payments,
        &[
            pair("2026-01-05", "2026-04-01"), // through the first
            pair("2026-03-20", "2026-05-01"), // between: none
            pair("2026-03-15", "2026-07-01"), // opened on the first: the second only
        ],
    );
    assert_eq!(sold.len(), 2);
    assert_eq!(sold[0].dates, ["2026-03-15"]);
    assert_eq!(sold[0].provider, "fid");
    assert_eq!(sold[1].dates, ["2026-06-15"]);
    let n = sold_note(&sold).unwrap();
    for says in [
        "from the trade prices, which a return of capital does not lower",
        "SMPLT 10 shares at fid bought 2026-01-05 and sold 2026-04-01 (held through the \
             return of capital of 2026-03-15)",
        "no lot is adjusted here",
    ] {
        assert!(n.contains(says), "{says}: {n}");
    }
    assert!(sold_note(&[]).is_none());

    // A sale restated by a later 2-for-1 split names the shares it sold.
    let mut split = pair("2026-01-05", "2026-04-01");
    split.quantity = 20_000_000;
    split.restated = crate::estimate::realized::Ratio::of(2, 1);
    let sold = sold_across(&payments, &[split]);
    assert_eq!(sold[0].quantity, "10");

    // A lot carried in from 2025, sold this year: the earlier year's
    // payment names it too, and the amounts of both years add.
    let earlier = Payment {
        dates: vec!["2025-09-15".into()],
        amount: Amount::from_cents(1_500),
        ..payments[0].clone()
    };
    let both = [earlier, payments[0].clone()];
    let sold = sold_across(&both, &[pair("2025-06-01", "2026-04-01")]);
    assert_eq!(sold[0].dates, ["2025-09-15", "2026-03-15"]);
    assert_eq!(sold[0].return_of_capital, Amount::from_cents(3_500));

    // A payment recorded at schw names fid's lot held through its date:
    // the fund paid every share then, so a lot moved in kind (in any year,
    // over any number of moves) or held where no income was read is named.
    let at_schw = Payment {
        provider: "schw".into(),
        ..payments[0].clone()
    };
    let sold = sold_across(&[at_schw], &[pair("2026-01-05", "2026-07-01")]);
    assert_eq!(sold[0].provider, "fid");
    assert_eq!(sold[0].dates, ["2026-03-15", "2026-06-15"]);
}

/// The JSON every surface publishes: a moved check's `basis_drop`, a
/// not-moved check's `unmoved`, the `no_symbol` entries, and each sale
/// in `sold_value`.
#[test]
fn the_published_json_carries_each_outcome() {
    let check = |outcome: Outcome, moved_lots: usize| Check {
        payment: payment(),
        before: Some("2026-03-01".into()),
        after: Some("2026-04-01".into()),
        outcome,
        moved_lots,
    };
    let checks = [
        check(
            Outcome::Moved {
                drop: Amount::from_cents(1_300),
            },
            2,
        ),
        check(
            Outcome::NotMoved {
                unmoved: vec![Unmoved {
                    acquired: Some("2025-06-01".into()),
                    quantity: "50".into(),
                    basis: Amount::from_cents(300_000),
                }],
            },
            1,
        ),
    ];
    let no_symbol = [("schw".to_string(), Amount::from_cents(4_500))];
    let v = value(&checks, &no_symbol, &[]);
    assert_eq!(
        v["payments"][0],
        json!({
            "provider": "fid",
            "symbol": "SMPLT",
            "return_of_capital": { "amount": "20.00", "currency": "USD" },
            "dates": ["2026-03-15"],
            "before": "2026-03-01",
            "after": "2026-04-01",
            "status": "moved",
            "moved_lots": 2,
            "basis_drop": { "amount": "13.00", "currency": "USD" },
        })
    );
    assert_eq!(v["payments"][1]["status"], "not_moved");
    assert_eq!(
        v["payments"][1]["unmoved"],
        json!([{ "acquired": "2025-06-01", "quantity": "50", "basis": { "amount": "3000.00", "currency": "USD" } }])
    );
    assert_eq!(
        v["no_symbol"],
        json!([{ "provider": "schw", "return_of_capital": { "amount": "45.00", "currency": "USD" } }])
    );
    let sold = [SoldAcross {
        provider: "fid".into(),
        symbol: "SMPLT".into(),
        opened: "2026-01-05".into(),
        closed: "2026-04-01".into(),
        quantity: "10".into(),
        dates: vec!["2026-03-15".into()],
        return_of_capital: Amount::from_cents(2_000),
    }];
    assert_eq!(
        sold_value(&sold),
        json!([{
            "provider": "fid",
            "symbol": "SMPLT",
            "opened": "2026-01-05",
            "closed": "2026-04-01",
            "quantity": "10",
            "dates": ["2026-03-15"],
            "return_of_capital": { "amount": "20.00", "currency": "USD" },
        }])
    );
}

/// A row dated with a time is held as its day, so a capture from the
/// payment's own day is neither side of it.
#[test]
fn a_datetime_payment_is_held_as_its_day() {
    let (paid, _) = payments(&[
        roc("fid", Some("SMPLT"), "2026-03-15T14:30:00Z", 1_000),
        roc("fid", Some("SMPLT"), "2026-03-15", 1_000),
    ]);
    assert_eq!(paid[0].dates, ["2026-03-15"]);
    let w = window(2026, &paid[0], &Neighbours::default());
    let dates = vec![
        "2026-04-01".to_string(),
        "2026-03-15".to_string(),
        "2026-03-01".to_string(),
    ];
    assert_eq!(
        bracket(&dates, &paid[0], &w),
        (Pick::At("2026-03-01"), Pick::At("2026-04-01"))
    );
}
