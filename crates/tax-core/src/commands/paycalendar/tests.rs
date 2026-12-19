use super::*;

#[test]
fn pay_frequency_parses_loosely_and_refuses_the_unknown() {
    assert_eq!(
        PayFrequency::parse("SemiMonthly"),
        Some(PayFrequency::SemiMonthly)
    );
    assert_eq!(
        PayFrequency::parse("semi_monthly"),
        Some(PayFrequency::SemiMonthly)
    );
    assert_eq!(
        PayFrequency::parse("Bi-Weekly"),
        Some(PayFrequency::BiWeekly)
    );
    assert_eq!(
        PayFrequency::parse("biweekly"),
        Some(PayFrequency::BiWeekly)
    );
    assert_eq!(PayFrequency::parse("WEEKLY"), Some(PayFrequency::Weekly));
    assert_eq!(PayFrequency::parse("Monthly"), Some(PayFrequency::Monthly));
    // Unknown cadences refuse rather than guess.
    assert_eq!(PayFrequency::parse("Quarterly"), None);
    assert_eq!(PayFrequency::parse(""), None);
}

#[test]
fn semimonthly_remaining_checks_derive_the_cycle_from_the_observed_day() {
    // Observed the 20th ⇒ a 5th/20th cycle. After Aug 20 the year holds
    // Sep–Dec × 2 = 8 checks.
    let n = remaining_checks(PayFrequency::SemiMonthly, (2026, 8, 20), 2026);
    assert_eq!(n, Some(8));
    // Observed the 5th of the same month ⇒ the Aug 20 check still counts.
    let n = remaining_checks(PayFrequency::SemiMonthly, (2026, 8, 5), 2026);
    assert_eq!(n, Some(9));
    // Observed the 15th ⇒ the 15th/last-day cycle: Aug 31, then Sep–Dec
    // × 2 = 9.
    let n = remaining_checks(PayFrequency::SemiMonthly, (2026, 8, 15), 2026);
    assert_eq!(n, Some(9));
    // A last-day observation reads the same cycle (Sep 15, Sep 30, …
    // Dec 15, Dec 31 = 8 after Aug 31) — in a 30-day month too.
    let n = remaining_checks(PayFrequency::SemiMonthly, (2026, 8, 31), 2026);
    assert_eq!(n, Some(8));
    let n = remaining_checks(PayFrequency::SemiMonthly, (2026, 9, 30), 2026);
    assert_eq!(n, Some(6));
}

/// The October checkup the plan check exists for: a semimonthly stub on
/// the 5th leaves Oct 20, Nov 5, Nov 20, Dec 5 and Dec 20.
#[test]
fn a_semimonthly_stub_on_october_5_leaves_five_checks() {
    assert_eq!(
        remaining_checks(PayFrequency::SemiMonthly, (2026, 10, 5), 2026),
        Some(5)
    );
    assert_eq!(
        cycle_label(PayFrequency::SemiMonthly, (2026, 10, 5)),
        "semimonthly, paydays the 5th and the 20th"
    );
    // A 15th moved to Friday the 13th for a weekend counts from its
    // own date: Nov 28, Dec 13, Dec 28.
    assert_eq!(
        remaining_checks(PayFrequency::SemiMonthly, (2026, 11, 13), 2026),
        Some(3)
    );
}

const SEMI: PayFrequency = PayFrequency::SemiMonthly;

/// One stub on the 15th fits two cycles that leave different counts;
/// its first reading (the 15th and last day) is the one the stub-only
/// callers count on, and the label says it is ambiguous.
#[test]
fn one_stub_on_the_15th_is_ambiguous_between_1st_15th_and_15th_last() {
    let cycle = Cycle::infer(SEMI, (2026, 10, 15), &[]);
    assert_eq!(cycle.remaining(2026), Some(5));
    assert_eq!(
        cycle.label(),
        "semimonthly, paydays the 15th and the last day — ambiguous from one paystub on \
             the 15th, which also fits paydays the 1st and the 15th"
    );
    let a = cycle.ambiguity(2026).unwrap();
    assert_eq!(
        a.readings,
        [
            ("paydays the 15th and the last day".to_string(), 5),
            ("paydays the 1st and the 15th".to_string(), 4),
        ]
    );
    // The 16th: the 1st and 16th (4 left), or a 15th paid a day late (5).
    let a = Cycle::infer(SEMI, (2026, 10, 16), &[])
        .ambiguity(2026)
        .unwrap();
    assert_eq!(a.readings[0].1, 4);
    assert_eq!(a.readings[1].1, 5);
    // The 1st fits the 1st and 15th or 16th, which count the same: the
    // label names both, the count is not ambiguous.
    let first = Cycle::infer(SEMI, (2026, 10, 1), &[]);
    assert!(first.label().contains("ambiguous"));
    assert_eq!(first.ambiguity(2026), None);
    assert_eq!(first.remaining(2026), Some(5));
    // The last day and the 5th fit one cycle each.
    assert_eq!(
        Cycle::infer(SEMI, (2026, 10, 31), &[]).ambiguity(2026),
        None
    );
    assert_eq!(
        Cycle::infer(SEMI, (2026, 10, 31), &[]).remaining(2026),
        Some(4)
    );
    assert_eq!(Cycle::infer(SEMI, (2026, 10, 5), &[]).ambiguity(2026), None);
}

/// The stored stubs settle the cycle: a 1st/15th payroll and a
/// 15th/last-day payroll, both observed on Oct 15.
#[test]
fn stored_stubs_settle_1st_15th_from_15th_last() {
    // 1st/15th: Nov 1, Nov 15, Dec 1, Dec 15.
    let c = Cycle::infer(SEMI, (2026, 10, 15), &[(2026, 9, 15), (2026, 10, 1)]);
    assert_eq!(c.remaining(2026), Some(4));
    assert_eq!(c.ambiguity(2026), None);
    assert_eq!(
        c.label(),
        "semimonthly, paydays the 1st and the 15th (read from 3 stored paystubs)"
    );
    // 15th/last day: Oct 31, Nov 15, Nov 30, Dec 15, Dec 31.
    let c = Cycle::infer(SEMI, (2026, 10, 15), &[(2026, 9, 15), (2026, 9, 30)]);
    assert_eq!(c.remaining(2026), Some(5));
    assert_eq!(
        c.label(),
        "semimonthly, paydays the 15th and the last day (read from 3 stored paystubs)"
    );
    // Observed on the 1st of a 1st/15th payroll: Oct 15, Nov 1, Nov 15,
    // Dec 1, Dec 15.
    let c = Cycle::infer(SEMI, (2026, 10, 1), &[(2026, 9, 15)]);
    assert_eq!(c.remaining(2026), Some(5));
    // A weekend shift on one stored check does not move the cycle: Nov
    // 13 (a Friday) is the Nov 15 check, so Nov 30, Dec 15, Dec 31 are
    // left — counted from the payday it stands for, not from the 13th.
    let c = Cycle::infer(
        SEMI,
        (2026, 11, 13),
        &[(2026, 9, 15), (2026, 9, 30), (2026, 10, 15), (2026, 10, 30)],
    );
    assert_eq!(
        c.label(),
        "semimonthly, paydays the 15th and the last day (read from 5 stored paystubs)"
    );
    assert_eq!(c.remaining(2026), Some(3));
    // Stubs all on one payday say nothing about the other: one-stub rules.
    let c = Cycle::infer(SEMI, (2026, 10, 15), &[(2026, 8, 15), (2026, 9, 15)]);
    assert!(c.ambiguity(2026).is_some());
}

#[test]
fn biweekly_weekly_and_monthly_stubs_in_october() {
    // Friday Oct 2: biweekly Oct 16, Oct 30, Nov 13, Nov 27, Dec 11,
    // Dec 25; weekly every Friday Oct 9 … Dec 25 (12).
    assert_eq!(
        remaining_checks(PayFrequency::BiWeekly, (2026, 10, 2), 2026),
        Some(6)
    );
    assert_eq!(
        remaining_checks(PayFrequency::Weekly, (2026, 10, 2), 2026),
        Some(12)
    );
    assert_eq!(
        cycle_label(PayFrequency::BiWeekly, (2026, 10, 2)),
        "biweekly, every 14 days from 2026-10-02"
    );
    assert_eq!(
        cycle_label(PayFrequency::Weekly, (2026, 10, 2)),
        "weekly, every 7 days from 2026-10-02"
    );
    // Monthly on Oct 1: Nov 1 and Dec 1.
    assert_eq!(
        remaining_checks(PayFrequency::Monthly, (2026, 10, 1), 2026),
        Some(2)
    );
    assert_eq!(
        cycle_label(PayFrequency::Monthly, (2026, 10, 1)),
        "monthly, payday the 1st (clamped to shorter months)"
    );
    assert_eq!(ordinal(22), "22nd");
    assert_eq!(ordinal(13), "13th");
    assert_eq!(ordinal(31), "31st");
}

#[test]
fn remaining_checks_handle_the_year_boundaries() {
    // December: the 20th is the year's last check on a 5th/20th cycle.
    assert_eq!(
        remaining_checks(PayFrequency::SemiMonthly, (2026, 12, 20), 2026),
        Some(0)
    );
    assert_eq!(
        remaining_checks(PayFrequency::SemiMonthly, (2026, 12, 5), 2026),
        Some(1)
    );
    // A prior-year paystub projects the cycle across the boundary: the
    // whole tax year remains (24 semimonthly checks).
    assert_eq!(
        remaining_checks(PayFrequency::SemiMonthly, (2025, 12, 20), 2026),
        Some(24)
    );
    // A paystub already past the tax year leaves nothing in it.
    assert_eq!(
        remaining_checks(PayFrequency::SemiMonthly, (2027, 1, 5), 2026),
        Some(0)
    );
    // Older than the prior year is too stale to trust — refuse, not guess.
    assert_eq!(
        remaining_checks(PayFrequency::SemiMonthly, (2024, 12, 20), 2026),
        None
    );
    // A prior-year weekly paystub counts the tax year's full calendar and
    // stays within the scenario's 60-check bound.
    let n = remaining_checks(PayFrequency::Weekly, (2025, 12, 26), 2026).unwrap();
    assert_eq!(n, 52);
}

#[test]
fn weekly_biweekly_and_monthly_step_their_own_cadence() {
    // Aug 15 → Dec 31 is 138 days: 9 biweekly checks, 19 weekly.
    assert_eq!(
        remaining_checks(PayFrequency::BiWeekly, (2026, 8, 15), 2026),
        Some(9)
    );
    assert_eq!(
        remaining_checks(PayFrequency::Weekly, (2026, 8, 15), 2026),
        Some(19)
    );
    // Monthly on the 31st clamps to each month's length: Sep 30, Oct 31,
    // Nov 30, Dec 31.
    assert_eq!(
        remaining_checks(PayFrequency::Monthly, (2026, 8, 31), 2026),
        Some(4)
    );
    // Monthly on the 30th observed in January pays Feb 28 (the clamp),
    // then Mar–Dec on the 30th: 11 checks left.
    assert_eq!(
        remaining_checks(PayFrequency::Monthly, (2026, 1, 30), 2026),
        Some(11)
    );
}

#[test]
fn the_drift_comparison_reports_structured_figures() {
    let amt = |s: &str| Amount::parse(s).unwrap();
    let total = amt("1500"); // per-check regular + extra
    let freq = PayFrequency::SemiMonthly;
    // Window (Aug 1, Aug 20] on a 5th/20th cycle = 2 elapsed checks, so
    // the projection is 3,000 with a half-check ($750) tolerance.
    let on_plan = withholding_drift(
        freq,
        (2026, 8, 20),
        (2026, 8, 1),
        amt("20000"),
        amt("23000"),
        total,
    )
    .unwrap();
    assert_eq!(on_plan.elapsed, 2);
    assert_eq!(on_plan.expected, amt("3000"));
    assert_eq!(on_plan.actual, amt("3000"));
    assert_eq!(on_plan.tolerance, amt("750"));
    assert!(!on_plan.diverged());
    // Within tolerance: a $600 wobble on 2 checks passes.
    let near = withholding_drift(
        freq,
        (2026, 8, 20),
        (2026, 8, 1),
        amt("20000"),
        amt("23600"),
        total,
    )
    .unwrap();
    assert!(!near.diverged());
    // A whole missing check trips it.
    let short = withholding_drift(
        freq,
        (2026, 8, 20),
        (2026, 8, 1),
        amt("20000"),
        amt("21500"),
        total,
    )
    .unwrap();
    assert_eq!(short.actual, amt("1500"));
    assert!(short.diverged());
    // A YTD that moved with NO pay date between the pulls is drift too
    // (an off-cycle payment the plan cannot project).
    let off_cycle = withholding_drift(
        freq,
        (2026, 8, 20),
        (2026, 8, 21),
        amt("20000"),
        amt("29999"),
        total,
    )
    .unwrap();
    assert_eq!(off_cycle.elapsed, 0);
    assert!(off_cycle.diverged());
    // A plan projecting nothing per check has nothing to compare.
    assert_eq!(
        withholding_drift(
            freq,
            (2026, 8, 20),
            (2026, 8, 1),
            Amount::ZERO,
            amt("9999"),
            Amount::ZERO,
        ),
        None
    );
}

fn money(s: &str) -> Amount {
    Amount::parse(s).unwrap()
}

#[test]
fn the_deferral_path_stops_at_the_limit_with_a_partial_check() {
    // 19,000 of a 24,500 limit deferred, 1,000 a check, 8 checks left:
    // 5,500 of room → 5 full checks, one 500 partial, 2 with nothing.
    let path = deferral_path(money("19000"), money("1000"), Some(money("24500")), 8);
    assert_eq!(path.full_checks, 5);
    assert_eq!(path.partial, Some(money("500")));
    assert_eq!(path.capped_checks, 2);
    assert_eq!(path.projected, money("5500"));
    assert!(path.steps() && !path.past_limit);

    // Room an exact multiple of the check: no partial check.
    let path = deferral_path(money("19500"), money("1000"), Some(money("24500")), 8);
    assert_eq!(
        (path.full_checks, path.partial, path.capped_checks),
        (5, None, 3)
    );
    assert_eq!(path.projected, money("5000"));

    // Already AT the limit with the check still deferring: every
    // remaining check is capped (the current check was the partial one).
    let path = deferral_path(money("24500"), money("300"), Some(money("24500")), 4);
    assert_eq!(
        (path.full_checks, path.partial, path.capped_checks),
        (0, None, 4)
    );
    assert_eq!(path.projected, Amount::ZERO);
}

#[test]
fn the_deferral_path_is_flat_when_the_limit_does_not_bind() {
    // 8 × 500 = 4,000 fits the 5,500 of room: no step, flat projection.
    let path = deferral_path(money("19000"), money("500"), Some(money("24500")), 8);
    assert!(!path.steps());
    assert_eq!((path.full_checks, path.projected), (8, money("4000")));
    // No limit known (no params for the year): flat and uncapped.
    let path = deferral_path(money("19000"), money("1000"), None, 8);
    assert!(!path.steps() && !path.past_limit);
    assert_eq!(path.projected, money("8000"));
    // No deferral at all: nothing projected, no step.
    let path = deferral_path(money("24500"), Amount::ZERO, Some(money("24500")), 8);
    assert!(!path.steps());
    assert_eq!(path.projected, Amount::ZERO);
    // Past the limit and still deferring (catch-up / excess): the true
    // ceiling is unknown — flat, uncapped, and flagged.
    let path = deferral_path(money("26000"), money("1000"), Some(money("24500")), 3);
    assert!(path.past_limit && !path.steps());
    assert_eq!(path.projected, money("3000"));
}

#[test]
fn pay_frequencies_annualize_over_their_period_count() {
    assert_eq!(PayFrequency::Weekly.periods_per_year(), 52);
    assert_eq!(PayFrequency::BiWeekly.periods_per_year(), 26);
    assert_eq!(PayFrequency::SemiMonthly.periods_per_year(), 24);
    assert_eq!(PayFrequency::Monthly.periods_per_year(), 12);
}

#[test]
fn the_step_up_blends_the_stepped_checks_into_one_per_check_figure() {
    let path = deferral_path(money("19000"), money("1000"), Some(money("24500")), 8);
    // A flat 22% step for readability: 1,000 stopped → +220, 500 → +110.
    let step = step_up(money("1500"), &path, |inc| {
        Amount::from_cents(inc.cents() * 22 / 100)
    })
    .unwrap();
    assert_eq!(step.before, money("1500"));
    assert_eq!(step.partial_check, Some(money("1610")));
    assert_eq!(step.after, money("1720"));
    // 5 × 1,500 + 1,610 + 2 × 1,720 = 12,550 over 8 checks = 1,568.75.
    assert_eq!(step.total, money("12550"));
    assert_eq!(step.blended, money("1568.75"));
    // The blend rounds half up to the cent: 3 checks, 100.00 + 2 × 100.01
    // = 300.02 → 100.0067 → 100.01.
    let path = deferral_path(Amount::ZERO, money("1"), Some(money("1")), 3);
    let step = step_up(money("100"), &path, |_| money("0.01")).unwrap();
    assert_eq!(step.total, money("300.02"));
    assert_eq!(step.blended, money("100.01"));
    // A path that never steps prices nothing.
    let flat = deferral_path(money("19000"), money("500"), Some(money("24500")), 8);
    assert!(step_up(money("1500"), &flat, |_| money("1")).is_none());
}
