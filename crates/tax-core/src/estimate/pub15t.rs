//! IRS Pub. 15-T employer federal income tax withholding: Worksheet 1A over
//! the annual percentage-method schedules. The one home for that rule —
//! `tax paycheck`, the withholding checkup's W-4 lever and the pull's
//! 401(k)-limit step-up all read it from here.
//!
//! **Where the schedules come from.** Pub. 15-T builds its tables from the
//! year's brackets and standard deduction: the STANDARD schedule starts at
//! the standard deduction less Worksheet 1A line 1g ($12,900 MFJ, $8,600
//! otherwise) and adds each bracket top; the Step 2 CHECKBOX schedule starts
//! at half the standard deduction and adds half of each top, rounded half up
//! to the dollar; column C accumulates over the unrounded rows, rounded to
//! the cent. [`Schedules::for_year`] uses the **transcribed** tables when the
//! params file carries them (a confirmed year: the published rows are the
//! authority) and **constructs** them from the params' brackets otherwise (a
//! pending year, before Pub. 15-T publishes). The test
//! `the_construction_reproduces_every_transcribed_row` holds the two
//! together: for TY2026 the construction reproduces every published row.
//!
//! Pure arithmetic over [`Params`]; the command layer supplies the W-4 read
//! off a paystub and the pay frequency.

use super::amount::{Amount, Rate};
use super::params::{ByW4, Params, WithholdingRow};
use super::{FilingStatus, W4Status};

/// The Form W-4 elections Worksheet 1A reads.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct W4 {
    pub status: W4Status,
    /// Step 2(c): the multiple-jobs box.
    pub step2: bool,
    /// Step 3: the annual dependent and other credits amount.
    pub dependents: Amount,
    /// Step 4(a): other annual income.
    pub other_income: Amount,
    /// Step 4(b): annual deductions beyond the standard deduction.
    pub deductions: Amount,
    /// Step 4(c): extra withholding per check.
    pub extra: Amount,
    /// Allowances on a 2019-or-earlier W-4 — `Some` switches Worksheet 1A to
    /// its legacy lines (1j–1l) and ignores Steps 2–4(b).
    pub allowances: Option<u32>,
}

impl W4 {
    /// A 2020-or-later W-4 with only the status box filled in.
    #[cfg(test)]
    pub fn plain(status: W4Status) -> W4 {
        W4 {
            status,
            step2: false,
            dependents: Amount::ZERO,
            other_income: Amount::ZERO,
            deductions: Amount::ZERO,
            extra: Amount::ZERO,
            allowances: None,
        }
    }
}

/// Which annual percentage-method schedule a W-4 lands in.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Schedule {
    Standard,
    Checkbox,
}

impl Schedule {
    pub fn as_str(self) -> &'static str {
        match self {
            Schedule::Standard => "standard",
            Schedule::Checkbox => "checkbox",
        }
    }
}

/// The bracket table a W-4 box's schedule is built from.
fn bracket_status(status: W4Status) -> FilingStatus {
    match status {
        W4Status::Mfj => FilingStatus::Mfj,
        W4Status::Single => FilingStatus::Single,
        W4Status::Hoh => FilingStatus::Hoh,
    }
}

/// A year's Worksheet 1A inputs: the line 1g and 1k amounts and both
/// annual schedules.
#[derive(Debug, Clone)]
pub struct Schedules {
    pub step2_adjustment: ByW4<Amount>,
    pub legacy_allowance: Amount,
    pub standard: ByW4<Vec<WithholdingRow>>,
    pub checkbox: ByW4<Vec<WithholdingRow>>,
}

impl Schedules {
    /// Whether the params carry the year's transcribed tables — the one
    /// place the transcribed-vs-constructed choice is made.
    fn transcribed(p: &Params) -> bool {
        let pw = &p.payroll_withholding.value;
        pw.standard.is_some() && pw.checkbox.is_some()
    }

    /// The `(block, code, message)` of every pending parameter block the
    /// year's schedules rest on: `payroll_withholding` (lines 1g and 1k, and
    /// the tables when transcribed), plus `ordinary_brackets` and
    /// `standard_deduction` when the tables are constructed from them. Every
    /// consumer of the schedules discloses through this list (the params.rs
    /// rule: a pending figure never moves a number silently).
    pub fn pending_params(p: &Params) -> Vec<(&'static str, String, String)> {
        let mut blocks = vec![(
            "payroll_withholding",
            p.payroll_withholding.pending_warning("payroll_withholding"),
        )];
        if !Schedules::transcribed(p) {
            blocks.push((
                "ordinary_brackets",
                p.ordinary_brackets.pending_warning("ordinary_brackets"),
            ));
            blocks.push((
                "standard_deduction",
                p.standard_deduction.pending_warning("standard_deduction"),
            ));
        }
        blocks
            .into_iter()
            .filter_map(|(name, w)| w.map(|(code, message)| (name, code, message)))
            .collect()
    }

    /// The transcribed tables when the params carry them, else the
    /// construction.
    pub fn for_year(p: &Params) -> Schedules {
        let pw = &p.payroll_withholding.value;
        match (&pw.standard, &pw.checkbox) {
            (Some(standard), Some(checkbox)) => Schedules {
                step2_adjustment: pw.step2_adjustment.clone(),
                legacy_allowance: pw.legacy_allowance,
                standard: standard.clone(),
                checkbox: checkbox.clone(),
            },
            _ => Schedules::construct(p),
        }
    }

    /// Build both schedules from the params' brackets and standard deduction
    /// (the module doc's construction).
    pub fn construct(p: &Params) -> Schedules {
        let pw = &p.payroll_withholding.value;
        let build = |status: W4Status, schedule: Schedule| -> Vec<WithholdingRow> {
            let fs = bracket_status(status);
            let brackets = p.ordinary_brackets.value.get(fs);
            let std = i128::from(p.standard_deduction.value.get(fs).cents());
            // Doubled cents, so a half-dollar row stays exact.
            let (start2, top_scale) = match schedule {
                Schedule::Standard => {
                    let adj = i128::from(pw.step2_adjustment.get(status).cents());
                    (2 * (std - adj), 2)
                }
                Schedule::Checkbox => (std, 1),
            };
            let mut edges = vec![0i128, start2];
            edges.extend(
                brackets
                    .iter()
                    .filter_map(|b| b.up_to)
                    .map(|t| start2 + top_scale * i128::from(t.cents())),
            );
            let mut rates = vec![Rate::from_millionths(0)];
            rates.extend(brackets.iter().map(|b| b.rate));
            let mut acc: i128 = 0;
            edges
                .iter()
                .enumerate()
                .map(|(i, edge)| {
                    if i > 0 {
                        acc += (edge - edges[i - 1]) * i128::from(rates[i - 1].millionths());
                    }
                    WithholdingRow {
                        at_least: Amount::from_cents(((edge + 100).div_euclid(200) * 100) as i64),
                        base: Amount::from_cents((acc + 1_000_000).div_euclid(2_000_000) as i64),
                        rate: rates[i],
                    }
                })
                .collect()
        };
        let by = |schedule: Schedule| ByW4 {
            mfj: build(W4Status::Mfj, schedule),
            single: build(W4Status::Single, schedule),
            hoh: build(W4Status::Hoh, schedule),
        };
        Schedules {
            step2_adjustment: pw.step2_adjustment.clone(),
            legacy_allowance: pw.legacy_allowance,
            standard: by(Schedule::Standard),
            checkbox: by(Schedule::Checkbox),
        }
    }
}

/// Worksheet 1A, line by line, for one check.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FederalWorksheet {
    /// Line 1a: taxable wages this period (gross less pretax deferrals and
    /// cafeteria-plan deductions).
    pub taxable_wages: Amount,
    /// Line 1b.
    pub periods: u32,
    /// Line 1c.
    pub annual_wages: Amount,
    /// Line 1i (or 1l on a legacy W-4): the Adjusted Annual Wage Amount.
    pub adjusted_annual_wage: Amount,
    pub schedule: Schedule,
    /// The status whose table was read (a legacy head-of-household W-4 reads
    /// the single table, per the Step 2 note).
    pub table_status: W4Status,
    /// Lines 2b, 2c and 2d: the matching row.
    pub row_at_least: Amount,
    pub row_base: Amount,
    pub row_rate: Rate,
    /// Line 2g: tentative annual withholding.
    pub tentative_annual: Amount,
    /// Line 2h: tentative withholding this period.
    pub tentative: Amount,
    /// Line 3b: the Step 3 credits spread per period.
    pub credits: Amount,
    /// Line 3c: withholding before the Step 4(c) extra — the regular figure.
    pub regular: Amount,
    /// Line 4a.
    pub extra: Amount,
    /// Line 4b: the amount withheld.
    pub withhold: Amount,
}

/// `amount ÷ n`, rounded half up to the cent (the worksheet's per-period
/// divisions).
fn per_period(amount: Amount, n: i64) -> Amount {
    let c = amount.cents() as i128;
    let n = n as i128;
    let q = (2 * c + n).div_euclid(2 * n);
    Amount::from_cents(q as i64)
}

/// Worksheet 1A for one check of `taxable_wages` on a payroll of `periods`
/// checks a year.
pub fn federal_withholding(
    s: &Schedules,
    w4: &W4,
    taxable_wages: Amount,
    periods: u32,
) -> FederalWorksheet {
    let n = i64::from(periods.max(1));
    let annual_wages = Amount::from_cents(taxable_wages.cents() * n);
    let (adjusted, schedule, table_status) = match w4.allowances {
        Some(count) => {
            let allowance = Amount::from_cents(s.legacy_allowance.cents() * i64::from(count));
            let status = match w4.status {
                W4Status::Hoh => W4Status::Single,
                st => st,
            };
            (
                (annual_wages - allowance).clamp_low(),
                Schedule::Standard,
                status,
            )
        }
        None => {
            let line_1e = annual_wages + w4.other_income;
            let line_1g = if w4.step2 {
                Amount::ZERO
            } else {
                *s.step2_adjustment.get(w4.status)
            };
            let schedule = if w4.step2 {
                Schedule::Checkbox
            } else {
                Schedule::Standard
            };
            (
                (line_1e - (w4.deductions + line_1g)).clamp_low(),
                schedule,
                w4.status,
            )
        }
    };
    let rows: &[WithholdingRow] = match schedule {
        Schedule::Standard => s.standard.get(table_status),
        Schedule::Checkbox => s.checkbox.get(table_status),
    };
    let row = rows.iter().rev().find(|r| adjusted >= r.at_least);
    let (row_at_least, row_base, row_rate) = match row {
        Some(r) => (r.at_least, r.base, r.rate),
        None => (Amount::ZERO, Amount::ZERO, Rate::from_millionths(0)),
    };
    let tentative_annual = row_base + row_rate.apply(adjusted - row_at_least);
    let tentative = per_period(tentative_annual, n);
    let credits = if w4.allowances.is_some() {
        Amount::ZERO
    } else {
        per_period(w4.dependents, n)
    };
    let regular = (tentative - credits).clamp_low();
    FederalWorksheet {
        taxable_wages,
        periods,
        annual_wages,
        adjusted_annual_wage: adjusted,
        schedule,
        table_status,
        row_at_least,
        row_base,
        row_rate,
        tentative_annual,
        tentative,
        credits,
        regular,
        extra: w4.extra,
        withhold: regular + w4.extra,
    }
}

/// Tentative annual withholding (Worksheet 1A line 2g) on `annual_wages`.
/// Step 3 credits and the Step 4(c) extra are left out: they are constants,
/// and a caller pricing a wage CHANGE takes a difference of two of these,
/// where a constant cancels ([`withholding_step`]).
pub fn annual_withholding(s: &Schedules, w4: &W4, annual_wages: Amount) -> Amount {
    federal_withholding(s, w4, annual_wages, 1).tentative_annual
}

/// How much one check's regular federal withholding rises when its
/// withholding wages rise by `increase` (e.g. a 401(k) deferral that stops):
/// the difference of [`annual_withholding`] at the two wage levels
/// annualized over `periods` pay periods, de-annualized (truncated to the
/// cent) and floored at zero. `per_check_wages` is the check's federal
/// withholding wages (gross − pretax deductions).
pub fn withholding_step(
    s: &Schedules,
    w4: &W4,
    periods: i64,
    per_check_wages: Amount,
    increase: Amount,
) -> Amount {
    let periods = periods.max(1);
    let annual = |per_check: Amount| Amount::from_cents(per_check.cents() * periods);
    let before = annual_withholding(s, w4, annual(per_check_wages));
    let after = annual_withholding(s, w4, annual(per_check_wages + increase));
    Amount::from_cents((after - before).cents() / periods).clamp_low()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn amt(s: &str) -> Amount {
        Amount::parse(s).unwrap()
    }

    fn s2026() -> Schedules {
        Schedules::for_year(&Params::load(2026).unwrap())
    }

    /// The construction reproduces every transcribed row, in every year that
    /// carries a transcription — for TY2026 that is the proof the formula
    /// and the published Pub. 15-T agree, row by row.
    #[test]
    fn the_construction_reproduces_every_transcribed_row() {
        let mut transcribed_years = 0;
        for year in super::super::params::supported_years() {
            let p = Params::load(year).unwrap();
            if !Schedules::transcribed(&p) {
                continue;
            }
            let given = Schedules::for_year(&p);
            transcribed_years += 1;
            let built = Schedules::construct(&p);
            for status in [W4Status::Mfj, W4Status::Single, W4Status::Hoh] {
                for (name, a, b) in [
                    (
                        "standard",
                        given.standard.get(status),
                        built.standard.get(status),
                    ),
                    (
                        "checkbox",
                        given.checkbox.get(status),
                        built.checkbox.get(status),
                    ),
                ] {
                    assert_eq!(a.len(), b.len(), "TY{year} {name} {status:?}");
                    for (i, (x, y)) in a.iter().zip(b).enumerate() {
                        let at = format!("TY{year} {name} {status:?} row {i}");
                        assert_eq!(x.at_least, y.at_least, "{at}");
                        assert_eq!(x.base, y.base, "{at}");
                        assert_eq!(x.rate, y.rate, "{at}");
                    }
                }
            }
        }
        assert!(
            transcribed_years >= 1,
            "TY2026 carries the published tables"
        );
    }

    /// TY2027 has no Pub. 15-T yet: its schedules are constructed from its
    /// brackets and standard deduction. Those are transcribed from Rev. Proc.
    /// 2026-35, so only the carried-forward worksheet lines are pending; a
    /// year whose brackets and standard deduction are still projected names
    /// them too.
    #[test]
    fn a_pending_year_constructs_its_schedules() {
        let names = |p: &Params| -> Vec<&'static str> {
            Schedules::pending_params(p)
                .into_iter()
                .map(|(n, _, _)| n)
                .collect()
        };
        let p = Params::load(2027).unwrap();
        assert!(!Schedules::transcribed(&p));
        let s = Schedules::for_year(&p);
        assert_eq!(names(&p), vec!["payroll_withholding"]);
        let projected =
            Params::load_with_pending(2027, &["ordinary_brackets", "standard_deduction"]);
        assert_eq!(
            names(&projected),
            vec![
                "payroll_withholding",
                "ordinary_brackets",
                "standard_deduction"
            ]
        );
        assert!(names(&Params::load(2026).unwrap()).is_empty());
        // 33,200 MFJ standard deduction − 12,900 = 20,300; half of it starts
        // the checkbox table. Head of household: 24,925 − 8,600 = 16,325.
        assert_eq!(s.standard.get(W4Status::Mfj)[1].at_least, amt("20300"));
        assert_eq!(s.checkbox.get(W4Status::Mfj)[1].at_least, amt("16600"));
        assert_eq!(s.standard.get(W4Status::Hoh)[1].at_least, amt("16325"));
        assert!(Schedules::transcribed(&Params::load(2026).unwrap()));
    }

    /// Worksheet 1A by hand: MFJ, Step 2 unchecked, semimonthly, $5,000 of
    /// taxable wages. 1c = 120,000; less the $12,900 line 1g = 107,100; the
    /// 2026 row at $44,100 withholds $2,480 + 12% × 63,000 = $10,040 a year;
    /// ÷ 24 = $418.33.
    #[test]
    fn worksheet_1a_standard_schedule() {
        let w = federal_withholding(&s2026(), &W4::plain(W4Status::Mfj), amt("5000"), 24);
        assert_eq!(w.annual_wages, amt("120000"));
        assert_eq!(w.adjusted_annual_wage, amt("107100"));
        assert_eq!(w.schedule, Schedule::Standard);
        assert_eq!(w.row_at_least, amt("44100"));
        assert_eq!(w.tentative_annual, amt("10040"));
        assert_eq!(w.tentative, amt("418.33"));
        assert_eq!(w.withhold, amt("418.33"));
    }

    /// Step 2 checked: no line 1g, the checkbox table. Single, biweekly,
    /// $2,000: 52,000 lands on the $33,250 row → $2,900 + 22% × 18,750 =
    /// $7,025 a year; ÷ 26 = $270.19. Step 3 $2,600 → $100 a check; Step 4(c)
    /// $25 on top.
    #[test]
    fn worksheet_1a_checkbox_schedule_credits_and_extra() {
        let w4 = W4 {
            step2: true,
            dependents: amt("2600"),
            extra: amt("25"),
            ..W4::plain(W4Status::Single)
        };
        let w = federal_withholding(&s2026(), &w4, amt("2000"), 26);
        assert_eq!(w.schedule, Schedule::Checkbox);
        assert_eq!(w.adjusted_annual_wage, amt("52000"));
        assert_eq!(w.tentative_annual, amt("7025"));
        assert_eq!(w.tentative, amt("270.19"));
        assert_eq!(w.credits, amt("100"));
        assert_eq!(w.regular, amt("170.19"));
        assert_eq!(w.withhold, amt("195.19"));
    }

    /// Steps 4(a) and 4(b) move the adjusted wage; credits cannot push the
    /// regular figure below zero.
    #[test]
    fn worksheet_1a_other_income_deductions_and_credit_floor() {
        let w4 = W4 {
            other_income: amt("1000"),
            deductions: amt("3000"),
            dependents: amt("100000"),
            ..W4::plain(W4Status::Single)
        };
        let w = federal_withholding(&s2026(), &w4, amt("1000"), 12);
        // 12,000 + 1,000 − (3,000 + 8,600) = 1,400: under the $7,500 row.
        assert_eq!(w.adjusted_annual_wage, amt("1400"));
        assert_eq!(w.tentative, Amount::ZERO);
        assert_eq!(w.regular, Amount::ZERO);
    }

    /// A 2019-or-earlier W-4: allowances × $4,300 off the annual wage, the
    /// STANDARD table, and head of household reads the single table.
    #[test]
    fn worksheet_1a_legacy_allowances() {
        let w4 = W4 {
            allowances: Some(2),
            step2: true,
            dependents: amt("5000"),
            ..W4::plain(W4Status::Hoh)
        };
        let w = federal_withholding(&s2026(), &w4, amt("3000"), 24);
        assert_eq!(w.adjusted_annual_wage, amt("63400"));
        assert_eq!(w.schedule, Schedule::Standard);
        assert_eq!(w.table_status, W4Status::Single);
        // $5,800 + 22% × (63,400 − 57,900) = $7,010; ÷ 24 = $292.08; Step 3
        // does not apply to a legacy form.
        assert_eq!(w.tentative_annual, amt("7010"));
        assert_eq!(w.withhold, amt("292.08"));
    }

    #[test]
    fn annual_withholding_reads_line_2g() {
        let s = s2026();
        let mfj = W4::plain(W4Status::Mfj);
        // 150,000 − 12,900 = 137,100 → $11,600 + 22% × 17,000 = $15,340.
        assert_eq!(annual_withholding(&s, &mfj, amt("150000")), amt("15340"));
        // Step 2 checkbox: 150,000 on the $121,800 row → $17,966 + 24% ×
        // 28,200 = $24,734.
        let checkbox = W4 {
            step2: true,
            ..mfj.clone()
        };
        assert_eq!(
            annual_withholding(&s, &checkbox, amt("150000")),
            amt("24734")
        );
        // Step 4(b) deductions lower the wage the table reads.
        let four_b = W4 {
            deductions: amt("10000"),
            ..mfj.clone()
        };
        assert_eq!(annual_withholding(&s, &four_b, amt("160000")), amt("15340"));
        // Below the table's first taxed row: nothing withheld.
        assert_eq!(annual_withholding(&s, &mfj, amt("30000")), Amount::ZERO);
    }

    #[test]
    fn the_withholding_step_prices_the_increase_at_the_bracket_it_lands_in() {
        let s = s2026();
        let mfj = W4::plain(W4Status::Mfj);
        // Semimonthly (24) 8,500 → 204,000/yr (191,100 adjusted, the 22%
        // row); +1,000/check → +24,000/yr still in 22% → 5,280/yr → 220.
        assert_eq!(
            withholding_step(&s, &mfj, 24, amt("8500"), amt("1000")),
            amt("220")
        );
        // Crossing a row: 10,000/check → 227,100 adjusted; +24,000 → 3,600
        // × 22% + 20,400 × 24% = 5,688/yr → 237/check.
        assert_eq!(
            withholding_step(&s, &mfj, 24, amt("10000"), amt("1000")),
            amt("237")
        );
    }
}
