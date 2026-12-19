//! The **pay calendar**: pure cadence math over `(frequency, date, year)` —
//! no provider DTO, no JSON pointer (that is `derive`'s charter; this module
//! is what those readers feed). It answers the two questions the
//! withholding-plan fill asks:
//!
//! - how many pay dates remain between the observed (newest) check and Dec 31
//!   of the tax year ([`remaining_checks`]), and
//! - how many elapsed between two pulls, and did the YTD withholding move the
//!   way the plan projected across them (the [`Drift`] comparison).
//!
//! It also carries the payroll projection over those remaining checks: where
//! the 401(k) elective deferral reaches its annual limit ([`deferral_path`])
//! and how the stepped regular withholding blends across the remaining
//! checks ([`step_up`]) — the cap-aware inputs to box-1 wages and the plan's
//! `per_check_regular`. The step's SIZE is withholding law, priced by
//! `estimate::pub15t`.
//!
//! Pure integer calendar arithmetic — no calendar crate, mirroring
//! pk-cli-core's own epoch-day math. Offline-tested like the engine.

use crate::dates::Civil;

use crate::estimate::amount::Amount;

/// How often the payroll pays, parsed loosely from a provider's pay-frequency
/// text (`"SemiMonthly"`, `"biweekly"`, …): case and separators are ignored,
/// and an unrecognized cadence is `None` — the calendar derivation honestly
/// skips rather than guessing.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PayFrequency {
    Weekly,
    BiWeekly,
    SemiMonthly,
    Monthly,
}

impl PayFrequency {
    pub fn parse(raw: &str) -> Option<PayFrequency> {
        let norm: String = raw
            .chars()
            .filter(char::is_ascii_alphanumeric)
            .collect::<String>()
            .to_ascii_lowercase();
        match norm.as_str() {
            "weekly" => Some(PayFrequency::Weekly),
            "biweekly" | "everyotherweek" | "fortnightly" => Some(PayFrequency::BiWeekly),
            "semimonthly" | "twicemonthly" | "twiceamonth" => Some(PayFrequency::SemiMonthly),
            "monthly" => Some(PayFrequency::Monthly),
            _ => None,
        }
    }
}

/// Days since the Unix epoch for a civil date (Howard Hinnant's
/// `days_from_civil` — the inverse of pk-cli-core's `civil_from_days`).
fn days_from_civil((y, m, d): Civil) -> i64 {
    let y = if m <= 2 { y - 1 } else { y };
    let era = if y >= 0 { y } else { y - 399 } / 400;
    let yoe = y - era * 400; // [0, 399]
    let mp = i64::from(if m > 2 { m - 3 } else { m + 9 }); // [0, 11]
    let doy = (153 * mp + 2) / 5 + i64::from(d) - 1; // [0, 365]
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy; // [0, 146096]
    era * 146_097 + doe - 719_468
}

fn days_in_month(y: i64, m: u32) -> u32 {
    match m {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        _ => {
            if (y % 4 == 0 && y % 100 != 0) || y % 400 == 0 {
                29
            } else {
                28
            }
        }
    }
}

/// A payday within the month: a fixed day (clamped to a shorter month's
/// length) or the month's last day.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Payday {
    Day(u32),
    Last,
}

impl Payday {
    fn in_month(self, y: i64, m: u32) -> u32 {
        let dim = days_in_month(y, m);
        match self {
            Payday::Day(d) => d.min(dim),
            Payday::Last => dim,
        }
    }

    fn label(self) -> String {
        match self {
            Payday::Day(d) => ordinal(d),
            Payday::Last => "last day".into(),
        }
    }
}

fn ordinal(d: u32) -> String {
    let suffix = match (d % 10, d % 100) {
        (_, 11..=13) => "th",
        (1, _) => "st",
        (2, _) => "nd",
        (3, _) => "rd",
        _ => "th",
    };
    format!("{d}{suffix}")
}

/// How a [`Cycle`] was read.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum CycleBasis {
    /// Weekly, biweekly or monthly: the observed date fixes the cycle.
    Observed,
    /// Semimonthly, from the observed day alone, which fits one cycle.
    StubDay,
    /// Semimonthly, from one stub whose day fits two cycles: `alt` is the
    /// other reading.
    OneStub { alt: [Payday; 2] },
    /// Semimonthly, from the days of `stubs` stored paystubs.
    History { stubs: usize },
}

/// A payroll's pay cycle: the cadence plus, for the month-based cadences,
/// the paydays of each month — read from the observed paystub and, for a
/// semimonthly payroll, the other stored paystubs' dates.
///
/// One semimonthly stub names one payday and the other is inferred: 15 days
/// away, on the other half of the month (observed the 5th or the 20th ⇒ the
/// 5th and the 20th), and the **15th and last day** when observed on the
/// month's last day. Three days fit two cycles, and the label says so: the
/// 15th (the 15th and last day, or the 1st and 15th), the 16th (the 1st and
/// 16th, or a 15th paid a day late), and the 1st (the 1st and 16th, or the
/// 1st and 15th — the same count either way). Two or more stored stubs
/// settle it: the most frequent day and the most frequent day roughly half
/// a month from it are the paydays, so a weekend shift on one check does not
/// move the cycle.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Cycle {
    freq: PayFrequency,
    observed: Civil,
    paydays: Option<[Payday; 2]>,
    basis: CycleBasis,
}

/// What the two readings of one ambiguous stub say: each reading's paydays
/// in words and the checks it leaves.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Ambiguity {
    pub readings: [(String, u16); 2],
}

impl Cycle {
    /// Read the cycle the `observed` paystub sits on. `history` is the other
    /// stored paystubs' pay dates for the same payroll (empty when there are
    /// none); only a semimonthly cycle reads it.
    pub fn infer(freq: PayFrequency, observed: Civil, history: &[Civil]) -> Cycle {
        let (y, m, d) = observed;
        let cycle = |paydays, basis| Cycle {
            freq,
            observed,
            paydays,
            basis,
        };
        match freq {
            PayFrequency::Weekly | PayFrequency::BiWeekly => cycle(None, CycleBasis::Observed),
            PayFrequency::Monthly => {
                cycle(Some([Payday::Day(d), Payday::Day(d)]), CycleBasis::Observed)
            }
            PayFrequency::SemiMonthly => {
                if let Some((paydays, stubs)) = paydays_from_history(observed, history) {
                    return cycle(Some(paydays), CycleBasis::History { stubs });
                }
                let one = |a, b, alt: Option<[Payday; 2]>| {
                    let basis = alt.map_or(CycleBasis::StubDay, |alt| CycleBasis::OneStub { alt });
                    cycle(Some([a, b]), basis)
                };
                match d {
                    15 => one(
                        Payday::Day(15),
                        Payday::Last,
                        Some([Payday::Day(1), Payday::Day(15)]),
                    ),
                    16 => one(
                        Payday::Day(1),
                        Payday::Day(16),
                        Some([Payday::Day(15), Payday::Last]),
                    ),
                    1 => one(
                        Payday::Day(1),
                        Payday::Day(16),
                        Some([Payday::Day(1), Payday::Day(15)]),
                    ),
                    _ if d == days_in_month(y, m) => one(Payday::Day(15), Payday::Last, None),
                    _ if d < 15 => one(Payday::Day(d), Payday::Day(d + 15), None),
                    _ => one(Payday::Day(d - 15), Payday::Day(d), None),
                }
            }
        }
    }

    /// The checks left in `tax_year` after the observed paystub on this
    /// reading of the cycle — see [`remaining_checks`] for the bounds.
    pub fn remaining(&self, tax_year: u16) -> Option<u16> {
        self.remaining_on(self.paydays, tax_year)
    }

    /// Both readings of a one-stub cycle, when they leave different counts.
    pub fn ambiguity(&self, tax_year: u16) -> Option<Ambiguity> {
        let CycleBasis::OneStub { alt } = self.basis else {
            return None;
        };
        let paydays = self.paydays?;
        let primary = self.remaining(tax_year)?;
        let other = self.remaining_on(Some(alt), tax_year)?;
        (primary != other).then(|| Ambiguity {
            readings: [
                (paydays_words(paydays), primary),
                (paydays_words(alt), other),
            ],
        })
    }

    /// The cycle in words — "semimonthly, paydays the 5th and the 20th",
    /// "biweekly, every 14 days from 2026-10-02" — for a report that says how
    /// a remaining-check count was reached.
    pub fn label(&self) -> String {
        let from = || crate::dates::fmt_iso(self.observed);
        match (self.freq, self.paydays, self.basis) {
            (PayFrequency::Weekly, ..) => format!("weekly, every 7 days from {}", from()),
            (PayFrequency::BiWeekly, ..) => format!("biweekly, every 14 days from {}", from()),
            (PayFrequency::Monthly, Some([a, _]), _) => format!(
                "monthly, payday the {} (clamped to shorter months)",
                a.label()
            ),
            (_, Some(p), CycleBasis::History { stubs }) => format!(
                "semimonthly, {} (read from {stubs} stored paystubs)",
                paydays_words(p)
            ),
            (_, Some(p), CycleBasis::OneStub { alt }) => format!(
                "semimonthly, {} — ambiguous from one paystub on the {}, which also fits {}",
                paydays_words(p),
                ordinal(self.observed.2),
                paydays_words(alt)
            ),
            (_, Some(p), _) => format!("semimonthly, {}", paydays_words(p)),
            (_, None, _) => unreachable!("a semimonthly or monthly cycle names its paydays"),
        }
    }

    fn remaining_on(&self, paydays: Option<[Payday; 2]>, tax_year: u16) -> Option<u16> {
        let ty = i64::from(tax_year);
        if self.observed.0 > ty {
            return Some(0);
        }
        if self.observed.0 < ty - 1 {
            return None;
        }
        // A check paid a few days ahead of its payday (a weekend) is that
        // payday's check: count from the payday, not from the early date.
        let start = paydays.map_or(self.observed, |p| snap(p, self.observed));
        let after = start.max((ty - 1, 12, 31));
        let n = count_between(self.freq, self.observed, paydays, after, (ty, 12, 31));
        Some(n.min(60) as u16)
    }
}

fn paydays_words([a, b]: [Payday; 2]) -> String {
    format!("paydays the {} and the {}", a.label(), b.label())
}

/// A month day's position for the half-month test: the last day sits at 31.
fn payday_pos(p: Payday) -> i32 {
    match p {
        Payday::Day(d) => i32::try_from(d).unwrap_or(31),
        Payday::Last => 31,
    }
}

/// The two paydays a semimonthly payroll's stored stubs show, and how many
/// stubs were read: the most frequent day (ties to the latest), and the most
/// frequent day 12 to 18 days from it around the month (ties likewise). A
/// stub on its month's last day — or the day before, where a last-day
/// payday lands when the month ends on a weekend — counts as the last day.
/// `None` with fewer than two distinct dates, or no second day half a month
/// away.
fn paydays_from_history(observed: Civil, history: &[Civil]) -> Option<([Payday; 2], usize)> {
    let mut dates: Vec<Civil> = history.to_vec();
    dates.push(observed);
    dates.sort_unstable();
    dates.dedup();
    if dates.len() < 2 {
        return None;
    }
    // (payday, stubs on it, latest date on it)
    let mut tally: Vec<(Payday, usize, Civil)> = Vec::new();
    for &(y, m, d) in &dates {
        let p = if d + 1 >= days_in_month(y, m) {
            Payday::Last
        } else {
            Payday::Day(d)
        };
        match tally.iter_mut().find(|t| t.0 == p) {
            Some(t) => {
                t.1 += 1;
                t.2 = t.2.max((y, m, d));
            }
            None => tally.push((p, 1, (y, m, d))),
        }
    }
    let most = |t: &&(Payday, usize, Civil), u: &&(Payday, usize, Civil)| {
        t.1.cmp(&u.1).then(t.2.cmp(&u.2))
    };
    let first = tally.iter().max_by(most)?.0;
    let second = tally
        .iter()
        .filter(|t| {
            let gap = (payday_pos(t.0) - payday_pos(first)).abs();
            (12..=18).contains(&gap.min(31 - gap))
        })
        .max_by(most)?
        .0;
    let mut pair = [first, second];
    pair.sort_by_key(|p| payday_pos(*p));
    Some((pair, dates.len()))
}

/// The payday `observed` was paid for: a payday on the cycle up to three
/// days after it (a check paid ahead of a weekend), else `observed` itself.
fn snap(paydays: [Payday; 2], observed: Civil) -> Civil {
    let at = days_from_civil(observed);
    let (y, m, _) = observed;
    let next = if m == 12 { (y + 1, 1) } else { (y, m + 1) };
    [(y, m), next]
        .into_iter()
        .flat_map(|(y, m)| paydays.map(|p| (y, m, p.in_month(y, m))))
        .filter(|date| (1..=3).contains(&(days_from_civil(*date) - at)))
        .min()
        .unwrap_or(observed)
}

/// Count the pay dates strictly after `after` and on or before `upto`:
/// stepped every 7 / 14 days from `observed` without month paydays, else on
/// each month's paydays (a repeated payday counts once).
fn count_between(
    freq: PayFrequency,
    observed: Civil,
    paydays: Option<[Payday; 2]>,
    after: Civil,
    upto: Civil,
) -> u32 {
    if after >= upto {
        return 0;
    }
    let Some(paydays) = paydays else {
        let step = if freq == PayFrequency::Weekly { 7 } else { 14 };
        let d0 = days_from_civil(observed);
        let lo = days_from_civil(after); // exclusive
        let hi = days_from_civil(upto); // inclusive
        let k_max = (hi - d0).div_euclid(step);
        let k_min = (lo - d0).div_euclid(step) + 1;
        return u32::try_from(k_max - k_min + 1).unwrap_or(0);
    };
    let mut days = Vec::from(paydays);
    days.dedup();
    let (mut y, mut m) = (after.0, after.1);
    let mut count = 0u32;
    // The callers bound the span to ~a year; the guard makes a bad input
    // terminate rather than spin.
    for _ in 0..30 {
        if (y, m) > (upto.0, upto.1) {
            break;
        }
        for payday in &days {
            let date = (y, m, payday.in_month(y, m));
            if date > after && date <= upto {
                count += 1;
            }
        }
        m += 1;
        if m == 13 {
            m = 1;
            y += 1;
        }
    }
    count
}

/// The cycle one paystub implies, in words ([`Cycle::label`]).
#[cfg(test)]
fn cycle_label(freq: PayFrequency, observed: Civil) -> String {
    Cycle::infer(freq, observed, &[]).label()
}

/// Count the pay dates on the cycle one paystub on `observed` implies (see
/// [`Cycle`]; an ambiguous day takes its first reading) that fall strictly
/// after `after` and on or before `upto`. Civil tuples compare
/// lexicographically, which IS date order.
///
/// The cycle projection per frequency — the documented assumptions:
/// - **weekly / biweekly**: every 7 / 14 days from the observed pay date, in
///   both directions (payroll runs on a fixed day-of-week cadence).
/// - **semimonthly**: two paydays a month, each clamped to the month's
///   length ([`Cycle`]). A payday moved a day or two for a weekend still
///   counts right — the count only needs each payday in its half of the
///   month.
/// - **monthly**: the observed day-of-month each month, clamped likewise.
pub fn pay_dates_between(freq: PayFrequency, observed: Civil, after: Civil, upto: Civil) -> u32 {
    let cycle = Cycle::infer(freq, observed, &[]);
    count_between(freq, observed, cycle.paydays, after, upto)
}

/// Pay dates left in `tax_year` after the observed (newest) paystub, on the
/// cycle that one paystub implies. Counted from the **pay date**, not from
/// today: the YTD withholding is as of that check, so YTD + remaining ×
/// per-check tiles the year exactly once. The withholding plan and the
/// payroll projection read the cycle through [`Cycle`] with the stored
/// paystubs instead.
///
/// Bounds: a pay date after the tax year has zero checks left in it; one from
/// before the *prior* year is too stale to trust (`None` — re-pull a fresh
/// paystub); a prior-year pay date projects the cycle across the boundary and
/// counts the tax year's full calendar. The result is capped at 60, the
/// scenario's own `remaining_checks` ceiling.
pub fn remaining_checks(freq: PayFrequency, pay_date: Civil, tax_year: u16) -> Option<u16> {
    Cycle::infer(freq, pay_date, &[]).remaining(tax_year)
}

/// The plan-vs-payroll **drift comparison**: between two pulls, did the YTD
/// federal withholding move the way the plan's calendar projected? Structured
/// figures, not prose — the caller (the pull command) owns the wording and
/// publishes these numbers in its DTO, so a consumer branches on data, never
/// on message text.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Drift {
    /// Pay dates on the plan's cycle in `(prev_as_of, pay_date]`.
    pub elapsed: u32,
    /// `elapsed × per-check total` — what the plan projected for the window.
    pub expected: Amount,
    /// The actual YTD delta between the two pulls.
    pub actual: Amount,
    /// Half of one check's total: a whole extra-or-missing check (or a
    /// per-check change of that size) trips the comparison, rounding noise
    /// does not.
    pub tolerance: Amount,
}

impl Drift {
    /// Has paycheck reality departed the plan's projection beyond tolerance?
    pub fn diverged(&self) -> bool {
        (self.actual - self.expected).abs() > self.tolerance
    }
}

/// Compute the drift comparison. `None` when the plan projects nothing per
/// check — there is no projection to have drifted from.
pub fn withholding_drift(
    freq: PayFrequency,
    pay_date: Civil,
    prev_as_of: Civil,
    prev_ytd: Amount,
    new_ytd: Amount,
    per_check_total: Amount,
) -> Option<Drift> {
    if !per_check_total.is_positive() {
        return None;
    }
    let elapsed = pay_dates_between(freq, pay_date, prev_as_of, pay_date);
    Some(Drift {
        elapsed,
        expected: Amount::from_cents(per_check_total.cents() * i64::from(elapsed)),
        actual: new_ytd - prev_ytd,
        tolerance: Amount::from_cents(per_check_total.cents() / 2),
    })
}

// ------------------------------------------------- the 401(k)-limit step

impl PayFrequency {
    /// Pay periods in a year — Pub 15-T's annualization factor.
    pub fn periods_per_year(self) -> i64 {
        match self {
            PayFrequency::Weekly => 52,
            PayFrequency::BiWeekly => 26,
            PayFrequency::SemiMonthly => 24,
            PayFrequency::Monthly => 12,
        }
    }
}

/// How the rest of the year's 401(k) elective deferrals land against the
/// § 402(g) annual limit, projected from the newest check: each remaining
/// check defers the current per-check amount until year-to-date reaches the
/// limit, one check may defer only the room left, and the checks after it
/// defer nothing.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DeferralPath {
    /// The current check's deferral — what each full check defers.
    pub per_check: Amount,
    /// Checks that still defer the full per-check amount.
    pub full_checks: u16,
    /// The one check that defers only what is left of the limit
    /// (`0 < x < per_check`), when the limit lands mid-check.
    pub partial: Option<Amount>,
    /// Checks after the limit is reached — nothing deferred.
    pub capped_checks: u16,
    /// Total deferral projected for the remaining checks.
    pub projected: Amount,
    /// Payroll has ALREADY deferred past the limit and is still deferring (an
    /// age-50 catch-up, or an excess deferral): the true ceiling is unknown,
    /// so the path projects the flat per-check rate uncapped.
    pub past_limit: bool,
}

impl DeferralPath {
    /// Does the limit bind before the year ends — does regular withholding
    /// step up on some remaining check?
    pub fn steps(&self) -> bool {
        self.partial.is_some() || self.capped_checks > 0
    }
}

/// Project the remaining 401(k) deferrals from year-to-date, the newest
/// check's deferral, and the year's limit. `limit: None` (no parameters for
/// the year) projects the flat per-check rate uncapped. A non-positive
/// per-check deferral projects nothing.
pub fn deferral_path(
    ytd: Amount,
    per_check: Amount,
    limit: Option<Amount>,
    remaining: u16,
) -> DeferralPath {
    let per_check = per_check.clamp_low();
    let flat = Amount::from_cents(per_check.cents() * i64::from(remaining));
    let uncapped = |past_limit| DeferralPath {
        per_check,
        full_checks: remaining,
        partial: None,
        capped_checks: 0,
        projected: flat,
        past_limit,
    };
    let Some(limit) = limit else {
        return uncapped(false);
    };
    if per_check.is_zero() {
        return uncapped(false);
    }
    if ytd > limit {
        return uncapped(true);
    }
    let room = limit - ytd;
    if flat <= room {
        return uncapped(false);
    }
    // flat > room, so the limit lands inside the remaining checks and
    // `full < remaining`: the quotient always fits a u16.
    let full = u16::try_from(room.cents() / per_check.cents())
        .expect("room < remaining × per_check, so the full-check count is below remaining");
    let rest = room - Amount::from_cents(per_check.cents() * i64::from(full));
    let partial = rest.is_positive().then_some(rest);
    let capped_checks = remaining - full - u16::from(partial.is_some());
    DeferralPath {
        per_check,
        full_checks: full,
        partial,
        capped_checks,
        projected: room,
        past_limit: false,
    }
}

/// The stepped regular withholding across the remaining checks.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct StepUp {
    /// Regular withholding on a check that still defers the full amount —
    /// the newest check's own regular line.
    pub before: Amount,
    /// Regular withholding on the partial check, when the limit lands
    /// mid-check.
    pub partial_check: Option<Amount>,
    /// Regular withholding on a check after the limit — nothing deferred.
    pub after: Amount,
    /// The remaining checks' regular withholding, summed.
    pub total: Amount,
    /// `total ÷ remaining`, rounded half up to the cent: the one per-check
    /// figure whose `× remaining_checks` reproduces the stepped total (to
    /// within the rounding cents). The plan has a single per-check slot, so
    /// this is what `per_check_regular` carries.
    pub blended: Amount,
}

/// Apply the deferral path's step to the newest check's regular
/// withholding. `step(increase)` prices a per-check wage increase (see
/// `estimate::pub15t::withholding_step`). `None` when the limit does not bind this year.
pub fn step_up(
    base_regular: Amount,
    path: &DeferralPath,
    step: impl Fn(Amount) -> Amount,
) -> Option<StepUp> {
    if !path.steps() {
        return None;
    }
    let remaining = i64::from(path.full_checks)
        + i64::from(path.capped_checks)
        + i64::from(path.partial.is_some());
    let after = base_regular + step(path.per_check);
    let partial_check = path
        .partial
        .map(|deferred| base_regular + step(path.per_check - deferred));
    let total = Amount::from_cents(
        base_regular.cents() * i64::from(path.full_checks)
            + after.cents() * i64::from(path.capped_checks)
            + partial_check.map_or(0, Amount::cents),
    );
    // Round half up; `total` is non-negative (every term is a floored
    // regular plus a floored step).
    let blended = Amount::from_cents((total.cents() * 2 + remaining) / (remaining * 2));
    Some(StepUp {
        before: base_regular,
        partial_check,
        after,
        total,
        blended,
    })
}

#[cfg(test)]
mod tests;
