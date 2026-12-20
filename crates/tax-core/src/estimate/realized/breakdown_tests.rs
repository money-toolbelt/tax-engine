use super::*;

fn amt(s: &str) -> Amount {
    Amount::parse(s).unwrap()
}

/// A long sale of `symbol` in `book`: bought for `cost`, sold on `closed`
/// for `proceeds`.
fn sale(book: &str, symbol: &str, closed: &str, cost: &str, proceeds: &str, term: Term) -> Pair {
    Pair {
        provider: book.into(),
        symbol: symbol.into(),
        opened: "2025-01-02".into(),
        closed: closed.into(),
        quantity: 1_000_000,
        open_cash: -amt(cost),
        close_cash: amt(proceeds),
        short_sale: false,
        term,
        section_1256: None,
        wash_disallowed: Amount::ZERO,
        wash_basis: Amount::ZERO,
        wash_tacked_days: 0,
        span: Span::Year,
        transfer: false,
        restated: None,
    }
}

fn figure(pairs: Vec<Pair>) -> RealizedYtd {
    let mut r = compute(&[], "2026-12-31");
    r.pairs = pairs;
    r
}

#[test]
fn every_month_is_present_and_each_sale_lands_in_its_close_month() {
    let mut washed = sale(
        "fid",
        "SAMPA",
        "2026-03-09",
        "500.00",
        "400.00",
        Term::Short,
    );
    washed.wash_disallowed = amt("100.00");
    let r = figure(vec![
        sale(
            "fid",
            "SAMPA",
            "2026-03-02",
            "100.00",
            "150.25",
            Term::Short,
        ),
        washed,
        sale("rhd", "SAMPB", "2026-07-31", "200.00", "260.00", Term::Long),
        sale(
            "rhd",
            "SAMPB",
            "2026-07-01T15:00:00Z",
            "10.00",
            "5.00",
            Term::Unknown,
        ),
    ]);
    let months = by_month(&r, 2026);
    assert_eq!(months.len(), 12);
    assert_eq!(months[0].month, "2026-01");
    assert_eq!(months[11].month, "2026-12");
    assert_eq!(
        months[2].short_term,
        amt("50.25"),
        "the washed loss counts as none"
    );
    assert_eq!(months[2].wash_disallowed, amt("100.00"));
    // An unknown holding period counts as short, as the figure does.
    assert_eq!(months[6].short_term, amt("-5.00"));
    assert_eq!(months[6].long_term, amt("60.00"));
    for m in [0, 1, 3, 4, 5, 7, 8, 9, 10, 11] {
        assert_eq!(months[m].short_term, Amount::ZERO);
        assert_eq!(months[m].long_term, Amount::ZERO);
        assert_eq!(months[m].wash_disallowed, Amount::ZERO);
    }
}

/// A sale whose date names no month of the year is December's, so the
/// months still add up.
#[test]
fn a_sale_dated_outside_the_year_counts_in_december() {
    let r = figure(vec![sale(
        "fid",
        "SAMPA",
        "?",
        "1.00",
        "3.00",
        Term::Unknown,
    )]);
    let months = by_month(&r, 2026);
    assert_eq!(months[11].short_term, amt("2.00"));
}

/// § 1256 nets split 60/40 so that the parts add to the year's one
/// rounding: three months of 0.01 each are 0.03 for the year, of which
/// 0.02 is long (60% rounded half away from zero), not 0.01 + 0.01 + 0.01.
#[test]
fn section_1256_parts_add_up_to_the_years_split() {
    let mut pairs = Vec::new();
    for (closed, symbol) in [
        ("2026-01-15", "SPX A"),
        ("2026-02-15", "SPX B"),
        ("2026-03-15", "SPX C"),
    ] {
        let mut p = sale("schw", symbol, closed, "1.00", "1.01", Term::Short);
        p.section_1256 = Some(Section1256Kind::IndexOption);
        pairs.push(p);
    }
    let r = figure(pairs);
    let months = by_month(&r, 2026);
    let long: Amount = months.iter().map(|m| m.long_term).sum();
    let short: Amount = months.iter().map(|m| m.short_term).sum();
    assert_eq!(long, section_1256_long_part(amt("0.03")));
    assert_eq!(short + long, amt("0.03"));
    let books = breakdown(&r);
    let s: Vec<&Section1256Sales> = books[0]
        .symbols
        .iter()
        .map(|s| s.sales.section_1256.as_ref().unwrap())
        .collect();
    assert_eq!(s.iter().map(|s| s.long_term_gain).sum::<Amount>(), long);
    assert_eq!(s.iter().map(|s| s.short_term_gain).sum::<Amount>(), short);
    assert_eq!(books[0].totals.long_term_gain(), long);
}

/// Each book and symbol carries Form 8949's columns by term: a short
/// sale's proceeds are its opening sale's, a replacement's deferred loss
/// is in its basis, and gain is proceeds − basis + disallowed.
#[test]
fn the_breakdown_carries_each_symbols_columns_by_term() {
    let mut short_sale = sale("rhd", "SAMPB", "2026-05-01", "0", "0", Term::Short);
    short_sale.short_sale = true;
    short_sale.open_cash = amt("300.00");
    short_sale.close_cash = amt("-280.00");
    let mut replacement = sale(
        "fid",
        "SAMPA",
        "2026-06-01",
        "400.00",
        "450.00",
        Term::Short,
    );
    replacement.wash_basis = amt("100.00");
    let mut washed = sale(
        "fid",
        "SAMPA",
        "2026-04-01",
        "500.00",
        "400.00",
        Term::Short,
    );
    washed.wash_disallowed = amt("100.00");
    let r = figure(vec![
        replacement,
        washed,
        short_sale,
        sale("fid", "SAMPA", "2026-08-01", "100.00", "130.00", Term::Long),
    ]);
    let books = breakdown(&r);
    assert_eq!(
        books.iter().map(|b| b.book.as_str()).collect::<Vec<_>>(),
        ["fid", "rhd"]
    );
    let fid = &books[0].symbols[0].sales;
    assert_eq!(
        fid.short_term,
        Sales {
            proceeds: amt("850.00"),
            cost_basis: amt("1000.00"),
            gain: amt("-50.00"),
            wash_disallowed: amt("100.00"),
            loss_deferred: amt("100.00"),
        }
    );
    assert_eq!(fid.long_term.gain, amt("30.00"));
    assert!(fid.section_1256.is_none());
    let rhd = &books[1].symbols[0].sales.short_term;
    assert_eq!(
        (rhd.proceeds, rhd.cost_basis, rhd.gain),
        (amt("300.00"), amt("280.00"), amt("20.00"))
    );
    for b in &books {
        for s in &b.symbols {
            for part in [&s.sales.short_term, &s.sales.long_term] {
                assert_eq!(
                    part.gain,
                    part.proceeds - part.cost_basis + part.wash_disallowed
                );
            }
        }
    }
}

/// What every book and month adds up to: the figure's own short-term and
/// long-term gain, and the pairs' disallowed loss.
pub(crate) fn assert_reconciles(r: &RealizedYtd, year: u16) {
    let months = by_month(r, year);
    assert_eq!(
        months.iter().map(|m| m.short_term).sum::<Amount>(),
        r.short_term
    );
    assert_eq!(
        months.iter().map(|m| m.long_term).sum::<Amount>(),
        r.long_term
    );
    let disallowed: Amount = r.pairs.iter().map(|p| p.wash_disallowed).sum();
    assert_eq!(
        months.iter().map(|m| m.wash_disallowed).sum::<Amount>(),
        disallowed
    );
    let books = breakdown(r);
    assert_eq!(
        books
            .iter()
            .map(|b| b.totals.short_term_gain())
            .sum::<Amount>(),
        r.short_term
    );
    assert_eq!(
        books
            .iter()
            .map(|b| b.totals.long_term_gain())
            .sum::<Amount>(),
        r.long_term
    );
    let s1256: Amount = books
        .iter()
        .filter_map(|b| b.totals.section_1256.as_ref())
        .map(|s| s.sales.gain)
        .sum();
    assert_eq!(s1256, r.section_1256.matched_pl);
    for b in &books {
        let mut sum = ByTerm::default();
        for s in &b.symbols {
            sum.absorb(&s.sales);
        }
        assert_eq!(sum, b.totals, "{}", b.book);
    }
}
