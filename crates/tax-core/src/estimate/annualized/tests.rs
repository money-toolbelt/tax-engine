//! Schedule AI and the § 6654 penalty. **All figures are synthetic.**

use super::*;
use crate::estimate::engine::compute as engine_compute;
use crate::estimate::params::Params;
use crate::estimate::scenario::Scenario;

fn params() -> Params {
    Params::load(2026).expect("committed TY2026 params parse")
}

fn scenario(json: &str) -> Scenario {
    serde_json::from_str(json).expect("test scenario parses")
}

fn money(s: &str) -> Amount {
    Amount::parse(s).unwrap()
}

/// The year's estimate with Schedule AI attached, as `estimate::analyses`
/// builds it.
fn compute(p: &Params, s: &Scenario, as_of: &str) -> Estimate {
    let mut e = engine_compute(p, s, as_of);
    attach(p, &s.effective_figures(), as_of, &mut e);
    e
}

fn ai(e: &Estimate) -> &Annualized {
    e.annualized
        .as_ref()
        .expect("a top-level estimate carries Schedule AI")
}

/// The factor table (Schedule AI lines 2, 5 and 18): every factor is 12 ÷
/// the period's months, so evenly received income annualizes back to the
/// year; the applicable percentages are 90% in quarter steps
/// (§ 6654(d)(2)(B)(i), (C)(ii)); the periods end on the last day of
/// March, May, August and December.
#[test]
fn the_factor_table_is_twelve_over_the_months_and_ninety_percent_in_quarters() {
    let p = params();
    let t = &p.annualized_installment.value;
    assert_eq!(t.period_months, [3, 5, 8, 12]);
    let rate = |s: &str| Rate::parse(s).unwrap();
    assert_eq!(t.factors, [rate("4"), rate("2.4"), rate("1.5"), rate("1")]);
    assert_eq!(
        t.applicable_pct,
        [rate("0.225"), rate("0.45"), rate("0.675"), rate("0.9")]
    );
    for i in 0..4 {
        assert_eq!(
            t.factors[i].millionths() * i64::from(t.period_months[i]),
            12_000_000
        );
        assert_eq!(
            t.applicable_pct[i].millionths() * 4,
            900_000 * (i as i64 + 1),
            "column {i}"
        );
    }
    let ends: Vec<String> = t.period_ends(2026).map(dates::fmt_iso).to_vec();
    assert_eq!(
        ends,
        ["2026-03-31", "2026-05-31", "2026-08-31", "2026-12-31"]
    );
    assert!(!p.annualized_installment.is_pending());
}

/// Even income: Schedule AI reproduces the regular method exactly — each
/// column annualizes to the year's tax, so line 21 equals line 22 and the
/// penalty is the same. Holds both with no dates at all (everything spread
/// evenly) and with a dated stream that happens to be even.
#[test]
fn even_income_makes_schedule_ai_equal_the_regular_method() {
    let undated = scenario(
        r#"{
          "schema": "estimate-scenario/v1",
          "filing_status": "single",
          "wages": "120000",
          "federal_withholding_ytd": "6000"
        }"#,
    );
    let dated = scenario(
        r#"{
          "schema": "estimate-scenario/v1",
          "filing_status": "single",
          "wages": "120000",
          "federal_withholding_ytd": "6000",
          "period_income": {
            "wages": {
              "source": "paystub",
              "through": "2026-09-30",
              "cumulative": ["30000", "50000", "80000", "120000"]
            }
          }
        }"#,
    );
    for s in [undated, dated] {
        let e = compute(&params(), &s, "2026-10-01");
        let a = ai(&e);
        assert_eq!(a.columns.len(), 4);
        for c in &a.columns {
            assert_eq!(c.annualized_tax, e.total_liability.clamp_low(), "{c:?}");
            assert_eq!(c.required, c.regular_installment, "{c:?}");
            assert_eq!(c.carried_reduction, Amount::ZERO);
        }
        assert!(a.regular.total.is_positive(), "the case is short: {a:?}");
        assert_eq!(a.annualized.total, a.regular.total);
        assert!(!a.lowers_penalty);
        assert_eq!(a.savings, Amount::ZERO);
    }
}

/// Lumpy income: a large short-term gain realized in December. The regular
/// method asks for a quarter of the year's tax from April on and prices
/// every short quarter; Schedule AI sees no gain in the first three
/// periods, asks only for the wages' share there, and recaptures the
/// skipped amounts into the January installment (§ 6654(d)(2)(A)(ii)) —
/// so the same total is required, later, and the penalty falls.
#[test]
fn a_december_gain_makes_schedule_ai_lower_the_penalty() {
    let s = scenario(
        r#"{
          "schema": "estimate-scenario/v1",
          "filing_status": "single",
          "wages": "100000",
          "federal_withholding_ytd": "14000",
          "short_term_gains": "200000",
          "period_income": {
            "short_term_gains": {
              "source": "trades",
              "through": "2026-12-31",
              "cumulative": ["0", "0", "0", "200000"]
            }
          }
        }"#,
    );
    let e = compute(&params(), &s, "2026-10-01");
    let a = ai(&e);
    let cols = &a.columns;

    // Columns 1–3 tax the wages alone; column 4 is the whole year.
    for c in &cols[..3] {
        assert!(c.annualized_tax < cols[3].annualized_tax, "{c:?}");
        assert!(c.required < c.regular_installment, "{c:?}");
    }
    assert_eq!(cols[3].annualized_tax, e.total_liability);
    // Line 23 carries each column's unused regular amount forward ...
    for i in 1..4 {
        assert_eq!(
            cols[i].carried_reduction,
            cols[i - 1].regular_with_recapture - cols[i - 1].required
        );
        assert_eq!(
            cols[i].regular_with_recapture,
            cols[i].regular_installment + cols[i].carried_reduction
        );
    }
    // ... so the January installment recaptures everything skipped: both
    // methods require the same total.
    let ai_total: Amount = cols.iter().map(|c| c.required).sum();
    let regular_total: Amount = cols.iter().map(|c| c.regular_installment).sum();
    assert_eq!(ai_total, regular_total);
    assert_eq!(cols[3].required, cols[3].annualized_installment);

    assert!(a.regular.total.is_positive());
    assert!(a.annualized.total < a.regular.total, "{a:?}");
    assert!(a.lowers_penalty);
    assert_eq!(a.savings, a.regular.total - a.annualized.total);
    assert!(a.explain.contains("box C"), "{}", a.explain);
    // The early quarters are covered by withholding under Schedule AI.
    for row in &a.annualized.rows[..3] {
        assert_eq!(row.underpayment, Amount::ZERO, "{row:?}");
    }
    // The gains are dated; the undated wages are named as spread evenly.
    let basis = |f: &str| a.figures.iter().find(|b| b.field == f).unwrap().basis;
    assert_eq!(basis("short_term_gains"), Basis::Dated);
    assert_eq!(basis("wages"), Basis::Prorated);
    let w = e
        .warnings
        .iter()
        .find(|w| w.code == "annualized_prorated")
        .expect("named");
    assert!(w.message.contains("wages"), "{}", w.message);
    assert!(!w.message.contains("short_term_gains"), "{}", w.message);
}

/// A figure larger than its dated stream: the difference is undated and
/// spread evenly (it annualizes to itself), and the basis says so.
#[test]
fn the_part_of_a_figure_its_series_misses_is_spread_evenly() {
    let s = scenario(
        r#"{
          "schema": "estimate-scenario/v1",
          "filing_status": "single",
          "short_term_gains": "50000",
          "period_income": {
            "short_term_gains": {
              "source": "trades",
              "through": "2026-09-30",
              "cumulative": ["10000", "10000", "10000", "40000"]
            }
          }
        }"#,
    );
    let f = &s.figures;
    let col0 = column_figures(f, 0, Rate::parse("4").unwrap());
    // 10,000 × 4 dated + 10,000 undated.
    assert_eq!(col0.short_term_gains, money("50000"));
    assert!(col0.period_income.is_none());
    let col3 = column_figures(f, 3, Rate::parse("1").unwrap());
    assert_eq!(col3.short_term_gains, money("50000"));
    let e = compute(&params(), &s, "2026-10-01");
    let b = &ai(&e).figures[0];
    assert_eq!(b.basis, Basis::PartlyDated);
    assert_eq!(b.undated, money("10000"));
}

/// The penalty worksheet: simple interest per day at the quarter's rate ÷
/// 365, from the due date until the payment that settles it.
///
/// ```text
/// 1,000 short on 2026-04-15, paid 2026-06-15: 61 days at 6% (Q2 2026)
///   1,000 × 0.06 × 61 / 365 = 10.0274 → 10.03
/// 1,000 short on 2026-04-15, never paid: through 2027-04-15
///   76 days at 6% (Apr 16 – Jun 30) + 289 days at 7% (Jul 1 – Apr 15)
///   1,000 × (0.06 × 76 + 0.07 × 289) / 365 = 67.9178 → 67.92
/// ```
#[test]
fn the_penalty_is_simple_interest_by_day_until_paid() {
    let p = params();
    let due = &p.estimated_tax_due_dates.value;
    let pen = &p.underpayment_penalty.value;
    let required = [money("1000"), Amount::ZERO, Amount::ZERO, Amount::ZERO];
    let pay = |date: &str| EstimatedPayment {
        date: date.into(),
        amount: money("1000"),
    };
    let mut projected = false;
    let paid = penalty(
        &required,
        due,
        Amount::ZERO,
        &[pay("2026-06-15")],
        pen,
        &mut projected,
    );
    assert_eq!(paid.total, money("10.03"));
    assert_eq!(paid.rows[0].underpayment, money("1000"));
    assert!(!projected);

    let open = penalty(&required, due, Amount::ZERO, &[], pen, &mut projected);
    assert_eq!(open.total, money("67.92"));
    assert!(
        projected,
        "January–April 2027 is priced at a projected rate"
    );

    // Withholding is deemed paid on the due dates in equal parts: 4,000
    // covers 1,000 on each date, so nothing is ever short.
    let mut flag = false;
    let even = penalty(&[money("1000"); 4], due, money("4000"), &[], pen, &mut flag);
    assert_eq!(even.total, Amount::ZERO);
}

/// A later payment settles the OLDEST shortfall first (Form 2210 Part III).
#[test]
fn a_payment_goes_to_the_oldest_underpayment_first() {
    let p = params();
    let due = &p.estimated_tax_due_dates.value;
    let pen = &p.underpayment_penalty.value;
    let mut flag = false;
    let r = penalty(
        &[money("1000"), money("1000"), Amount::ZERO, Amount::ZERO],
        due,
        Amount::ZERO,
        &[EstimatedPayment {
            date: "2026-06-15".into(),
            amount: money("1000"),
        }],
        pen,
        &mut flag,
    );
    // The June payment pays April's 1,000 (61 days, 10.03); June's 1,000
    // then stays open from 2026-06-15 to 2027-04-15.
    assert_eq!(r.rows[0].penalty, money("10.03"));
    assert_eq!(r.rows[1].underpayment, money("1000"));
    assert!(r.rows[1].penalty.is_positive());
}
