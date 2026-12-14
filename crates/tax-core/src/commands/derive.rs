//! Computed scenario-figure derivations for the `tax pull` registry: a provider
//! DTO in, a string-decimal figure out. These live beside the pull registry —
//! deliberately **not** in the pure `estimate/` engine, which must not learn
//! provider payload shapes — because each reads provider-specific JSON pointers.
//! A registry row references one via `FieldRead::Computed`, so `pull.rs` stays
//! orchestration plus the generic mapping core while the per-provider figure math
//! (what a tax line *means*, and how to project it from a mid-year statement)
//! collects here. The queued Schedule E lines (pmac interest + property tax,
//! rpmfl rents) will land as siblings of `insp_box1_wages`.
//!
//! Domain math with no DTO in sight lives elsewhere: the pay-calendar cadence
//! arithmetic these readers feed is `super::paycalendar`.

use crate::dates::{self, Civil};
use crate::error::CliError;
use serde_json::Value;

use super::paycalendar::{
    deferral_path, pay_dates_between, remaining_checks, step_up, Ambiguity, Cycle, DeferralPath,
    PayFrequency, StepUp,
};
use crate::core::time::{iso_days, iso_from_days};
use crate::estimate::amount::Amount;
use crate::estimate::params::Params;
use crate::estimate::pub15t::{withholding_step, Schedules, W4};
use crate::estimate::realized;
use crate::estimate::W4Status;
use crate::trades;

/// The tax year a per-DTO registry read targets, with that year's params
/// (loaded once per pull; `None` for a year this build carries no params
/// for). A projection to Dec 31 needs to know which Dec 31, and which year's
/// limits.
#[derive(Clone, Copy)]
pub struct ReadYear<'a> {
    pub year: u16,
    pub params: Option<&'a Params>,
    /// The pay dates of the payroll's stored paystubs (`crate::paystubs`),
    /// which settle a semimonthly cycle one stub leaves ambiguous
    /// ([`Cycle`]); empty when none are stored or read.
    pub pay_dates: &'a [Civil],
}

impl<'a> ReadYear<'a> {
    /// A read with no stored paystubs.
    pub fn new(year: u16, params: Option<&'a Params>) -> ReadYear<'a> {
        ReadYear {
            year,
            params,
            pay_dates: &[],
        }
    }

    /// The pay cycle `dto` sits on, read with the stored paystubs: `None`
    /// without a pay date or a modeled pay frequency.
    fn cycle(&self, dto: &Value) -> Option<(Civil, PayFrequency, Cycle)> {
        let freq = paycheck_frequency_raw(dto).and_then(PayFrequency::parse)?;
        let pay_date = paycheck_pay_date(dto)?;
        Some((pay_date, freq, Cycle::infer(freq, pay_date, self.pay_dates)))
    }
}

/// Insperity `paycheck/v1` → W-2 box-1 `wages` for the read's tax year. Box 1
/// is gross pay minus pretax deferrals (401(k)/FSA/other), which the provider
/// does not publish as an annual figure.
///
/// The primary path is **cap-aware** ([`cap_aware_box1`]): year-to-date taxable
/// pay plus the remaining checks' taxable pay, where the 401(k) share of each
/// remaining check stops once year-to-date deferrals reach the § 402(g) limit
/// (`params.elective_deferral_401k`) — a contributor who front-loads hits the
/// limit mid-year and every later check is fully taxable. It needs the pay
/// calendar (pay date + frequency), the per-check pay and the current check's
/// pretax line; a stub without them falls back to scaling gross annual salary
/// by the *pretax share of YTD pay* — `gross_annual × (ytd_gross − ytd_pretax)
/// / ytd_gross` — and to the raw gross salary before any YTD pay exists. All
/// integer cents, no float.
///
/// It remains a `derived` approximation (it projects the rest of the year from
/// the newest check), so a hand-entered box-1 from the actual W-2 wins.
pub fn insp_box1_wages(dto: &Value, read: ReadYear) -> Option<String> {
    if let Some(box1) = cap_aware_box1(dto, read) {
        return Some(box1.money().amount);
    }
    // What follows reads the year-to-date block, which is the check's own year's.
    if paycheck_pay_date(dto).is_some_and(|d| d.0 != i64::from(read.year)) {
        return None;
    }
    let money = |ptr: &str| money_at(dto, ptr);
    let gross = money("/salary/annual")?;
    let box1 = match money("/ytd/gross_pay").filter(|g| g.is_positive()) {
        Some(ytd_gross) => {
            let ytd_pretax = money("/ytd/pretax_deductions").unwrap_or(Amount::ZERO);
            // Taxable YTD pay, floored at zero AND capped at gross: a malformed
            // (negative) pretax figure can then never push box-1 *above* the
            // salary, which keeps the ratio in [0, 1] and the `as i64` cast
            // provably safe rather than trusting well-formed upstream data.
            let ytd_taxable = (ytd_gross - ytd_pretax).clamp_low().min(ytd_gross);
            // gross × ytd_taxable / ytd_gross in i128 to avoid overflow; integer
            // division truncates to the cent, which is fine for an approximation.
            let cents =
                (gross.cents() as i128 * ytd_taxable.cents() as i128) / ytd_gross.cents() as i128;
            Amount::from_cents(cents as i64)
        }
        None => gross,
    };
    Some(box1.money().amount)
}

/// The cap-aware box-1 projection: year-to-date taxable pay plus, for each
/// remaining check, `per_check_gross − other_pretax`, minus the 401(k)
/// deferrals the [`DeferralProjection`] projects (which stop at the limit).
/// `None` — the caller falls back to the YTD-ratio projection — when there is
/// no projection (see [`deferral_projection`]) or the stub lacks the
/// per-check pay or the current check's pretax line.
fn cap_aware_box1(dto: &Value, read: ReadYear) -> Option<Amount> {
    let projection = deferral_projection(dto, read)?;
    let per_check_gross = paycheck_per_check_gross(dto)?;
    let current_pretax = money_at(dto, "/current/pretax_deductions")?;
    let ytd_taxable = if projection.same_year {
        let ytd_gross = money_at(dto, "/ytd/gross_pay")?;
        let ytd_pretax = money_at(dto, "/ytd/pretax_deductions").unwrap_or(Amount::ZERO);
        (ytd_gross - ytd_pretax).clamp_low().min(ytd_gross)
    } else {
        Amount::ZERO
    };
    let other_pretax = (current_pretax - projection.path.per_check).clamp_low();
    let n = i64::from(projection.remaining);
    let rest = Amount::from_cents((per_check_gross - other_pretax).cents() * n)
        - projection.path.projected;
    Some(ytd_taxable + rest.clamp_low())
}

/// One stub's 401(k) deferral projection for the tax year — the ONE
/// derivation both the cap-aware box-1 `wages` and the plan's step-up read,
/// so the two figures can never disagree about where the limit binds.
pub struct DeferralProjection {
    pub freq: PayFrequency,
    /// Checks left in the tax year after the stub.
    pub remaining: u16,
    /// The stub's pay date is in the tax year. A prior-year stub (a December
    /// check read for the new year) carries none of the tax year's YTD, so
    /// its deferrals start from zero.
    pub same_year: bool,
    /// The year's § 402(g) limit.
    pub limit: Amount,
    /// Year-to-date deferrals counted against the limit (zero for a
    /// prior-year stub).
    pub ytd_401k: Amount,
    pub path: DeferralPath,
}

/// Project the stub's remaining 401(k) deferrals against the year's limit.
/// `None` without a pay calendar (pay date + a modeled frequency), without
/// params for the year, or when the pay date is neither in the tax year nor
/// the year before (a later stub describes a different year's pay).
pub fn deferral_projection(dto: &Value, read: ReadYear) -> Option<DeferralProjection> {
    let (pay_date, freq, cycle) = read.cycle(dto)?;
    let year = i64::from(read.year);
    if pay_date.0 != year && pay_date.0 != year - 1 {
        return None;
    }
    // An ambiguous one-stub cycle projects on its first reading here; the
    // withholding plan's own count refuses it (`NoCount::AmbiguousCycle`).
    let remaining = cycle.remaining(read.year)?;
    let limit = read.params?.elective_deferral_401k.value;
    let same_year = pay_date.0 == year;
    let (ytd, current) = paycheck_401k(dto);
    let ytd_401k = if same_year { ytd } else { Amount::ZERO };
    Some(DeferralProjection {
        freq,
        remaining,
        same_year,
        limit,
        ytd_401k,
        path: deferral_path(ytd_401k, current, Some(limit), remaining),
    })
}

/// Why a check is none of tax year `year`, in words; `None` for one that is. Asked
/// once, before any figure of a check lands: its year-to-date block is the year's it
/// is dated in.
pub fn of_another_year(dto: &Value, year: u16) -> Option<String> {
    match paycheck_pay_date(dto) {
        Some(d) if d.0 == i64::from(year) => None,
        Some(d) => Some(format!(
            "the newest check is dated {}, not in {year}",
            dates::fmt_iso(d)
        )),
        None => Some(format!(
            "the newest check has no date that reads, so it is not known to be of {year}"
        )),
    }
}

/// The last check of the year before, as the new year can use it before its first
/// payday.
pub enum LastYears {
    /// The check without its year-to-date block, so that only what projects from one
    /// check's pay is left (the [`cap_aware_box1`] wages, and the withholding plan),
    /// and its date.
    Projects { check: Value, dated: String },
    /// It shows no pay that January's would repeat: why.
    Not(String),
}

/// `dto` as [`LastYears`]; `None` for a check of any other year than the one before. A
/// 401(k) deferral that reached the old year's limit has stopped or was cut short, and
/// starts again in January.
pub fn last_years(dto: &Value, read: ReadYear) -> Option<LastYears> {
    let before = read.year.checked_sub(1)?;
    let date = paycheck_pay_date(dto).filter(|d| d.0 == i64::from(before))?;
    let (ytd, current) = paycheck_401k(dto);
    if ytd.is_positive() || current.is_positive() {
        let Ok(params) = Params::load(before) else {
            return Some(LastYears::Not(format!(
                "this build does not know the 401(k) limit of {before}, so whether its deferral \
                 had stopped is unknown"
            )));
        };
        let limit = params.elective_deferral_401k.value;
        if !current.is_positive() || ytd >= limit {
            return Some(LastYears::Not(format!(
                "its 401(k) deferral had stopped or had reached the {before} limit of {}, and \
                 starts again in January",
                limit.money()
            )));
        }
    }
    let mut check = dto.clone();
    check.as_object_mut()?.remove("ytd");
    Some(LastYears::Projects {
        check,
        dated: dates::fmt_iso(date),
    })
}

/// One check's gross pay: the salary's scheduled `per_check` (a bonus on the
/// newest check must not be projected across the year), else the newest
/// check's own `gross_pay`.
pub fn paycheck_per_check_gross(dto: &Value) -> Option<Amount> {
    money_at(dto, "/salary/per_check").or_else(|| money_at(dto, "/gross_pay"))
}

/// The 401(k) elective deferral as `(year-to-date, newest check)`. The
/// provider omits a deduction row the check does not carry, so an absent row
/// reads as zero — no 401(k), or one already stopped at its limit.
pub fn paycheck_401k(dto: &Value) -> (Amount, Amount) {
    (
        money_at(dto, "/ytd/retirement_401k").unwrap_or(Amount::ZERO),
        money_at(dto, "/current/retirement_401k").unwrap_or(Amount::ZERO),
    )
}

/// The newest check's federal withholding wages: per-check gross minus the
/// check's pretax deductions (the 401(k) alone when the pretax total is
/// absent).
pub fn paycheck_withholding_wages(dto: &Value) -> Option<Amount> {
    let pretax =
        money_at(dto, "/current/pretax_deductions").unwrap_or_else(|| paycheck_401k(dto).1);
    Some((paycheck_per_check_gross(dto)? - pretax).clamp_low())
}

/// Why a binding 401(k)-limit step cannot be priced. Each needs a different
/// owner action, so each carries its own [`Unpriced::code`] — a consumer
/// branches on the code, never on the prose.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Unpriced {
    /// The paystub carries no `w4` block.
    NoW4,
    /// The W-4 claims exemption from withholding.
    Exempt,
    /// A pre-2020 W-4 (allowances), priced on a worksheet this does not model.
    Pre2020W4,
    /// The W-4 block carries no filing status.
    NoFilingStatus,
    /// A filing status the mapping does not recognize (the raw text).
    UnmappedFilingStatus(String),
    /// No per-check pay (`salary.per_check` or `gross_pay`) to price on.
    NoPerCheckPay,
}

impl Unpriced {
    pub fn code(&self) -> &'static str {
        match self {
            Unpriced::NoW4 => "no_w4",
            Unpriced::Exempt => "exempt_w4",
            Unpriced::Pre2020W4 => "pre_2020_w4",
            Unpriced::NoFilingStatus => "no_w4_filing_status",
            Unpriced::UnmappedFilingStatus(_) => "unmapped_w4_filing_status",
            Unpriced::NoPerCheckPay => "no_per_check_pay",
        }
    }
}

impl std::fmt::Display for Unpriced {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Unpriced::NoW4 => f.write_str("the paystub carries no W-4 election (`w4`)"),
            Unpriced::Exempt => f.write_str("the W-4 claims exemption from withholding"),
            Unpriced::Pre2020W4 => f.write_str(
                "the W-4 is a pre-2020 form (allowances), which the 2020+ percentage method \
                 this step is priced on does not model",
            ),
            Unpriced::NoFilingStatus => f.write_str("the W-4 election carries no filing_status"),
            Unpriced::UnmappedFilingStatus(raw) => write!(
                f,
                "the W-4 filing status `{raw}` is not one the withholding tables map"
            ),
            Unpriced::NoPerCheckPay => {
                f.write_str("the paystub carries no per-check pay to price the step on")
            }
        }
    }
}

/// The stub's W-4 as filed — every Worksheet 1A field, a 2019-or-earlier
/// form's allowances included — or why it cannot be read. The one W-4 reader
/// for `paycheck/v1`: the step-up pricing ([`paycheck_w4`]) and `tax
/// paycheck`'s [`Stub`] both go through it.
pub fn paycheck_w4_form(dto: &Value) -> Result<W4, Unpriced> {
    let w4 = dto
        .get("w4")
        .filter(|w| w.is_object())
        .ok_or(Unpriced::NoW4)?;
    if w4.get("exempt").and_then(Value::as_bool) == Some(true) {
        return Err(Unpriced::Exempt);
    }
    let raw = w4
        .get("filing_status")
        .and_then(Value::as_str)
        .ok_or(Unpriced::NoFilingStatus)?;
    let status =
        W4Status::parse(raw).ok_or_else(|| Unpriced::UnmappedFilingStatus(raw.to_string()))?;
    let m = |key: &str| money_at(dto, &format!("/w4/{key}")).unwrap_or(Amount::ZERO);
    Ok(W4 {
        status,
        step2: w4.get("multiple_jobs").and_then(Value::as_bool) == Some(true),
        dependents: m("dependents_amount"),
        other_income: m("other_income"),
        deductions: m("deductions"),
        extra: m("additional_federal_withholding"),
        allowances: w4
            .get("allowances")
            .and_then(Value::as_u64)
            .filter(|n| *n > 0)
            .and_then(|n| u32::try_from(n).ok()),
    })
}

/// The stub's W-4 election for the 401(k)-limit step, or why it cannot be
/// priced: [`paycheck_w4_form`] less the pre-2020 form, which the step is
/// not priced on.
pub fn paycheck_w4(dto: &Value) -> Result<W4, Unpriced> {
    let w4 = paycheck_w4_form(dto)?;
    if w4.allowances.is_some() {
        return Err(Unpriced::Pre2020W4);
    }
    Ok(w4)
}

/// The 401(k)-limit step for the withholding plan's `per_check_regular`.
pub enum PlanStep {
    /// No step this year: no deferral, the limit does not bind before Dec 31,
    /// or no projection to step over. The newest check's regular line stands.
    Flat,
    /// The limit binds mid-year and the step is priced.
    Stepped {
        projection: DeferralProjection,
        step: StepUp,
    },
    /// Payroll has already deferred past the limit and is still deferring
    /// (catch-up or an excess deferral): no ceiling to step at.
    PastLimit { projection: DeferralProjection },
    /// The limit binds, but the step cannot be priced. The newest check's
    /// regular line stands (understating the rest of the year's
    /// withholding, the conservative direction).
    Unpriced {
        projection: DeferralProjection,
        reason: Unpriced,
    },
}

/// Price the 401(k)-limit step over the remaining checks: where year-to-date
/// deferrals reach the limit (the shared [`deferral_projection`]), and how
/// far regular withholding rises once the deferral stops
/// (`estimate::pub15t::withholding_step` under the stub's W-4).
pub fn plan_step(dto: &Value, base_regular: Amount, read: ReadYear) -> PlanStep {
    let (Some(projection), Some(params)) = (deferral_projection(dto, read), read.params) else {
        return PlanStep::Flat;
    };
    if projection.path.past_limit {
        return PlanStep::PastLimit { projection };
    }
    if !projection.path.steps() {
        return PlanStep::Flat;
    }
    let w4 = match paycheck_w4(dto) {
        Ok(w4) => w4,
        Err(reason) => return PlanStep::Unpriced { projection, reason },
    };
    let Some(wages) = paycheck_withholding_wages(dto) else {
        return PlanStep::Unpriced {
            projection,
            reason: Unpriced::NoPerCheckPay,
        };
    };
    let periods = projection.freq.periods_per_year();
    let schedules = Schedules::for_year(params);
    match step_up(base_regular, &projection.path, |inc| {
        withholding_step(&schedules, &w4, periods, wages, inc)
    }) {
        Some(step) => PlanStep::Stepped { projection, step },
        None => PlanStep::Flat,
    }
}

/// The per-line breakdown `paycheck/v1`'s `current` and `ytd` share.
#[derive(Debug, Default, Clone, Copy)]
pub struct StubLines {
    pub gross: Option<Amount>,
    pub federal: Option<Amount>,
    pub social_security: Option<Amount>,
    pub medicare: Option<Amount>,
    pub state: Option<Amount>,
    pub retirement_401k: Option<Amount>,
    pub pretax: Option<Amount>,
}

impl StubLines {
    fn read(dto: &Value, node: &str) -> StubLines {
        let m = |key: &str| money_at(dto, &format!("/{node}/{key}"));
        StubLines {
            gross: m("gross_pay"),
            federal: m("federal_income_tax"),
            social_security: m("social_security_tax"),
            medicare: m("medicare_tax"),
            state: m("state_income_tax"),
            retirement_401k: m("retirement_401k"),
            pretax: m("pretax_deductions"),
        }
    }

    /// Section 125 deductions: the pretax total less the 401(k).
    pub fn section125(&self) -> Option<Amount> {
        self.pretax
            .map(|p| (p - self.retirement_401k.unwrap_or(Amount::ZERO)).clamp_low())
    }
}

/// The whole `paycheck/v1` stub as `tax paycheck` and the W-4 lever read it,
/// built on this module's pointer readers so the two paths cannot disagree
/// about the provider's shape.
#[derive(Debug, Clone)]
pub struct Stub {
    pub pay_date: Option<String>,
    pub frequency_raw: Option<String>,
    pub frequency: Option<PayFrequency>,
    pub salary_annual: Option<Amount>,
    pub salary_per_check: Option<Amount>,
    pub gross: Option<Amount>,
    pub net: Option<Amount>,
    /// All deductions on the check, pretax and after-tax.
    pub deductions: Option<Amount>,
    pub current: StubLines,
    pub ytd: StubLines,
    /// The W-4 as filed ([`paycheck_w4_form`]), or why it cannot be read.
    pub w4: Result<W4, Unpriced>,
    /// The newest check's federal withholding wages
    /// ([`paycheck_withholding_wages`]).
    pub withholding_wages: Option<Amount>,
}

impl Stub {
    pub fn read(dto: &Value) -> Stub {
        let frequency_raw = paycheck_frequency_raw(dto).map(str::to_string);
        Stub {
            pay_date: dto
                .get("pay_date")
                .and_then(Value::as_str)
                .map(str::to_string),
            frequency: frequency_raw.as_deref().and_then(PayFrequency::parse),
            frequency_raw,
            salary_annual: money_at(dto, "/salary/annual"),
            salary_per_check: money_at(dto, "/salary/per_check"),
            gross: money_at(dto, "/gross_pay"),
            net: money_at(dto, "/net_pay"),
            deductions: money_at(dto, "/deductions"),
            current: StubLines::read(dto, "current"),
            ytd: StubLines::read(dto, "ytd"),
            w4: paycheck_w4_form(dto),
            withholding_wages: paycheck_withholding_wages(dto),
        }
    }

    pub fn year(&self) -> Option<u16> {
        self.pay_date.as_deref()?.get(..4)?.parse().ok()
    }

    /// After-tax deductions on the check: all deductions less the pretax ones.
    pub fn post_tax(&self) -> Option<Amount> {
        self.deductions
            .map(|d| (d - self.current.pretax.unwrap_or(Amount::ZERO)).clamp_low())
    }
}

/// The year's `tax-trades/v1` captures → the scenario's `short_term_gains`,
/// computed by the pure realized-gains engine (`estimate::realized`: FIFO
/// pairing per symbol, pro-rata partial closes, unmatched closes excluded).
/// An **aggregate** reader (`FieldRead::Aggregate`): its input is the whole
/// capture set, because the figure is a household aggregate over all captured
/// brokerages in ONE computation (the scenario field is per-household, not
/// per-provider, so a per-capture fill would let the first provider's figure
/// lock the others out) — and it derives from the captures themselves, not a
/// second provider spawn, so the figure and the stored rows can never
/// disagree. `None` when no capture is readable (nothing to derive; a
/// *partially* readable set still computes, with the unreadable payloads
/// counted into the engine's `realized_unreadable_capture` warning).
///
/// It is a `derived` approximation by construction: it excludes every
/// brokerage that isn't captured and, read this way (no lot history), closes
/// whose opening predates the year — so it fills only when the scenario
/// carries no figure (absent or zero) and never clobbers a hand-entered
/// value; the estimate's `realized` warnings name exactly what the figure
/// excludes. The pull's own fill goes through [`trades_realized_with`], which
/// attaches the adjacent years' captures first.
pub fn trades_short_term_gains(captures: &[&Value], as_of: &str) -> Option<String> {
    trades_realized(captures, as_of).map(|r| r.short_term.money().amount)
}

/// The same captures → the scenario's `long_term_gains`: the engine's
/// `long_term`, the pairs it holds more than a year. Same aggregate
/// discipline and the same clock as [`trades_short_term_gains`]; the engine
/// decides each pair's term, so the two fills split one computation.
pub fn trades_long_term_gains(captures: &[&Value], as_of: &str) -> Option<String> {
    trades_realized(captures, as_of).map(|r| r.long_term.money().amount)
}

/// The engine's result over the captures, for a caller that fills both
/// figures from one computation; `None` when no capture is readable.
pub fn trades_realized(captures: &[&Value], as_of: &str) -> Option<realized::RealizedYtd> {
    trades_realized_with(captures, as_of, |_| Ok(())).unwrap_or(None)
}

/// [`trades_realized`] with `history` run over the lifted captures before
/// the engine sees them — the pull passes `trades::attach_history`, so the
/// fill reads the same lot history `tax estimate` does.
pub fn trades_realized_with(
    captures: &[&Value],
    as_of: &str,
    history: impl FnOnce(&mut [realized::ProviderTrades]) -> Result<(), CliError>,
) -> Result<Option<realized::RealizedYtd>, CliError> {
    let mut sources: Vec<_> = captures
        .iter()
        .filter_map(|c| trades::provider_trades(c))
        .collect();
    if sources.is_empty() {
        return Ok(None);
    }
    history(&mut sources)?;
    // `as_of` is the pull's own clock, threaded through the aggregate read —
    // the SAME clock `tax estimate` passes the engine, so the fill and the
    // estimate's realized block can never disagree about which option lots
    // count as expired.
    Ok(Some(realized::compute(&sources, as_of)))
}

/// The observed paystub's pay date, parsed from `paycheck/v1`'s `pay_date`.
pub fn paycheck_pay_date(dto: &Value) -> Option<Civil> {
    dates::parse_iso(dto.get("pay_date")?.as_str()?).ok()
}

/// A `Money` node's amount at a JSON pointer, parsed.
fn money_at(dto: &Value, ptr: &str) -> Option<Amount> {
    dto.pointer(ptr)
        .and_then(|n| n.get("amount"))
        .and_then(Value::as_str)
        .and_then(|s| Amount::parse(s).ok())
}

/// How far the stub's Medicare tax may sit from the derivation before the
/// two are called different: the cumulative per-check rounding of the
/// regular 1.45% (half a cent per check, a few cents a year) stays far under
/// it.
const ADDITIONAL_MEDICARE_TOLERANCE: Amount = Amount::from_cents(100);

/// The Additional Medicare Tax one employer withheld this year, read off one
/// `paycheck/v1` stub's year-to-date block.
///
/// The provider publishes no Medicare-wage figure, and its `medicare_tax`
/// line is the whole Medicare withholding (the regular 1.45% plus, past
/// $200,000, the 0.9% an employer must add under § 3102(f)). Medicare wages
/// are gross pay less the § 125 cafeteria-plan deductions; a 401(k) deferral
/// stays in them. The stub's `pretax_deductions` sums every pretax row, so
/// the base is `gross_pay − (pretax_deductions − retirement_401k)` — which
/// treats every pretax row other than the 401(k) as a § 125 item. That is an
/// assumption about rows the stub does not name, so the derivation checks
/// itself: the withholding the stub shows above 1.45% of that base (the
/// `residual`) must match 0.9% of the base above $200,000 (the `expected`)
/// within [`ADDITIONAL_MEDICARE_TOLERANCE`]. Two independent readings that
/// agree confirm the base; when they disagree the figure is not derived.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AdditionalMedicareRead {
    /// Year-to-date Medicare wages as derived above.
    pub medicare_wages: Amount,
    /// Year-to-date Medicare tax on the stub (regular plus additional).
    pub medicare_tax: Amount,
    /// The stub's Medicare tax less 1.45% of the derived wages.
    pub residual: Amount,
    /// 0.9% of the derived wages above the employer threshold.
    pub expected: Amount,
    pub outcome: AdditionalMedicareOutcome,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AdditionalMedicareOutcome {
    /// The two readings agree: this much was withheld. Zero while the
    /// derived wages are under the threshold, whatever rounding residual
    /// the regular 1.45% left.
    Withheld(Amount),
    /// The wages are past the threshold but the stub shows no Medicare tax
    /// above 1.45%: the employer did not withhold the 0.9%, or the portal
    /// lists it on a row the capture does not read.
    NotFound,
    /// The readings disagree: a pretax row that is not § 125 (a 403(b) or
    /// 457(b) deferral, say) or imputed income the gross does not carry
    /// moves the base.
    Unreconciled,
}

impl AdditionalMedicareRead {
    pub fn withheld(&self) -> Option<Amount> {
        match self.outcome {
            AdditionalMedicareOutcome::Withheld(a) => Some(a),
            _ => None,
        }
    }
}

/// Derive [`AdditionalMedicareRead`] from one stub. `None` without params
/// for the year, when the stub's pay date is missing or outside the tax year
/// (its year-to-date block describes another year), or when it carries no
/// YTD gross pay or Medicare tax.
pub fn additional_medicare_read(dto: &Value, read: ReadYear) -> Option<AdditionalMedicareRead> {
    let params = read.params?;
    if paycheck_pay_date(dto)?.0 != i64::from(read.year) {
        return None;
    }
    let gross = money_at(dto, "/ytd/gross_pay")?;
    let medicare_tax = money_at(dto, "/ytd/medicare_tax")?;
    let pretax = money_at(dto, "/ytd/pretax_deductions").unwrap_or(Amount::ZERO);
    let section_125 = (pretax - paycheck_401k(dto).0).clamp_low();
    let medicare_wages = (gross - section_125).clamp_low();
    let additional = &params.additional_medicare_tax.value;
    let regular = params.fica.value.medicare_rate.apply(medicare_wages);
    let residual = medicare_tax - regular;
    let expected = additional
        .rate
        .apply((medicare_wages - additional.employer_withholding_threshold).clamp_low());
    let close = |a: Amount, b: Amount| (a - b).abs() <= ADDITIONAL_MEDICARE_TOLERANCE;
    let outcome = if close(residual, expected) {
        AdditionalMedicareOutcome::Withheld(if expected.is_zero() {
            Amount::ZERO
        } else {
            residual.clamp_low()
        })
    } else if close(residual, Amount::ZERO) {
        AdditionalMedicareOutcome::NotFound
    } else {
        AdditionalMedicareOutcome::Unreconciled
    };
    Some(AdditionalMedicareRead {
        medicare_wages,
        medicare_tax,
        residual,
        expected,
        outcome,
    })
}

/// The registry reader for `additional_medicare_withheld`: the reconciled
/// figure of [`additional_medicare_read`], else nothing (the pull reports
/// why through [`additional_medicare_warning`]).
pub fn paycheck_additional_medicare(dto: &Value, read: ReadYear) -> Option<String> {
    additional_medicare_read(dto, read)?
        .withheld()
        .map(|a| a.money().amount)
}

/// The pull warning for a stub whose Additional Medicare Tax could not be
/// derived — `(code, message)`; `None` when it was (or the stub carries
/// nothing to derive from).
pub fn additional_medicare_warning(dto: &Value, read: ReadYear) -> Option<(&'static str, String)> {
    let r = additional_medicare_read(dto, read)?;
    match r.outcome {
        AdditionalMedicareOutcome::Withheld(_) => None,
        AdditionalMedicareOutcome::NotFound => Some((
            "additional_medicare_not_found",
            format!(
                "year-to-date Medicare wages derived from the paystub ({}) pass the employer's \
                 $200,000 withholding line, but its Medicare tax ({}) shows nothing above \
                 1.45% (0.9% of the excess would be {}) — the employer has not withheld the \
                 Additional Medicare Tax, or the portal lists it on a row the capture does not \
                 read; `additional_medicare_withheld` was not filled",
                r.medicare_wages, r.medicare_tax, r.expected
            ),
        )),
        AdditionalMedicareOutcome::Unreconciled => Some((
            "additional_medicare_unreconciled",
            format!(
                "the paystub's year-to-date Medicare tax ({}) is {} above 1.45% of the Medicare \
                 wages derived from it ({}: gross less every non-401(k) pretax row), where 0.9% \
                 of the wages over $200,000 would be {} — a pretax row that is not a § 125 \
                 deduction, or imputed income outside gross pay, moves the base; \
                 `additional_medicare_withheld` was not filled (record it from the stub or \
                 W-2 box 6 with `tax note figure`)",
                r.medicare_tax, r.residual, r.medicare_wages, r.expected
            ),
        )),
    }
}

/// How far a hand `wages` entry may sit from the paystub's box-1 derivation
/// before the pull says so. A figure rounded to the dollar stays under it, and
/// $100 of wages moves the income tax by at most $37. The failure it exists for
/// is far over it: a gross salary standing in for box 1 is off by the year's
/// pretax deductions.
pub const KEPT_WAGES_TOLERANCE: Amount = Amount::from_cents(10_000);

/// The pull warning for a hand `wages` entry the fill kept that sits away from
/// `derived`, what the stub derives for it — `(code, message)`. `None` within
/// [`KEPT_WAGES_TOLERANCE`], and for a stub dated outside the years the
/// derivation projects from, which says nothing about this year's box 1.
///
/// `from_document` says the entry's ledger entry cites a document. That is the
/// W-2 this warning asks for, and a warning that outlives following it could
/// never clear, so it stays silent. A document cannot make a gross salary box 1
/// (an offer letter is a document too), so that entry is named regardless.
pub fn kept_wages_warning(
    path: &str,
    kept: Amount,
    derived: Amount,
    from_document: bool,
    dto: &Value,
    read: ReadYear,
) -> Option<(&'static str, String)> {
    let year = i64::from(read.year);
    if paycheck_pay_date(dto).is_some_and(|d| d.0 != year && d.0 != year - 1) {
        return None;
    }
    let gap = (kept - derived).abs();
    if gap <= KEPT_WAGES_TOLERANCE {
        return None;
    }
    let gross_salary = kept > derived && money_at(dto, "/salary/annual") == Some(kept);
    if from_document && !gross_salary {
        return None;
    }
    let handover = format!(
        "to hand the field to the pull, remove the hand entry from the scenario (the next \
         pull fills it and keeps it live), or replace it with the W-2: `tax note figure {path} \
         --value <box 1> --source document:<W-2 path> --why 'W-2 box 1'`"
    );
    if gross_salary {
        return Some((
            "wages_kept_is_gross_salary",
            format!(
                "`{path}` holds {kept}, the paystub's gross annual salary, with no `pulled` \
                 stamp, so the pull kept it — but W-2 box 1 leaves out pretax 401(k), FSA and \
                 medical deductions. The newest paystub derives box 1 as {derived}, so the \
                 estimate overstates wages by about {gap}; {handover}"
            ),
        ));
    }
    let direction = if kept > derived { "above" } else { "below" };
    Some((
        "wages_kept_diverges",
        format!(
            "`{path}` holds a hand entry of {kept} with no `pulled` stamp, so the pull kept it \
             and the estimate reads it — but the newest paystub derives W-2 box 1 as {derived}, \
             leaving the entry {gap} {direction} it; {handover} (another employer's wages \
             belong in `unlinked_wages`)"
        ),
    ))
}

/// The newest check's TOTAL federal income tax withheld
/// (`current.federal_income_tax`) — regular plus any elected extra, as one
/// line; the split is ours to derive.
pub fn paycheck_current_federal(dto: &Value) -> Option<Amount> {
    money_at(dto, "/current/federal_income_tax")
}

/// The YTD federal income tax withheld as of the observed check — the drift
/// check's "actual" side (the exact pull maps this same node into the
/// scenario's `federal_withholding_ytd`).
pub fn paycheck_ytd_federal(dto: &Value) -> Option<Amount> {
    money_at(dto, "/ytd/federal_income_tax")
}

/// The provider's pay-frequency text, verbatim (for notes) — parse it with
/// `paycalendar::PayFrequency::parse`.
pub fn paycheck_frequency_raw(dto: &Value) -> Option<&str> {
    dto.pointer("/salary/pay_frequency").and_then(Value::as_str)
}

/// The derived `per_check_regular`: the newest check's total federal
/// withholding minus the owner's `per_check_extra` dial. Floored at zero —
/// `floored: true` says the dial claims more extra than the check shows
/// (the caller warns; the plan needs a human look).
pub struct RegularFeed {
    /// The `per_check_regular` to fill (already floored).
    pub amount: Amount,
    /// The subtraction went negative and was floored at zero.
    pub floored: bool,
    /// The check's total federal withholding, for prose.
    pub check_total: Amount,
}

pub fn per_check_regular(dto: &Value, per_check_extra: Amount) -> Option<RegularFeed> {
    let check_total = paycheck_current_federal(dto)?;
    let raw = check_total - per_check_extra;
    Some(RegularFeed {
        amount: raw.clamp_low(),
        floored: raw.is_negative(),
        check_total,
    })
}

/// The W-4 Step 4(c) extra withholding on the stub's election
/// (`w4.additional_federal_withholding`), when the stub carries that line.
pub fn paycheck_w4_extra(dto: &Value) -> Option<Amount> {
    money_at(dto, "/w4/additional_federal_withholding")
}

/// The rest of the year's withholding plan as one `paycheck/v1` stub states
/// it — the ONE derivation behind `tax pull`'s plan fill and the estimate's
/// plan check (`commands::plan_source`), so the plan the pull stores and the
/// plan the estimate runs on are computed the same way.
pub struct StubPlan {
    pub pay_date: Option<Civil>,
    /// The provider's pay-frequency text, verbatim.
    pub freq_raw: Option<String>,
    /// The checks left after the stub through Dec 31, or why there is no
    /// count.
    pub remaining_checks: Result<RemainingChecks, NoCount>,
    /// The stub's W-4 Step 4(c) extra, when the stub carries the line — the
    /// extra each remaining check withholds unless the W-4 changes.
    pub w4_extra: Option<Amount>,
    /// The regular withholding per check, or why the stub states none.
    pub regular: Result<RegularPlan, NoRegular>,
}

/// Why a stub states no `per_check_regular`, with a stable
/// [`NoRegular::code`] like [`NoCount`]'s.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum NoRegular {
    /// The stub carries no current federal income tax line.
    NoFederalLine,
    /// The 401(k) deferral reaches its limit this year, so the figure is a
    /// blend over the remaining checks — a count the stub cannot state
    /// ([`NoCount::AmbiguousCycle`]). The box-1 projection still steps on the
    /// cycle's first reading; the plan does not.
    AmbiguousStep(NoCount),
}

impl NoRegular {
    pub fn code(&self) -> &'static str {
        match self {
            NoRegular::NoFederalLine => "no_federal_line",
            NoRegular::AmbiguousStep(why) => why.code(),
        }
    }
}

impl std::fmt::Display for NoRegular {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            NoRegular::NoFederalLine => {
                f.write_str("the paystub carries no current federal_income_tax line")
            }
            NoRegular::AmbiguousStep(why) => write!(
                f,
                "the 401(k) deferral reaches its annual limit this year, so per_check_regular \
                 blends the step-up over the remaining checks — and {why}"
            ),
        }
    }
}

/// A remaining-check count and the pay cycle it was counted on.
pub struct RemainingChecks {
    pub count: u16,
    /// [`Cycle::label`]: "semimonthly, paydays the 5th and the 20th".
    pub cycle: String,
}

/// Why a stub states no remaining-check count. Each needs a different owner
/// action, so each carries its own [`NoCount::code`] — a consumer branches
/// on the code, never on the prose.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum NoCount {
    /// The paystub carries no `pay_date`.
    NoPayDate,
    /// A pay frequency the pay calendar does not model (the raw text, or
    /// `None` when absent).
    UnmodeledFrequency(Option<String>),
    /// The pay date is older than the year before the tax year.
    PredatesYear { pay_date: Civil, year: u16 },
    /// One semimonthly stub whose day fits two cycles that leave different
    /// counts; the paystub history holds no other stub to settle it.
    AmbiguousCycle {
        pay_date: Civil,
        ambiguity: Ambiguity,
    },
}

impl NoCount {
    pub fn code(&self) -> &'static str {
        match self {
            NoCount::NoPayDate => "no_pay_date",
            NoCount::UnmodeledFrequency(_) => "unmodeled_frequency",
            NoCount::PredatesYear { .. } => "predates_year",
            NoCount::AmbiguousCycle { .. } => "ambiguous_cycle",
        }
    }
}

impl std::fmt::Display for NoCount {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            NoCount::NoPayDate => f.write_str("no pay_date on the paystub"),
            NoCount::UnmodeledFrequency(raw) => write!(
                f,
                "pay_frequency `{}` is not a cadence the pay calendar models (weekly, \
                 biweekly, semimonthly, monthly)",
                raw.as_deref().unwrap_or("<missing>")
            ),
            NoCount::PredatesYear { pay_date, year } => write!(
                f,
                "the paystub ({}) predates tax year {year} by more than a year — pull a \
                 fresh one",
                dates::fmt_iso(*pay_date)
            ),
            NoCount::AmbiguousCycle {
                pay_date,
                ambiguity,
            } => {
                let [(a, a_left), (b, b_left)] = &ambiguity.readings;
                write!(
                    f,
                    "the one stored semimonthly paystub ({}) fits two pay cycles — {a} \
                     leaves {a_left} checks, {b} leaves {b_left} — and the next paystub \
                     settles it",
                    dates::fmt_iso(*pay_date)
                )
            }
        }
    }
}

/// The stub's regular withholding per check.
pub struct RegularPlan {
    /// The check's total federal line less [`Self::extra`], floored at zero —
    /// the flat figure before any 401(k)-limit step.
    pub feed: RegularFeed,
    /// The extra subtracted: the stub's W-4 Step 4(c) when it carries the
    /// line, else the plan's own `per_check_extra`.
    pub extra: Amount,
    pub extra_from_w4: bool,
    /// The 401(k)-limit step over the remaining checks.
    pub step: PlanStep,
}

impl RegularPlan {
    /// The plan's `per_check_regular`: the step's blend when the limit
    /// binds and the step is priced, else the flat figure.
    pub fn per_check(&self) -> Amount {
        match &self.step {
            PlanStep::Stepped { step, .. } => step.blended,
            _ => self.feed.amount,
        }
    }
}

/// Derive [`StubPlan`] from one stub. `plan_extra` is the scenario plan's
/// `per_check_extra`, subtracted from the check's federal line only when the
/// stub carries no W-4 Step 4(c) line of its own: the stub's 4(c) is what
/// the check actually withheld as extra, while the plan's figure may be a
/// raise not on a paycheck yet.
pub fn stub_plan(dto: &Value, read: ReadYear, plan_extra: Amount) -> StubPlan {
    let pay_date = paycheck_pay_date(dto);
    let freq_raw = paycheck_frequency_raw(dto);
    let remaining_checks = match (pay_date, read.cycle(dto)) {
        (None, _) => Err(NoCount::NoPayDate),
        (Some(_), None) => Err(NoCount::UnmodeledFrequency(freq_raw.map(str::to_string))),
        (Some(_), Some((date, _, cycle))) => match cycle.ambiguity(read.year) {
            Some(ambiguity) => Err(NoCount::AmbiguousCycle {
                pay_date: date,
                ambiguity,
            }),
            None => cycle
                .remaining(read.year)
                .map(|count| RemainingChecks {
                    count,
                    cycle: cycle.label(),
                })
                .ok_or(NoCount::PredatesYear {
                    pay_date: date,
                    year: read.year,
                }),
        },
    };
    let w4_extra = paycheck_w4_extra(dto);
    let extra = w4_extra.unwrap_or(plan_extra);
    let regular = match per_check_regular(dto, extra) {
        None => Err(NoRegular::NoFederalLine),
        Some(feed) => {
            let step = plan_step(dto, feed.amount, read);
            match (&step, &remaining_checks) {
                // A stepped blend is spread over the remaining checks: with
                // no count the plan can state, it states no blend either.
                (PlanStep::Stepped { .. }, Err(why @ NoCount::AmbiguousCycle { .. })) => {
                    Err(NoRegular::AmbiguousStep(why.clone()))
                }
                _ => Ok(RegularPlan {
                    step,
                    feed,
                    extra,
                    extra_from_w4: w4_extra.is_some(),
                }),
            }
        }
    };
    StubPlan {
        pay_date,
        freq_raw: freq_raw.map(str::to_string),
        remaining_checks,
        w4_extra,
        regular,
    }
}

// ------------------------------------------------------- the pay curve

/// How a figure read off the pay curve was reached.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum PayBasis {
    /// A stub's YTD, with no check between its pay date and the date asked
    /// about (or, for the non-payroll figures, dated rows summed).
    Rows,
    /// Checks between two stored stubs share the difference between them.
    Interpolated,
    /// The pay calendar projected checks past the newest stub.
    Projected,
    /// The pay calendar subtracted checks back from the oldest stored stub.
    BackProjected,
}

impl PayBasis {
    pub fn as_str(self) -> &'static str {
        match self {
            PayBasis::Rows => "rows",
            PayBasis::Interpolated => "interpolated",
            PayBasis::Projected => "projected",
            PayBasis::BackProjected => "back-projected",
        }
    }
}

/// One stub as a point on the year's pay curve.
#[derive(Debug, Clone)]
struct PayPoint {
    date: Civil,
    /// YTD taxable wages (gross less pretax deductions).
    wages: Amount,
    /// YTD state income tax withheld.
    state: Amount,
    /// The regular check's taxable pay and state withholding — the step
    /// the calendar projects with.
    per_check_wages: Amount,
    per_check_state: Amount,
}

fn point(stub: &Value) -> Option<PayPoint> {
    let s = Stub::read(stub);
    let date = paycheck_pay_date(stub)?;
    let gross = s.ytd.gross?;
    let pretax = |p: Option<Amount>| p.unwrap_or(Amount::ZERO);
    Some(PayPoint {
        date,
        wages: (gross - pretax(s.ytd.pretax)).clamp_low().min(gross),
        state: s.ytd.state.unwrap_or(Amount::ZERO),
        per_check_wages: (paycheck_per_check_gross(stub).unwrap_or(Amount::ZERO)
            - pretax(s.current.pretax))
        .clamp_low(),
        per_check_state: s.current.state.unwrap_or(Amount::ZERO),
    })
}

/// Which YTD line of the stub the curve reads.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum PayLine {
    /// Taxable wages: gross less pretax deductions.
    Wages,
    /// State income tax withheld.
    State,
}

impl PayLine {
    fn ytd(self, p: &PayPoint) -> Amount {
        match self {
            PayLine::Wages => p.wages,
            PayLine::State => p.state,
        }
    }

    fn per_check(self, p: &PayPoint) -> Amount {
        match self {
            PayLine::Wages => p.per_check_wages,
            PayLine::State => p.per_check_state,
        }
    }
}

/// The year's pay curve: the stubs (the stored history, or just the newest),
/// the newest one's cadence, and the year's projected box-1 wages (the same
/// projection the `wages` fill lands, so the curve ends the year on that
/// figure). The ONE reading of a paystub's YTD as of a date, shared by the
/// Schedule AI wage series (`period_income`) and the MA part-year wages
/// (`ma_fill`): a stub's YTD stands when the pay calendar puts no check
/// between it and the date; checks between two stubs share the difference by
/// count; checks past the newest stub are projected toward the year's box 1
/// (or at the regular check for a line with no year figure); checks before
/// the oldest stub are subtracted at the regular check
/// ([`paycheck_per_check_gross`] less the newest pretax deductions).
pub struct PayCurve {
    points: Vec<PayPoint>,
    year: u16,
    freq: Option<PayFrequency>,
    year_wages: Option<Amount>,
}

impl PayCurve {
    /// `None` when no stub of the year carries a pay date and a YTD gross:
    /// a curve with no point cannot read anything.
    pub fn new(stubs: &[&Value], read: ReadYear) -> Option<PayCurve> {
        let year = read.year;
        let mut points: Vec<PayPoint> = stubs
            .iter()
            .filter_map(|s| point(s))
            .filter(|p| p.date.0 == i64::from(year))
            .collect();
        if points.is_empty() {
            return None;
        }
        points.sort_by_key(|p| p.date);
        points.dedup_by_key(|p| p.date);
        let newest = stubs
            .iter()
            .filter(|s| paycheck_pay_date(s).is_some_and(|d| d.0 == i64::from(year)))
            .max_by_key(|s| paycheck_pay_date(s))?;
        let stub = Stub::read(newest);
        Some(PayCurve {
            freq: stub.frequency,
            year_wages: insp_box1_wages(newest, read).and_then(|s| Amount::parse(&s).ok()),
            points,
            year,
        })
    }

    /// The line's YTD through `d` (inclusive), and how it was reached.
    pub fn at(&self, d: Civil, line: PayLine) -> Result<(Amount, PayBasis), String> {
        if d < (i64::from(self.year), 1, 1) {
            return Ok((Amount::ZERO, PayBasis::Rows));
        }
        if self.points.is_empty() {
            return Err("no paystub of the year".into());
        }
        let no_cadence = || {
            "the paystub's pay frequency is not one the pay calendar models, so the \
             checks between stubs cannot be counted"
                .to_string()
        };
        if let Some(i) = self.points.iter().rposition(|p| p.date <= d) {
            let p = &self.points[i];
            if p.date == d {
                return Ok((line.ytd(p), PayBasis::Rows));
            }
            let freq = self.freq.ok_or_else(no_cadence)?;
            let paid = pay_dates_between(freq, p.date, p.date, d);
            if paid == 0 {
                return Ok((line.ytd(p), PayBasis::Rows));
            }
            // Between two stored stubs: the checks in the gap share the
            // difference between them, by count.
            if let Some(q) = self.points.get(i + 1) {
                let span = pay_dates_between(freq, p.date, p.date, q.date).max(paid);
                let gap = line.ytd(q) - line.ytd(p);
                let share = i128::from(gap.cents()) * i128::from(paid) / i128::from(span);
                return Ok((
                    line.ytd(p) + Amount::from_cents(share as i64),
                    PayBasis::Interpolated,
                ));
            }
            let ytd = line.ytd(p);
            let projected = match (
                line,
                self.year_wages,
                remaining_checks(freq, p.date, self.year),
            ) {
                (PayLine::Wages, Some(year_wages), Some(left)) if left > 0 => {
                    let rest = year_wages - ytd;
                    ytd + Amount::from_cents(
                        (i128::from(rest.cents()) * i128::from(paid.min(u32::from(left)))
                            / i128::from(left)) as i64,
                    )
                }
                _ => ytd + Amount::from_cents(line.per_check(p).cents() * i64::from(paid)),
            };
            return Ok((projected, PayBasis::Projected));
        }
        // Before the oldest stored stub: subtract the checks paid since.
        let e = &self.points[0];
        let freq = self.freq.ok_or_else(no_cadence)?;
        let since = pay_dates_between(freq, e.date, d, e.date);
        let value = (line.ytd(e)
            - Amount::from_cents(line.per_check(e).cents() * i64::from(since)))
        .clamp_low();
        Ok((value, PayBasis::BackProjected))
    }

    /// The line's YTD at the end of each month before the oldest stored
    /// stub's month, January first (empty when that stub is in January):
    /// the months the history holds no stub for, read the way [`Self::at`]
    /// reads any date before the oldest stub (`back-projected`). The income
    /// history's months take these (`tax estimate --income`). An error says
    /// why the calendar cannot count the checks.
    pub fn month_ends_before_oldest(&self, line: PayLine) -> Result<Vec<Amount>, String> {
        let Some(oldest) = self.points.first() else {
            return Ok(Vec::new());
        };
        (1..oldest.date.1)
            .map(|month| {
                let next = format!("{:04}-{:02}-01", self.year, month + 1);
                let end = iso_days(&next)
                    .and_then(|d| iso_from_days(d - 1))
                    .and_then(|iso| dates::parse_iso(&iso).ok())
                    .ok_or_else(|| format!("`{next}` is not a date"))?;
                self.at(end, line).map(|(value, _)| value)
            })
            .collect()
    }

    /// The line's total over `[start, end]`.
    pub fn between(
        &self,
        start: &str,
        end: &str,
        line: PayLine,
    ) -> Result<(Amount, PayBasis), String> {
        let civil = |iso: &str| dates::parse_iso(iso).map_err(|_| format!("`{iso}` is not a date"));
        let day_before = iso_days(start)
            .and_then(|d| iso_from_days(d - 1))
            .ok_or_else(|| format!("`{start}` is not a date"))?;
        let (to, b1) = self.at(civil(end)?, line)?;
        let (from, b0) = self.at(civil(&day_before)?, line)?;
        Ok(((to - from).clamp_low(), b0.max(b1)))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn paycheck(gross_annual: &str, ytd_gross: &str, ytd_pretax: Option<&str>) -> Value {
        let mut ytd = json!({ "gross_pay": { "amount": ytd_gross, "currency": "USD" } });
        if let Some(p) = ytd_pretax {
            ytd["pretax_deductions"] = json!({ "amount": p, "currency": "USD" });
        }
        json!({
            "schema": "paycheck/v1",
            "ytd": ytd,
            "salary": { "annual": { "amount": gross_annual, "currency": "USD" } }
        })
    }

    /// `insp_box1_wages` for `year`, with that year's params when this build
    /// carries them.
    fn box1(dto: &Value, year: u16) -> Option<String> {
        let params = Params::load(year).ok();
        insp_box1_wages(dto, ReadYear::new(year, params.as_ref()))
    }

    #[test]
    fn nets_out_the_pretax_share_of_ytd_pay() {
        // 15,000 pretax of 120,000 YTD gross → 12.5% pretax share; 235,000 gross
        // salary scales to 235,000 × (120,000 − 15,000) / 120,000 = 205,625.
        let dto = paycheck("235000.00", "120000.00", Some("15000.00"));
        assert_eq!(box1(&dto, 2026).as_deref(), Some("205625.00"));
    }

    #[test]
    fn falls_back_to_gross_before_any_ytd_pay() {
        // First pull of a new year: no YTD gross to scale from → the gross salary,
        // exactly the old verbatim lift's behavior.
        let dto = paycheck("235000.00", "0.00", None);
        assert_eq!(box1(&dto, 2026).as_deref(), Some("235000.00"));
    }

    #[test]
    fn absent_pretax_reads_as_no_deferrals_so_box_1_is_gross() {
        // A genuinely deferral-free paycheck (no pretax node) nets to gross.
        let dto = paycheck("235000.00", "120000.00", None);
        assert_eq!(box1(&dto, 2026).as_deref(), Some("235000.00"));
    }

    #[test]
    fn a_negative_pretax_figure_cannot_push_box_1_above_gross() {
        // Defensive: a malformed negative pretax would make YTD taxable exceed
        // gross; the cap holds box-1 at the salary rather than inflating it.
        let dto = paycheck("235000.00", "120000.00", Some("-5000.00"));
        assert_eq!(box1(&dto, 2026).as_deref(), Some("235000.00"));
    }

    /// The synthetic front-loaded stub (tests/fixtures/README.md): semimonthly
    /// $10,000 checks deferring $1,000 to a 401(k) + $500 FSA, $19,000 of the
    /// 2026 $24,500 limit deferred by the Aug 20 check (8 checks left).
    fn front_loaded() -> Value {
        serde_json::from_str(include_str!(
            "../../tests/fixtures/paycheck/front-loaded-401k.json"
        ))
        .unwrap()
    }

    #[test]
    fn box_1_stops_the_401k_at_the_annual_limit() {
        // YTD taxable 160,000 − 27,000 = 133,000; 8 checks × (10,000 − 500
        // FSA) = 76,000; minus the 5,500 of 401(k) room left (not the flat
        // 8,000 the per-check rate would project) = 203,500.
        assert_eq!(box1(&front_loaded(), 2026).as_deref(), Some("203500.00"));
        // A year with no params has no limit, and the cap-aware path needs
        // one — it falls back to the YTD ratio: 240,000 × 133,000 / 160,000.
        assert_eq!(
            cap_aware_box1(&front_loaded(), ReadYear::new(2026, None)),
            None,
            "no limit → no cap-aware projection"
        );
        assert_eq!(
            insp_box1_wages(&front_loaded(), ReadYear::new(2026, None)).as_deref(),
            Some("199500.00")
        );
    }

    #[test]
    fn a_prior_year_stub_projects_the_full_year_from_a_zero_deferral_start() {
        // A Dec 20 2025 check read for 2026: none of its YTD belongs to 2026;
        // 24 semimonthly checks × 9,500 − 24 × 1,000 (24,000 fits the limit).
        let mut dto = front_loaded();
        dto["pay_date"] = json!("2025-12-20");
        assert_eq!(box1(&dto, 2026).as_deref(), Some("204000.00"));
        // Without the pay calendar there is only the YTD ratio, which is the old
        // year's: nothing.
        let mut no_calendar = dto.clone();
        no_calendar["salary"]["pay_frequency"] = json!("Quarterly");
        assert_eq!(box1(&no_calendar, 2026), None);
        // A stub from AFTER the tax year describes another year's pay.
        dto["pay_date"] = json!("2027-01-05");
        assert_eq!(box1(&dto, 2026), None);
    }

    /// What a pull may take of the year before's last check.
    #[test]
    fn the_year_before_projects_without_its_year_to_date_block() {
        let read = ReadYear::new(2027, None);
        let dated = |date: &str, ytd: &str, current: &str| {
            let mut dto = front_loaded();
            dto["pay_date"] = json!(date);
            for (block, amount) in [("ytd", ytd), ("current", current)] {
                dto[block]["retirement_401k"] = json!({ "amount": amount, "currency": "USD" });
            }
            dto
        };
        let check = dated("2026-12-20", "12000.00", "500.00");
        let projects = |check: &Value| match last_years(check, read) {
            Some(LastYears::Projects { check, dated }) => Some((check, dated)),
            _ => None,
        };
        let (left, date) = projects(&check).unwrap();
        assert_eq!(date, "2026-12-20");
        assert!(left.get("ytd").is_none());
        assert_eq!(left["current"], check["current"]);
        assert!(projects(&dated("2026-12-20", "0.00", "0.00")).is_some());
        // Stopped at the 2026 limit of 24,500, cut short at it, or gone over.
        for (ytd, current) in [
            ("24500.00", "0.00"),
            ("24500.00", "300.00"),
            ("9000.00", "0.00"),
        ] {
            let check = dated("2026-12-20", ytd, current);
            let Some(LastYears::Not(why)) = last_years(&check, read) else {
                panic!("{ytd} {current} projects");
            };
            assert!(why.contains("the 2026 limit of $24500.00"), "{why}");
        }
        for date in ["2027-01-05", "2025-12-20", "2028-01-05", "soon"] {
            assert!(last_years(&dated(date, "0.00", "0.00"), read).is_none());
        }
        assert_eq!(
            of_another_year(&dated("2027-01-05", "0.00", "0.00"), 2027),
            None
        );
        for date in ["2026-12-31", "2028-01-01", "soon"] {
            assert!(of_another_year(&dated(date, "0.00", "0.00"), 2027).is_some());
        }
    }

    #[test]
    fn box_1_falls_back_to_the_ytd_ratio_without_the_current_pretax_line() {
        let mut dto = front_loaded();
        dto["current"]
            .as_object_mut()
            .unwrap()
            .remove("pretax_deductions");
        assert_eq!(box1(&dto, 2026).as_deref(), Some("199500.00"));
    }

    #[test]
    fn w4_status_maps_step_1c_onto_the_withholding_table() {
        let p = W4Status::parse;
        assert_eq!(p("Married filing jointly"), Some(W4Status::Mfj));
        assert_eq!(p("MARRIED"), Some(W4Status::Mfj));
        assert_eq!(
            p("Single or Married filing separately"),
            Some(W4Status::Single)
        );
        assert_eq!(p("Head of household"), Some(W4Status::Hoh));
        assert_eq!(
            p("Married filing jointly or Qualifying surviving spouse"),
            Some(W4Status::Mfj)
        );
        assert_eq!(p("Qualifying surviving spouse"), Some(W4Status::Mfj));
        assert_eq!(p("Widow(er)"), Some(W4Status::Mfj));
        assert_eq!(p("Exempt-ish"), None);
    }

    #[test]
    fn plan_step_prices_the_front_loaded_stub() {
        let p = Params::load(2026).unwrap();
        // Withholding wages 10,000 − 1,500 = 8,500/check (22% band, MFJ):
        // a stopped 1,000 → +220, the 500 partial → +110. 5 × 1,500 +
        // 1,610 + 2 × 1,720 = 12,550 → 1,568.75 a check.
        let read = ReadYear::new(2026, Some(&p));
        match plan_step(&front_loaded(), Amount::from_dollars(1500), read) {
            PlanStep::Stepped { projection, step } => {
                assert_eq!(projection.limit, Amount::from_dollars(24500));
                assert_eq!(projection.ytd_401k, Amount::from_dollars(19000));
                let path = projection.path;
                assert_eq!(
                    (path.full_checks, path.capped_checks),
                    (5, 2),
                    "5 full, 1 partial, 2 capped"
                );
                assert_eq!(step.after, Amount::from_dollars(1720));
                assert_eq!(step.partial_check, Some(Amount::from_dollars(1610)));
                assert_eq!(step.blended, Amount::from_cents(156875));
            }
            _ => panic!("expected a priced step"),
        }
    }

    #[test]
    fn plan_step_says_why_it_cannot_price_or_does_not_step() {
        let p = Params::load(2026).unwrap();
        let read = ReadYear::new(2026, Some(&p));
        let base = Amount::from_dollars(1500);
        // No W-4 block → the step binds but is unpriced, with the reason.
        let mut no_w4 = front_loaded();
        no_w4.as_object_mut().unwrap().remove("w4");
        let unpriced = |dto: &Value| match plan_step(dto, base, read) {
            PlanStep::Unpriced { projection, reason } => {
                assert_eq!(projection.path.capped_checks, 2);
                reason
            }
            _ => panic!("expected unpriced"),
        };
        assert_eq!(unpriced(&no_w4), Unpriced::NoW4);
        assert_eq!(unpriced(&no_w4).code(), "no_w4");
        // Each reason carries its own code: a pre-2020 allowance W-4, an
        // exempt one, and an unmapped status.
        let mut legacy = front_loaded();
        legacy["w4"]["allowances"] = json!(2);
        assert_eq!(unpriced(&legacy).code(), "pre_2020_w4");
        let mut exempt = front_loaded();
        exempt["w4"]["exempt"] = json!(true);
        assert_eq!(unpriced(&exempt).code(), "exempt_w4");
        let mut odd = front_loaded();
        odd["w4"]["filing_status"] = json!("Nonresident alien");
        let reason = unpriced(&odd);
        assert_eq!(reason.code(), "unmapped_w4_filing_status");
        assert!(reason.to_string().contains("Nonresident alien"));
        // Past the limit and still deferring: no ceiling to step at.
        let mut past = front_loaded();
        past["ytd"]["retirement_401k"] = json!({ "amount": "25000.00", "currency": "USD" });
        assert!(matches!(
            plan_step(&past, base, read),
            PlanStep::PastLimit { .. }
        ));
        // Deferral already stopped (no current 401(k) row): flat.
        let mut stopped = front_loaded();
        stopped["current"]
            .as_object_mut()
            .unwrap()
            .remove("retirement_401k");
        assert!(matches!(plan_step(&stopped, base, read), PlanStep::Flat));
        // A limit that does not bind before Dec 31: flat.
        let mut modest = front_loaded();
        modest["ytd"]["retirement_401k"] = json!({ "amount": "10000.00", "currency": "USD" });
        assert!(matches!(plan_step(&modest, base, read), PlanStep::Flat));
    }

    #[test]
    fn no_salary_node_yields_nothing_to_map() {
        let dto = json!({ "schema": "paycheck/v1", "ytd": { "gross_pay": { "amount": "1.00", "currency": "USD" } } });
        assert_eq!(box1(&dto, 2026), None);
    }

    /// The trades-capture reader end to end through the pure engine: a
    /// synthetic capture with one full round trip (buy $1,000 out, sell
    /// $1,250 in — newest first, as the provider emits) derives "250.00".
    #[test]
    fn trades_short_term_gains_computes_realized_from_a_capture() {
        // A synthetic round trip on one provider: buy $1,000 out, sell $1,250
        // in — newest first, as the provider emits — derives 250.00.
        let round_trip = |provider: &str, symbol: &str, open: &str, close: &str| {
            trades::assemble(
                provider,
                2026,
                "2026-08-24",
                &[(
                    "brokerage-transaction-list/v1",
                    json!({
                        "schema": "brokerage-transaction-list/v1",
                        "items": [
                            { "id": "2", "date": "2026-03-09", "type": "TRADE", "symbol": symbol,
                              "quantity": "-10", "net_amount": { "amount": close, "currency": "USD" },
                              "position_effect": "CLOSING", "status": "VALID" },
                            { "id": "1", "date": "2026-03-02", "type": "TRADE", "symbol": symbol,
                              "quantity": "10", "net_amount": { "amount": open, "currency": "USD" },
                              "position_effect": "OPENING", "status": "VALID" }
                        ]
                    }),
                )],
                &[],
            )
        };
        let schw = round_trip("schw", "XYZ", "-1000.00", "1250.00");
        assert_eq!(
            trades_short_term_gains(&[&schw], "2026-08-24").as_deref(),
            Some("250.00")
        );

        // The figure is a HOUSEHOLD aggregate: two providers' captures derive
        // one summed figure in one computation (250 schw + 100 rhd), never a
        // first-provider-wins fill. (The second capture is rhd-shaped — the
        // dispatch is provider-qualified.)
        let other = trades::assemble(
            "rhd",
            2026,
            "2026-08-24",
            &[(
                "transaction-list/v1",
                json!({ "schema": "transaction-list/v1", "items": [
                    { "id": "r2", "date": "2026-04-09", "symbol": "ABCD", "side": "sell",
                      "cumulative_quantity": "5.00000000",
                      "executed_notional": { "amount": "601.00", "currency": "USD" },
                      "fees": { "amount": "0.50", "currency": "USD" }, "state": "filled" },
                    { "id": "r1", "date": "2026-04-02", "symbol": "ABCD", "side": "buy",
                      "cumulative_quantity": "5.00000000",
                      "executed_notional": { "amount": "500.00", "currency": "USD" },
                      "fees": { "amount": "0.50", "currency": "USD" }, "state": "filled" }
                ] }),
            )],
            &[],
        );
        assert_eq!(
            trades_short_term_gains(&[&schw, &other], "2026-08-24").as_deref(),
            Some("350.00")
        );

        // No readable capture → nothing to derive (an impostor entry alone,
        // or an empty set).
        let impostor = json!({ "schema": "other/v1" });
        assert_eq!(trades_short_term_gains(&[&impostor], "2026-08-24"), None);
        assert_eq!(trades_short_term_gains(&[], "2026-08-24"), None);
        assert_eq!(trades_long_term_gains(&[], "2026-08-24"), None);
    }

    /// A lot held more than a year inside the capture fills
    /// `long_term_gains`, not `short_term_gains`: the engine's term splits
    /// the one computation between the two readers.
    #[test]
    fn a_pair_held_more_than_a_year_derives_long_term() {
        let capture = trades::assemble(
            "schw",
            2026,
            "2026-08-24",
            &[(
                "brokerage-transaction-list/v1",
                json!({
                    "schema": "brokerage-transaction-list/v1",
                    "items": [
                        { "id": "4", "date": "2026-03-09", "type": "TRADE", "symbol": "LNG",
                          "quantity": "-10", "net_amount": { "amount": "1250.00", "currency": "USD" },
                          "position_effect": "CLOSING", "status": "VALID" },
                        { "id": "3", "date": "2026-03-09", "type": "TRADE", "symbol": "SHT",
                          "quantity": "-10", "net_amount": { "amount": "1100.00", "currency": "USD" },
                          "position_effect": "CLOSING", "status": "VALID" },
                        { "id": "2", "date": "2026-03-02", "type": "TRADE", "symbol": "SHT",
                          "quantity": "10", "net_amount": { "amount": "-1000.00", "currency": "USD" },
                          "position_effect": "OPENING", "status": "VALID" },
                        { "id": "1", "date": "2025-03-02", "type": "TRADE", "symbol": "LNG",
                          "quantity": "10", "net_amount": { "amount": "-1000.00", "currency": "USD" },
                          "position_effect": "OPENING", "status": "VALID" }
                    ]
                }),
            )],
            &[],
        );
        assert_eq!(
            trades_long_term_gains(&[&capture], "2026-08-24").as_deref(),
            Some("250.00")
        );
        assert_eq!(
            trades_short_term_gains(&[&capture], "2026-08-24").as_deref(),
            Some("100.00")
        );
    }

    #[test]
    fn per_check_regular_subtracts_the_dial_and_floors_at_zero() {
        let dto = json!({
            "schema": "paycheck/v1",
            "current": { "federal_income_tax": { "amount": "1500.00", "currency": "USD" } }
        });
        // total 1,500 − extra 400 = 1,100 regular.
        let feed = per_check_regular(&dto, Amount::from_dollars(400)).unwrap();
        assert_eq!(feed.amount, Amount::from_dollars(1100));
        assert!(!feed.floored);
        assert_eq!(feed.check_total, Amount::from_dollars(1500));
        // A dial claiming more extra than the whole check floors at zero and
        // says so — the plan needs a human look, not a negative figure.
        let feed = per_check_regular(&dto, Amount::from_dollars(1600)).unwrap();
        assert_eq!(feed.amount, Amount::ZERO);
        assert!(feed.floored);
        // No current-check line → nothing to derive.
        assert!(per_check_regular(&json!({ "schema": "paycheck/v1" }), Amount::ZERO).is_none());
    }

    /// The synthetic semimonthly stub (tests/fixtures/README.md): a $650.08
    /// federal line carrying a $50 W-4 Step 4(c) extra.
    fn stub_2026() -> Value {
        serde_json::from_str(include_str!("../../tests/fixtures/paycheck/stub-2026.json")).unwrap()
    }

    fn y2026() -> (Params, u16) {
        (Params::load(2026).unwrap(), 2026)
    }

    #[test]
    fn the_stub_plan_splits_the_federal_line_on_the_w4_extra() {
        let (params, year) = y2026();
        let read = ReadYear::new(year, Some(&params));
        let mut dto = stub_2026();
        dto["pay_date"] = json!("2026-10-05");
        // The plan's own extra (400) is NOT subtracted: the stub's W-4 says
        // what the check withheld as extra.
        let plan = stub_plan(&dto, read, Amount::from_dollars(400));
        let checks = plan.remaining_checks.as_ref().unwrap();
        assert_eq!(checks.count, 5);
        assert_eq!(checks.cycle, "semimonthly, paydays the 5th and the 20th");
        assert_eq!(plan.w4_extra, Some(Amount::from_dollars(50)));
        let regular = plan.regular.as_ref().unwrap();
        assert!(regular.extra_from_w4);
        assert_eq!(regular.feed.check_total, Amount::parse("650.08").unwrap());
        assert_eq!(regular.per_check(), Amount::parse("600.08").unwrap());

        // A stub without the Step 4(c) line falls back to the plan's extra.
        dto["w4"]
            .as_object_mut()
            .unwrap()
            .remove("additional_federal_withholding");
        let plan = stub_plan(&dto, read, Amount::from_dollars(400));
        assert_eq!(plan.w4_extra, None);
        let regular = plan.regular.unwrap();
        assert!(!regular.extra_from_w4);
        assert_eq!(regular.per_check(), Amount::parse("250.08").unwrap());
    }

    #[test]
    fn the_stub_plan_says_why_it_has_no_count() {
        let (params, year) = y2026();
        let read = ReadYear::new(year, Some(&params));
        let mut dto = stub_2026();
        dto["salary"]["pay_frequency"] = json!("Quarterly");
        let no_count = |dto: &Value, read: ReadYear| {
            stub_plan(dto, read, Amount::ZERO)
                .remaining_checks
                .err()
                .unwrap()
        };
        let why = no_count(&dto, read);
        assert_eq!(why.code(), "unmodeled_frequency");
        assert!(why.to_string().contains("`Quarterly`"), "{why}");
        dto.as_object_mut().unwrap().remove("pay_date");
        let why = no_count(&dto, read);
        assert_eq!(why, NoCount::NoPayDate);
        assert_eq!(why.code(), "no_pay_date");
        assert_eq!(why.to_string(), "no pay_date on the paystub");
        let mut old = stub_2026();
        old["pay_date"] = json!("2024-12-20");
        let why = no_count(&old, read);
        assert_eq!(why.code(), "predates_year");
        assert!(why.to_string().contains("predates tax year 2026"), "{why}");
    }

    /// One semimonthly stub on the 15th fits the 1st/15th cycle (4 checks
    /// after Oct 15) and the 15th/last-day cycle (5): the plan's count
    /// refuses it. A stored stub on the other payday settles either way.
    #[test]
    fn a_one_stub_semimonthly_15th_is_ambiguous_until_the_history_settles_it() {
        let (params, year) = y2026();
        let mut dto = stub_2026();
        dto["pay_date"] = json!("2026-10-15");
        let why = stub_plan(&dto, ReadYear::new(year, Some(&params)), Amount::ZERO)
            .remaining_checks
            .err()
            .unwrap();
        assert_eq!(why.code(), "ambiguous_cycle");
        let text = why.to_string();
        for part in [
            "2026-10-15",
            "paydays the 15th and the last day leaves 5 checks",
            "paydays the 1st and the 15th leaves 4",
        ] {
            assert!(text.contains(part), "{part}: {text}");
        }

        let with = |dates: &[Civil]| {
            let read = ReadYear {
                pay_dates: dates,
                ..ReadYear::new(year, Some(&params))
            };
            stub_plan(&dto, read, Amount::ZERO)
                .remaining_checks
                .ok()
                .unwrap()
        };
        // An Oct 1 stub stored: the 1st/15th cycle, 4 checks left.
        let left = with(&[(2026, 10, 1)]);
        assert_eq!(left.count, 4);
        assert_eq!(
            left.cycle,
            "semimonthly, paydays the 1st and the 15th (read from 2 stored paystubs)"
        );
        // A Sep 30 stub stored: the 15th/last-day cycle, 5 left.
        let left = with(&[(2026, 9, 30)]);
        assert_eq!(left.count, 5);
        assert_eq!(
            left.cycle,
            "semimonthly, paydays the 15th and the last day (read from 2 stored paystubs)"
        );
        // The box-1 projection reads the same count from the same history.
        let read = ReadYear {
            pay_dates: &[(2026, 10, 1)],
            ..ReadYear::new(year, Some(&params))
        };
        assert_eq!(deferral_projection(&dto, read).unwrap().remaining, 4);
        // No 401(k) step on this stub: the regular line does not depend on
        // the count, so it stands even while the count is ambiguous.
        let plan = stub_plan(&dto, ReadYear::new(year, Some(&params)), Amount::ZERO);
        assert_eq!(
            plan.regular.unwrap().per_check(),
            Amount::parse("600.08").unwrap()
        );
    }

    /// The front-loaded 401(k) stub on Aug 15 with no history: the limit
    /// binds, so per_check_regular would blend the step over the remaining
    /// checks — 9 on the 15th/last-day reading, 8 on the 1st/15th. The plan
    /// states neither the count nor the blend; box 1 still projects on the
    /// first reading. A stored Jul 31 stub settles it and the blend returns.
    #[test]
    fn a_stepped_blend_over_an_ambiguous_count_is_not_derived() {
        let (params, year) = y2026();
        let mut dto = front_loaded();
        dto["pay_date"] = json!("2026-08-15");
        let read = ReadYear::new(year, Some(&params));
        let plan = stub_plan(&dto, read, Amount::ZERO);
        assert_eq!(
            plan.remaining_checks.as_ref().err().unwrap().code(),
            "ambiguous_cycle"
        );
        let why = plan.regular.err().unwrap();
        assert_eq!(why.code(), "ambiguous_cycle");
        assert!(matches!(why, NoRegular::AmbiguousStep(_)));
        let text = why.to_string();
        assert!(text.contains("blends the step-up"), "{text}");
        assert!(text.contains("the next paystub settles it"), "{text}");
        assert_eq!(deferral_projection(&dto, read).unwrap().remaining, 9);

        let settled = ReadYear {
            pay_dates: &[(2026, 7, 31)],
            ..read
        };
        let plan = stub_plan(&dto, settled, Amount::ZERO);
        assert_eq!(plan.remaining_checks.as_ref().unwrap().count, 9);
        let regular = plan.regular.unwrap();
        assert!(matches!(regular.step, PlanStep::Stepped { .. }));
    }

    /// The 401(k)-limit step rides in the same derivation the pull fill and
    /// the estimate's plan check share.
    #[test]
    fn the_stub_plan_carries_the_401k_limit_step() {
        let (params, year) = y2026();
        let read = ReadYear::new(year, Some(&params));
        let plan = stub_plan(&front_loaded(), read, Amount::ZERO);
        assert_eq!(plan.remaining_checks.as_ref().unwrap().count, 8);
        let regular = plan.regular.unwrap();
        assert!(matches!(regular.step, PlanStep::Stepped { .. }));
        assert_eq!(regular.feed.amount, Amount::from_dollars(1500));
        assert_eq!(regular.per_check(), Amount::parse("1568.75").unwrap());
    }

    /// The months before the oldest stored stub read as `at` reads any date
    /// before it: the stub's YTD less the regular checks paid since.
    #[test]
    fn month_ends_before_the_oldest_stub_are_back_projected() {
        let stub = |frequency: Option<&str>| {
            let mut s = json!({
                "schema": "paycheck/v1",
                "pay_date": "2026-03-30",
                "gross_pay": { "amount": "5000.00", "currency": "USD" },
                "current": { "pretax_deductions": { "amount": "0.00", "currency": "USD" } },
                "ytd": {
                    "gross_pay": { "amount": "30000.00", "currency": "USD" },
                    "pretax_deductions": { "amount": "0.00", "currency": "USD" }
                },
                "salary": {
                    "annual": { "amount": "120000.00", "currency": "USD" },
                    "per_check": { "amount": "5000.00", "currency": "USD" }
                }
            });
            if let Some(f) = frequency {
                s["salary"]["pay_frequency"] = json!(f);
            }
            s
        };
        let read = ReadYear::new(2026, None);
        let a = |s: &str| Amount::parse(s).unwrap();
        // Semimonthly on the 15th and 30th: Feb 15, Feb 28, Mar 15 and Mar 30
        // come after January 31; Mar 15 and Mar 30 after February 28.
        let known = stub(Some("SemiMonthly"));
        let curve = PayCurve::new(&[&known], read).unwrap();
        assert_eq!(
            curve.month_ends_before_oldest(PayLine::Wages),
            Ok(vec![a("10000.00"), a("20000.00")])
        );
        let (jan, basis) = curve.at((2026, 1, 31), PayLine::Wages).unwrap();
        assert_eq!((jan, basis), (a("10000.00"), PayBasis::BackProjected));
        // No cadence: the calendar cannot count the checks, and says so.
        let unknown = stub(None);
        let err = PayCurve::new(&[&unknown], read)
            .unwrap()
            .month_ends_before_oldest(PayLine::Wages)
            .unwrap_err();
        assert!(err.contains("pay frequency"), "{err}");
    }

    // ------------------------------------------- Additional Medicare Tax

    /// A synthetic stub: YTD gross, 401(k), FSA (their sum is the pretax
    /// total) and Medicare tax, paid on `pay_date`.
    fn medicare_stub(pay_date: &str, gross: &str, k401: &str, fsa: &str, medicare: &str) -> Value {
        let money = |a: &str| json!({ "amount": a, "currency": "USD" });
        let pretax = (Amount::parse(k401).unwrap() + Amount::parse(fsa).unwrap())
            .money()
            .amount;
        json!({
            "schema": "paycheck/v1",
            "pay_date": pay_date,
            "ytd": {
                "gross_pay": money(gross),
                "retirement_401k": money(k401),
                "fsa_contributions": money(fsa),
                "pretax_deductions": money(&pretax),
                "medicare_tax": money(medicare)
            }
        })
    }

    fn medicare_read(dto: &Value) -> Option<AdditionalMedicareRead> {
        let params = Params::load(2026).ok();
        additional_medicare_read(dto, ReadYear::new(2026, params.as_ref()))
    }

    fn medicare_fill(dto: &Value) -> Option<String> {
        let params = Params::load(2026).ok();
        paycheck_additional_medicare(dto, ReadYear::new(2026, params.as_ref()))
    }

    #[test]
    fn under_200k_of_medicare_wages_withholds_nothing() {
        // 150,000 gross, 2,000 FSA: 148,000 Medicare wages × 1.45% = 2,146.
        let dto = medicare_stub("2026-07-15", "150000.00", "15000.00", "2000.00", "2146.00");
        let r = medicare_read(&dto).unwrap();
        assert_eq!(r.medicare_wages, Amount::parse("148000").unwrap());
        assert_eq!(r.expected, Amount::ZERO);
        assert_eq!(medicare_fill(&dto).as_deref(), Some("0.00"));
    }

    #[test]
    fn crossing_200k_mid_year_withholds_exactly_0_9_percent_of_the_excess() {
        // 230,000 gross, 401(k) 23,000 (stays in Medicare wages), FSA 5,000:
        // 225,000 Medicare wages → 3,262.50 regular + 0.9% × 25,000 = 225.
        let dto = medicare_stub("2026-11-15", "230000.00", "23000.00", "5000.00", "3487.50");
        let r = medicare_read(&dto).unwrap();
        assert_eq!(r.medicare_wages, Amount::parse("225000").unwrap());
        assert_eq!(r.expected, Amount::parse("225").unwrap());
        assert_eq!(medicare_fill(&dto).as_deref(), Some("225.00"));
    }

    #[test]
    fn a_section_125_deduction_reduces_the_base_but_a_401k_does_not() {
        // 210,000 gross with a 6,000 FSA: Medicare wages 204,000, so the
        // excess is 4,000 → 36.00 — not the 90.00 gross alone would give.
        // The 20,000 401(k) stays in the base.
        let dto = medicare_stub("2026-12-15", "210000.00", "20000.00", "6000.00", "2994.00");
        let r = medicare_read(&dto).unwrap();
        assert_eq!(r.medicare_wages, Amount::parse("204000").unwrap());
        assert_eq!(medicare_fill(&dto).as_deref(), Some("36.00"));
    }

    #[test]
    fn a_rounding_residual_under_the_line_reads_as_zero() {
        // 148,000 Medicare wages: 2,146.00 exactly; the checks' per-check
        // rounding left the stub 0.37 over it.
        let dto = medicare_stub("2026-07-15", "150000.00", "15000.00", "2000.00", "2146.37");
        assert_eq!(
            medicare_read(&dto).unwrap().residual,
            Amount::from_cents(37)
        );
        assert_eq!(medicare_fill(&dto).as_deref(), Some("0.00"));
    }

    #[test]
    fn past_the_line_with_nothing_above_1_45_percent_is_not_found() {
        // 225,000 Medicare wages taxed at 1.45% only: the employer did not
        // withhold, or the surtax sits on another row — no figure.
        let dto = medicare_stub("2026-11-15", "230000.00", "23000.00", "5000.00", "3262.50");
        assert_eq!(
            medicare_read(&dto).unwrap().outcome,
            AdditionalMedicareOutcome::NotFound
        );
        assert_eq!(medicare_fill(&dto), None);
        let params = Params::load(2026).ok();
        let read = ReadYear::new(2026, params.as_ref());
        assert_eq!(
            additional_medicare_warning(&dto, read).map(|(c, _)| c),
            Some("additional_medicare_not_found")
        );
    }

    #[test]
    fn a_base_the_stub_does_not_reconcile_with_fills_nothing() {
        // 148,000 derived wages, but Medicare tax is 1.45% of 150,000: the
        // pretax row is not a § 125 item, so the base is wrong.
        let dto = medicare_stub("2026-07-15", "150000.00", "15000.00", "2000.00", "2175.00");
        assert_eq!(
            medicare_read(&dto).unwrap().outcome,
            AdditionalMedicareOutcome::Unreconciled
        );
        assert_eq!(medicare_fill(&dto), None);
    }

    #[test]
    fn a_stub_from_another_year_reads_nothing() {
        let dto = medicare_stub("2025-12-31", "250000.00", "20000.00", "0.00", "4000.00");
        assert_eq!(medicare_read(&dto), None);
    }
}
