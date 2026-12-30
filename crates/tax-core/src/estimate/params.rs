//! Tax-year parameters: the public IRS numbers the engine computes with.
//!
//! The parameter files live in `params/` and are **committed** — they are
//! published IRS data, not personal data. They are embedded at build time
//! through [`crate::params`], so nothing is read from disk.
//!
//! Every value is wrapped in [`Cited`]: a `source` citation and a
//! `confidence` flag (`confirmed`, or `pending` while a figure awaits its
//! final IRS source). A `pending` value that a calculation actually *uses* becomes a
//! warning in the estimate DTO — a figure whose citation is still outstanding
//! must never move a number silently.
//!
//! The Rust structs declare only the fields v0 consumes; the JSON carries the
//! fuller cited record (e.g. the 65+/blind
//! additional standard deduction, the AMT phaseout thresholds) so the data is
//! ready — and already sourced — when those areas get modeled.

use crate::error::CliError;
use serde::Deserialize;

use super::amount::{Amount, Rate};
use super::FilingStatus;
use super::W4Status;

/// The committed parameter file for `year`, from the one registry in
/// [`crate::params`].
fn params_json(year: u16) -> Option<&'static str> {
    crate::params::raw(year)
}

/// The `sha256:<hex>` digest of the year's parameters file as this build
/// carries it: a recorded estimate names the law it was computed under, so a
/// later replay can say when the parameters changed between two records
/// (`estimate::changes`). `None` for a year the build does not carry.
pub fn digest(year: u16) -> Option<String> {
    use sha2::{Digest, Sha256};
    params_json(year).map(|text| format!("sha256:{:x}", Sha256::digest(text.as_bytes())))
}

/// Tax years this build carries parameters for ([`crate::params::YEARS`]).
pub fn supported_years() -> Vec<u16> {
    crate::params::YEARS.to_vec()
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Confidence {
    /// Transcribed from primary IRS guidance or statute.
    Confirmed,
    /// Best available figure; primary citation still outstanding.
    Pending,
}

/// A parameter with its provenance attached.
#[derive(Debug, Deserialize)]
pub struct Cited<T> {
    pub value: T,
    pub source: String,
    pub confidence: Confidence,
    #[serde(default)]
    pub note: Option<String>,
    /// For a `pending` value: the publication that will confirm (or replace)
    /// it — e.g. the next inflation-adjustment Rev. Proc. Absent on confirmed
    /// values.
    #[serde(default)]
    pub confirm_with: Option<String>,
}

impl<T> Cited<T> {
    pub fn is_pending(&self) -> bool {
        self.confidence == Confidence::Pending
    }

    /// The `pending_param:<name>` warning (code, message) when this parameter's
    /// primary citation is still outstanding — `None` when confirmed. Shared by the
    /// engine's `note_pending` and any command-level consumer of a `Cited` block,
    /// so a pending figure that moves a user-facing number is never used silently
    /// (params.rs module rule), wherever the calculation lives.
    pub fn pending_warning(&self, name: &str) -> Option<(String, String)> {
        if !self.is_pending() {
            return None;
        }
        Some((
            format!("pending_param:{name}"),
            format!(
                "`{name}` is a pending-confidence parameter (primary citation outstanding): \
                 {} — verify before relying on this figure{}{}",
                self.source,
                match &self.note {
                    Some(note) => format!(". {note}"),
                    None => String::new(),
                },
                match &self.confirm_with {
                    Some(with) => format!(". Confirmed by: {with}"),
                    None => String::new(),
                }
            ),
        ))
    }
}

/// One value per filing status. A struct rather than a map so a parameter
/// file that forgets a status fails to parse instead of failing at estimate
/// time for whoever happens to file that way.
#[derive(Debug, Deserialize)]
pub struct ByStatus<T> {
    pub mfj: T,
    pub mfs: T,
    pub single: T,
    pub hoh: T,
}

impl<T> ByStatus<T> {
    pub fn get(&self, status: FilingStatus) -> &T {
        match status {
            FilingStatus::Mfj => &self.mfj,
            FilingStatus::Mfs => &self.mfs,
            FilingStatus::Single => &self.single,
            FilingStatus::Hoh => &self.hoh,
        }
    }
}

#[derive(Debug, Deserialize)]
pub struct Bracket {
    pub rate: Rate,
    /// Top of the bracket in taxable income; `null` for the top bracket.
    pub up_to: Option<Amount>,
}

/// One bracket's slice of a taxable amount — a row of
/// [`Params::ordinary_ladder`], the auditable decomposition behind
/// [`Params::ordinary_tax`]'s piecewise sum.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BracketSlice {
    pub rate: Rate,
    /// The bracket's floor in taxable income (the previous bracket's top).
    pub from: Amount,
    /// The bracket's top; `None` for the unbounded top bracket.
    pub up_to: Option<Amount>,
    /// The slice of the taxable amount landing in this bracket.
    pub income: Amount,
    /// `rate × income` — the slice's contribution to the total.
    pub tax: Amount,
}

#[derive(Debug, Deserialize)]
pub struct CapitalGainBreakpoints {
    pub middle_rate: Rate,
    pub top_rate: Rate,
    /// § 1(h)(1)(E): the ceiling rate on unrecaptured § 1250 gain (statutory
    /// 25%, not indexed). Applied per the Schedule D Tax Worksheet: the slice
    /// is taxed at ordinary rates below the first bracket at or above this
    /// rate, and at this rate above it (the engine's `tax`).
    pub unrecaptured_1250_rate: Rate,
    pub bands: ByStatus<CapitalGainBand>,
}

#[derive(Debug, Deserialize)]
pub struct CapitalGainBand {
    pub zero_rate_top: Amount,
    pub fifteen_rate_top: Amount,
}

#[derive(Debug, Deserialize)]
pub struct ChildTaxCredit {
    pub amount_per_child: Amount,
    /// § 24(h)(5) as indexed: the most of each qualifying child's credit that
    /// can be refunded as the Additional Child Tax Credit (Schedule 8812
    /// line 16b is this × the children).
    pub refundable_portion: Amount,
    pub phaseout_threshold: ByStatus<Amount>,
    pub phaseout_reduction_per_step: Amount,
    pub phaseout_step: Amount,
    /// § 24(d)(1)(B)(i) with § 24(h)(6): earned income above this counts
    /// toward the refundable credit (Schedule 8812 line 19). Not indexed.
    pub earned_income_threshold: Amount,
    /// § 24(d)(1)(B)(i): the share of earned income over the threshold that
    /// can be refunded (Schedule 8812 line 20).
    pub earned_income_rate: Rate,
    /// § 24(d)(1)(B)(ii): with at least this many qualifying children the
    /// refundable limit is the greater of the earned-income figure and social
    /// security taxes less the earned income credit (Schedule 8812 Part II-B).
    pub social_security_alternative_min_children: u32,
}

/// The child and dependent care credit (§ 21 as amended by OBBBA § 70405,
/// Form 2441): the dollar limits on qualifying expenses and the two-tier
/// applicable-percentage schedule. Statutory, not indexed.
#[derive(Debug, Deserialize)]
pub struct DependentCareCredit {
    /// § 21(c)(1): the expense limit with one qualifying person.
    pub expense_limit_one: Amount,
    /// § 21(c)(2): with two or more.
    pub expense_limit_two_or_more: Amount,
    /// § 21(a)(2): the percentage before any reduction (50%).
    pub top_rate: Rate,
    /// § 21(a)(2)(A): the first reduction stops here (35%).
    pub middle_rate: Rate,
    /// § 21(a)(2)(B): the second reduction stops here (20%).
    pub floor_rate: Rate,
    /// One percentage point.
    pub rate_step: Rate,
    /// § 21(a)(2)(A): AGI over this starts the first reduction.
    pub first_phasedown_start: Amount,
    /// Each step of AGI (or fraction) over the start costs `rate_step`.
    pub first_phasedown_step: Amount,
    /// § 21(a)(2)(B): AGI over this starts the second reduction.
    pub second_phasedown_start: ByStatus<Amount>,
    pub second_phasedown_step: ByStatus<Amount>,
}

/// The education credits (§ 25A, Form 8863). Statutory, not indexed since
/// P.L. 116-260 repealed § 25A(h).
#[derive(Debug, Deserialize)]
pub struct EducationCredits {
    /// § 25A(b)(1)(A): expenses credited at 100%, per student.
    pub aotc_full_rate_expenses: Amount,
    /// § 25A(b)(1)(B): the next expenses, credited at `aotc_partial_rate`.
    pub aotc_partial_rate_expenses: Amount,
    pub aotc_partial_rate: Rate,
    /// § 25A(i): the refundable share of the American Opportunity credit.
    pub aotc_refundable_rate: Rate,
    /// § 25A(c)(1): the Lifetime Learning rate and its per-return expense cap.
    pub llc_rate: Rate,
    pub llc_expense_limit: Amount,
    /// § 25A(d): modified AGI over which both credits phase out ratably.
    pub phaseout: ByStatus<PhaseoutBand>,
}

#[derive(Debug, Deserialize)]
pub struct Salt {
    pub cap: ByStatus<Amount>,
    pub phasedown_threshold: ByStatus<Amount>,
    pub phasedown_rate: Rate,
    pub floor: ByStatus<Amount>,
}

#[derive(Debug, Deserialize)]
pub struct AdditionalMedicare {
    pub rate: Rate,
    pub threshold: ByStatus<Amount>,
    pub employer_withholding_threshold: Amount,
}

#[derive(Debug, Deserialize)]
pub struct Niit {
    pub rate: Rate,
    pub threshold: ByStatus<Amount>,
}

/// § 904(j): the foreign tax credit taken without Form 1116.
#[derive(Debug, Deserialize)]
pub struct ForeignTaxCredit {
    /// § 904(j)(2)(B): the most creditable foreign tax the election takes.
    pub de_minimis: ByStatus<Amount>,
}

#[derive(Debug, Deserialize)]
pub struct SafeHarbor {
    pub current_year_pct: Rate,
    pub prior_year_pct: Rate,
    pub prior_year_high_income_pct: Rate,
    pub high_income_agi_threshold: ByStatus<Amount>,
    pub de_minimis: Amount,
    pub installment_pct: Rate,
}

/// Form 2210 Schedule AI: the four annualization periods, their factors and
/// the applicable percentages (§ 6654(d)(2)(B)(i), (C)(ii)). One entry per
/// installment, in due-date order.
#[derive(Debug, Deserialize)]
pub struct AnnualizedInstallment {
    /// Months in each period, all starting January 1 (3, 5, 8, 12).
    pub period_months: [u8; 4],
    /// 12 ÷ the period's months (Schedule AI lines 2 and 5).
    pub factors: [Rate; 4],
    /// Share of the annualized tax due by each installment (Schedule AI
    /// line 18).
    pub applicable_pct: [Rate; 4],
}

impl AnnualizedInstallment {
    /// The last day of each period in `year` — the ONE calendar both the
    /// pull (which dates income against it) and the engine (which
    /// annualizes over it) read.
    pub fn period_ends(&self, year: u16) -> [crate::dates::Civil; 4] {
        self.period_months.map(|m| {
            let day = crate::core::time::days_in_month(year, m);
            (i64::from(year), u32::from(m), u32::from(day))
        })
    }
}

/// One quarterly § 6621(a)(2) underpayment rate, in force from `from` until
/// the next entry.
#[derive(Debug, Clone, Deserialize)]
pub struct RateFrom {
    pub from: String,
    pub rate: Rate,
}

/// What the § 6654 penalty is priced with: the quarterly underpayment rates
/// and the date the Form 2210 penalty worksheet stops counting days.
#[derive(Debug, Deserialize)]
pub struct UnderpaymentPenalty {
    /// April 15 of the following year (Form 2210 instructions): an
    /// underpayment still open then accrues no further § 6654 penalty.
    pub penalty_through: String,
    /// Announced rates.
    pub rates: Vec<RateFrom>,
    /// Quarters not announced yet, carried forward — their own citation, so
    /// only a penalty that actually reaches them warns.
    pub projected_rates: Cited<Vec<RateFrom>>,
}

#[derive(Debug, Deserialize)]
pub struct Amt {
    /// § 55(d)(1) exemption amounts.
    pub exemption: ByStatus<Amount>,
    /// § 55(d)(2) as amended by OBBBA: where the exemption starts phasing out.
    pub phaseout_threshold: ByStatus<Amount>,
    /// The OBBBA phaseout rate — 50¢ of exemption lost per dollar of AMTI over
    /// the threshold (Rev. Proc. 2025-32's complete-phaseout figures confirm:
    /// $1,000,000 + $140,200/0.5 = $1,280,400).
    pub phaseout_rate: Rate,
    /// § 55(b)(1): 26% up to the excess-taxable-income breakpoint, 28% above.
    pub low_rate: Rate,
    pub high_rate: Rate,
    pub rate_breakpoint: ByStatus<Amount>,
}

/// The above-the-line student-loan interest deduction (§ 221): capped, then
/// linearly phased out over a MAGI band. Married-filing-separately is barred
/// (handled in the engine, not the params).
#[derive(Debug, Deserialize)]
pub struct StudentLoanInterest {
    pub max_deduction: Amount,
    /// MAGI at which the deduction begins to phase out (full below this).
    pub phaseout_start: ByStatus<Amount>,
    /// MAGI at which it is fully phased out (zero at or above this).
    pub phaseout_end: ByStatus<Amount>,
}

/// The § 469(i) special allowance for active-participation rental real estate: up
/// to $25,000 of an otherwise-passive rental loss may offset nonpassive income,
/// reduced by `phaseout_rate` (50%) of MAGI over `phaseout_start` — so it is gone
/// at start + allowance/rate ($150,000 for MFJ). Statutory and NOT inflation-
/// indexed. MFS-living-apart uses the halved figures; MFS-living-together gets $0,
/// a fact the scenario cannot express — so a MFS rental loss raises the
/// `mfs_passive_allowance` warning in the engine.
#[derive(Debug, Deserialize)]
pub struct PassiveLoss {
    pub special_allowance: ByStatus<Amount>,
    /// MAGI at which the allowance begins to phase out (full below this).
    pub phaseout_start: ByStatus<Amount>,
    /// Fraction of MAGI-over-start by which the allowance is reduced (0.5).
    pub phaseout_rate: Rate,
}

#[derive(Debug, Deserialize)]
pub struct Params {
    pub schema: String,
    pub tax_year: u16,
    pub ordinary_brackets: Cited<ByStatus<Vec<Bracket>>>,
    pub standard_deduction: Cited<ByStatus<Amount>>,
    pub capital_gain_breakpoints: Cited<CapitalGainBreakpoints>,
    pub child_tax_credit: Cited<ChildTaxCredit>,
    /// § 21 — Form 2441's dollar limits and applicable percentage.
    pub dependent_care_credit: Cited<DependentCareCredit>,
    /// § 129(a)(2)(A): the dependent care benefits exclusion limit.
    pub dependent_care_exclusion: Cited<ByStatus<Amount>>,
    /// § 25A — Form 8863's American Opportunity and Lifetime Learning credits.
    pub education_credits: Cited<EducationCredits>,
    pub medical_agi_floor: Cited<Rate>,
    pub charitable_agi_floor: Cited<Rate>,
    pub salt: Cited<Salt>,
    pub capital_loss_deduction_cap: Cited<ByStatus<Amount>>,
    pub passive_loss: Cited<PassiveLoss>,
    pub additional_medicare_tax: Cited<AdditionalMedicare>,
    pub niit: Cited<Niit>,
    /// § 904(j): the foreign tax credit's Form 1116 exemption.
    pub foreign_tax_credit: Cited<ForeignTaxCredit>,
    pub safe_harbor: Cited<SafeHarbor>,
    pub estimated_tax_due_dates: Cited<Vec<String>>,
    /// Form 2210 Schedule AI periods, factors and percentages.
    pub annualized_installment: Cited<AnnualizedInstallment>,
    /// The § 6654(a) penalty's rates and end date.
    pub underpayment_penalty: Cited<UnderpaymentPenalty>,
    pub amt: Cited<Amt>,
    pub student_loan_interest: Cited<StudentLoanInterest>,
    /// § 402(g) 401(k) elective-deferral limit (under-50; the age-50 catch-up is
    /// not modeled). Separately cited from the HSA limits because its 2026 figure
    /// is pending a second source while the HSA figures are confirmed — one
    /// `confidence` per block, so the pending flag doesn't over-warn the HSA values.
    pub elective_deferral_401k: Cited<Amount>,
    /// § 223 HSA limits by HDHP coverage tier (self-only vs family) plus the
    /// statutory age-55 catch-up. Bounds the Form 8889 deduction for
    /// contributions made outside payroll, and the contribution-headroom nudge.
    pub hsa_limits: Cited<HsaLimits>,
    /// § 219 traditional IRA limits, the § 219(g) active-participant deduction
    /// phaseouts and the § 408A(c)(3) Roth contribution phaseouts.
    pub ira: Cited<IraParams>,
    /// Massachusetts part-year layer (Form 1-NR/PY) — see `estimate::state_ma`.
    /// The rates and exemptions are long-standing (confirmed); the annually
    /// inflation-indexed surtax threshold carries its own nested citation so its
    /// pending 2026 figure doesn't over-warn the settled rates.
    pub ma: Cited<MaParams>,
    /// Pub. 15-T employer federal income tax withholding (Worksheet 1A and
    /// the annual percentage-method schedules) — what `tax paycheck` and the
    /// withholding checkup's W-4 lever compute a check's federal line with.
    pub payroll_withholding: Cited<PayrollWithholding>,
    /// Employee FICA: the social security and Medicare rates, and the
    /// indexed social security wage base under its own citation.
    pub fica: Cited<Fica>,
    /// § 179: the expensing limit and its phase-out threshold for the year.
    pub section_179: Cited<Section179>,
    /// § 199A: the qualified business income deduction's rate, threshold,
    /// phase-in range and minimum.
    pub qbi: Cited<Qbi>,
    /// § 2503(b): the gift tax annual exclusion — what `tax gifts` and the
    /// `tax next` gift rungs measure each donor-donee-year total against.
    pub gift_tax: Cited<GiftTax>,
}

/// The gift tax figures the gift ledger reads (`crate::gifts`).
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct GiftTax {
    /// The first this-many dollars of present-interest gifts from one donor
    /// to one donee in the calendar year are not taxable gifts (§ 2503(b),
    /// indexed by § 2503(b)(2)); past it the donor files Form 709 (§ 6019).
    pub annual_exclusion: Amount,
}

/// One value per Form W-4 Step 1(c) status. The W-4 has three boxes, not the
/// return's four: married filing separately checks the single box.
#[derive(Debug, Clone, Deserialize)]
pub struct ByW4<T> {
    pub mfj: T,
    pub single: T,
    pub hoh: T,
}

impl<T> ByW4<T> {
    pub fn get(&self, status: W4Status) -> &T {
        match status {
            W4Status::Mfj => &self.mfj,
            W4Status::Single => &self.single,
            W4Status::Hoh => &self.hoh,
        }
    }
}

/// One row of a Pub. 15-T annual percentage-method schedule: an adjusted
/// annual wage of at least `at_least` withholds `base` plus `rate` of the
/// excess over `at_least` (columns A, C and D).
#[derive(Debug, Clone, Deserialize)]
pub struct WithholdingRow {
    pub at_least: Amount,
    pub base: Amount,
    pub rate: Rate,
}

#[derive(Debug, Deserialize)]
pub struct PayrollWithholding {
    /// Worksheet 1A line 1g: subtracted from annual wages when the W-4's
    /// Step 2 box is NOT checked.
    pub step2_adjustment: ByW4<Amount>,
    /// Worksheet 1A line 1k: per allowance on a 2019-or-earlier W-4.
    pub legacy_allowance: Amount,
    /// STANDARD Withholding Rate Schedules (Step 2 box not checked, or a
    /// 2019-or-earlier W-4), transcribed. Absent for a year Pub. 15-T has
    /// not published: `estimate::pub15t::Schedules` constructs them.
    #[serde(default)]
    pub standard: Option<ByW4<Vec<WithholdingRow>>>,
    /// Form W-4, Step 2, Checkbox, Withholding Rate Schedules, transcribed.
    #[serde(default)]
    pub checkbox: Option<ByW4<Vec<WithholdingRow>>>,
}

/// § 179(b): the indexed expensing figures (a joint return is one taxpayer;
/// the engine halves both for married filing separately, § 179(b)(4)).
#[derive(Debug, Deserialize)]
pub struct Section179 {
    pub limit: Amount,
    pub phaseout_threshold: Amount,
    /// § 179(b)(5)(A): the cap on a heavy SUV's § 179 cost. Vehicles are
    /// not modeled; carried so the table is complete.
    pub suv_limit: Amount,
}

/// § 199A, per filing status where it varies.
#[derive(Debug, Deserialize)]
pub struct Qbi {
    /// § 199A(a), (b)(2)(A): 20%.
    pub rate: Rate,
    /// § 199A(e)(2): taxable income (before the deduction) above which the
    /// wage and property limit and the service-business exclusion phase in.
    pub threshold: ByStatus<Amount>,
    /// § 199A(b)(3)(B), (d)(3)(A): the width of the phase-in.
    pub phase_in_range: ByStatus<Amount>,
    /// § 199A(i): the minimum deduction, and the qualified business income
    /// from active businesses it needs.
    pub minimum_deduction: Amount,
    pub minimum_qbi: Amount,
}

#[derive(Debug, Deserialize)]
pub struct Fica {
    pub social_security_rate: Rate,
    pub medicare_rate: Rate,
    /// Indexed to the national average wage index — hence its own citation.
    pub social_security_wage_base: Cited<Amount>,
}

#[derive(Debug, Deserialize)]
pub struct HsaLimits {
    pub self_only: Amount,
    pub family: Amount,
    /// § 223(b)(3): added to the limit of an account holder aged 55 or older
    /// by the end of the year. Statutory, not indexed.
    pub catch_up_55: Amount,
}

/// A modified-AGI band over which a limit phases out: full at or below
/// `start`, zero at or above `end`.
#[derive(Debug, Clone, Copy, Deserialize)]
pub struct PhaseoutBand {
    pub start: Amount,
    pub end: Amount,
}

/// Traditional and Roth IRA parameters (§ 219, § 408A).
#[derive(Debug, Deserialize)]
pub struct IraParams {
    /// § 219(b)(5)(A): the deductible amount, per individual.
    pub contribution_limit: Amount,
    /// § 219(b)(5)(B): added for an individual aged 50 or older by year end.
    pub catch_up_50: Amount,
    /// § 219(g)(3)(B): the deduction phaseout for an individual who is an
    /// active participant in a workplace plan. The MFS row also applies to a
    /// married-filing-separately individual whose SPOUSE is covered.
    pub active_participant_phaseout: ByStatus<PhaseoutBand>,
    /// § 219(g)(7): a joint filer who is not an active participant but whose
    /// spouse is.
    pub spouse_covered_phaseout: PhaseoutBand,
    /// § 408A(c)(3): the direct Roth contribution phaseout.
    pub roth_phaseout: ByStatus<PhaseoutBand>,
    /// § 219(g)(2)(B): a reduced limit is never below this unless it is zero.
    pub minimum_reduced_limit: Amount,
    /// § 219(g)(2)(C): the reduction rounds down to a multiple of this.
    pub reduction_rounding: Amount,
}

/// Massachusetts parameters for the part-year layer.
#[derive(Debug, Deserialize)]
pub struct MaParams {
    /// The 5% rate: Part B (wages, business, rental) and Part A
    /// interest/dividends, plus long-term capital gains.
    pub flat_rate: Rate,
    /// Part A **short-term** capital gains rate (8.5% since the 2023 reform).
    pub short_term_rate: Rate,
    /// The 4% "Fair Share" surtax rate on taxable income over the threshold.
    pub surtax_rate: Rate,
    /// Surtax threshold — inflation-indexed annually, hence its own citation.
    pub surtax_threshold: Cited<Amount>,
    /// Personal exemption by filing status; prorated by residency days.
    pub personal_exemption: ByStatus<Amount>,
    /// Per-dependent exemption; prorated with the personal exemption.
    pub dependent_exemption: Amount,
    /// The most net capital loss, short- and long-term together, that may
    /// reduce Part A interest and dividends in a year (M.G.L. c. 62
    /// § 2(c)(4), $2,000 since tax year 2002; not indexed, and not prorated
    /// for a part-year resident).
    pub capital_loss_offset_limit: Amount,
}

pub const PARAMS_SCHEMA: &str = "tax-params/v1";

impl Params {
    pub fn load(year: u16) -> Result<Params, CliError> {
        let raw = params_json(year).ok_or_else(|| {
            CliError::NotFound(format!(
                "no tax parameters for year {year} — this build carries {} \
                 (add params/ty{year}.json and register it in crates/tax-core/src/params.rs)",
                supported_years()
                    .iter()
                    .map(u16::to_string)
                    .collect::<Vec<_>>()
                    .join(", ")
            ))
        })?;
        let params: Params = serde_json::from_str(raw)
            .map_err(|e| CliError::Other(format!("params/ty{year}.json is corrupt: {e}")))?;
        if params.schema != PARAMS_SCHEMA {
            return Err(CliError::Other(format!(
                "params/ty{year}.json declares schema `{}`, expected `{PARAMS_SCHEMA}`",
                params.schema
            )));
        }
        if params.tax_year != year {
            return Err(CliError::Other(format!(
                "params/ty{year}.json declares tax_year {}, expected {year}",
                params.tax_year
            )));
        }
        Ok(params)
    }

    /// The bracket-by-bracket decomposition of the tax on `taxable` — one
    /// slice per bracket the income reaches (empty brackets are not emitted),
    /// each carrying its range, the income landing in it, and the tax on that
    /// slice. [`Params::ordinary_tax`] is exactly the sum of these rows, so
    /// the ladder is the auditable form of the same piecewise arithmetic.
    pub fn ordinary_ladder(&self, status: FilingStatus, taxable: Amount) -> Vec<BracketSlice> {
        let mut slices = Vec::new();
        let mut floor = Amount::ZERO;
        for bracket in self.ordinary_brackets.value.get(status) {
            if taxable <= floor {
                break;
            }
            let top = bracket.up_to.unwrap_or(taxable).min(taxable);
            let income = top - floor;
            slices.push(BracketSlice {
                rate: bracket.rate,
                from: floor,
                up_to: bracket.up_to,
                income,
                tax: bracket.rate.apply(income),
            });
            floor = top;
        }
        slices
    }

    /// Tax on ordinary income from the bracket table — the piecewise sum, not
    /// a table lookup, so the result is auditable against the Rev. Proc.
    /// tables line by line (see [`Params::ordinary_ladder`] for the rows).
    pub fn ordinary_tax(&self, status: FilingStatus, taxable: Amount) -> Amount {
        self.ordinary_ladder(status, taxable)
            .iter()
            .map(|s| s.tax)
            .sum()
    }

    /// Names of the blocks whose confidence is `pending`, in file order — the
    /// figures a whole-year run (e.g. the close-next-year comparison) leans on
    /// without a primary citation yet.
    pub fn pending_blocks(&self) -> Vec<&'static str> {
        [
            ("ordinary_brackets", self.ordinary_brackets.is_pending()),
            ("standard_deduction", self.standard_deduction.is_pending()),
            (
                "capital_gain_breakpoints",
                self.capital_gain_breakpoints.is_pending(),
            ),
            ("child_tax_credit", self.child_tax_credit.is_pending()),
            (
                "dependent_care_credit",
                self.dependent_care_credit.is_pending(),
            ),
            (
                "dependent_care_exclusion",
                self.dependent_care_exclusion.is_pending(),
            ),
            ("education_credits", self.education_credits.is_pending()),
            ("medical_agi_floor", self.medical_agi_floor.is_pending()),
            (
                "charitable_agi_floor",
                self.charitable_agi_floor.is_pending(),
            ),
            ("salt", self.salt.is_pending()),
            (
                "capital_loss_deduction_cap",
                self.capital_loss_deduction_cap.is_pending(),
            ),
            ("passive_loss", self.passive_loss.is_pending()),
            (
                "additional_medicare_tax",
                self.additional_medicare_tax.is_pending(),
            ),
            ("niit", self.niit.is_pending()),
            ("foreign_tax_credit", self.foreign_tax_credit.is_pending()),
            ("safe_harbor", self.safe_harbor.is_pending()),
            (
                "estimated_tax_due_dates",
                self.estimated_tax_due_dates.is_pending(),
            ),
            (
                "annualized_installment",
                self.annualized_installment.is_pending(),
            ),
            (
                "underpayment_penalty",
                self.underpayment_penalty.is_pending(),
            ),
            (
                "underpayment_penalty.projected_rates",
                self.underpayment_penalty.value.projected_rates.is_pending(),
            ),
            ("amt", self.amt.is_pending()),
            (
                "student_loan_interest",
                self.student_loan_interest.is_pending(),
            ),
            (
                "elective_deferral_401k",
                self.elective_deferral_401k.is_pending(),
            ),
            ("hsa_limits", self.hsa_limits.is_pending()),
            ("ira", self.ira.is_pending()),
            ("ma", self.ma.is_pending()),
            (
                "ma.surtax_threshold",
                self.ma.value.surtax_threshold.is_pending(),
            ),
            ("payroll_withholding", self.payroll_withholding.is_pending()),
            ("fica", self.fica.is_pending()),
            (
                "fica.social_security_wage_base",
                self.fica.value.social_security_wage_base.is_pending(),
            ),
            ("section_179", self.section_179.is_pending()),
            ("qbi", self.qbi.is_pending()),
            ("gift_tax", self.gift_tax.is_pending()),
        ]
        .into_iter()
        .filter_map(|(name, pending)| pending.then_some(name))
        .collect()
    }

    /// The top ordinary rate in the table for a status.
    pub fn top_rate(&self, status: FilingStatus) -> Rate {
        self.ordinary_brackets
            .value
            .get(status)
            .last()
            .map(|b| b.rate)
            .unwrap_or(Rate::from_millionths(0))
    }

    /// The marginal ordinary rate at a taxable income — used to decide
    /// whether the OBBBA 35%-benefit cap on itemized deductions could bite.
    pub fn marginal_rate(&self, status: FilingStatus, taxable: Amount) -> Rate {
        let brackets = self.ordinary_brackets.value.get(status);
        for bracket in brackets {
            match bracket.up_to {
                Some(top) if taxable <= top => return bracket.rate,
                Some(_) => continue,
                None => return bracket.rate,
            }
        }
        brackets
            .last()
            .map(|b| b.rate)
            .unwrap_or(Rate::from_millionths(0))
    }

    /// The rate of the bracket above the one [`Params::marginal_rate`] puts
    /// `taxable` in — the rate the next ordinary dollar reaches once the
    /// current bracket fills. `None` in the unbounded top bracket. A taxable
    /// amount exactly at a bracket's top is still in that bracket, so its next
    /// rate is the one above it (the same boundary rule as the ladder).
    pub fn next_ordinary_rate(&self, status: FilingStatus, taxable: Amount) -> Option<Rate> {
        let brackets = self.ordinary_brackets.value.get(status);
        let current = brackets
            .iter()
            .position(|b| b.up_to.is_none_or(|top| taxable <= top))?;
        brackets.get(current + 1).map(|b| b.rate)
    }
}

#[cfg(test)]
impl Params {
    /// A carried year with `blocks` marked pending, as the year read before
    /// their publications: once every carried year's indexed blocks are
    /// confirmed, this keeps the `pending_param:*` paths under test. A
    /// citation nested in another block's value is named with a dot
    /// (`fica.social_security_wage_base`).
    pub(crate) fn load_with_pending(year: u16, blocks: &[&str]) -> Params {
        let mut raw: serde_json::Value =
            serde_json::from_str(params_json(year).expect("a carried year")).unwrap();
        for name in blocks {
            let block = raw
                .pointer_mut(&format!("/{}", name.replace('.', "/value/")))
                .unwrap_or_else(|| panic!("TY{year} has no block `{name}`"));
            block["confidence"] = "pending".into();
            block["confirm_with"] = "the publication a test stands in for".into();
        }
        serde_json::from_value(raw).unwrap()
    }
}

/// The top-level keys of a params file that are file metadata, not cited
/// blocks.
const META_KEYS: &[&str] = &["schema", "tax_year", "note", "filing_statuses"];

/// One cited block of a params file, read generically from the JSON — so the
/// table shows every recorded figure, including the ones the engine does not
/// consume yet (the 65+/blind deduction).
#[derive(Debug, Clone, PartialEq)]
pub struct CatalogBlock {
    /// Dotted name: `standard_deduction`, or `ma.surtax_threshold` for a
    /// citation nested inside another block's value.
    pub name: String,
    pub source: String,
    pub confidence: Confidence,
    pub note: Option<String>,
    pub confirm_with: Option<String>,
    /// Every leaf value under the block, as (path, value) — the path is the
    /// block name plus the JSON path (`ordinary_brackets.mfj[0].up_to`). A
    /// `null` leaf stays `null` (an unbounded bracket top).
    pub values: Vec<(String, serde_json::Value)>,
}

/// A year's params as a flat list of cited blocks, in file order.
#[derive(Debug, Clone)]
pub struct Catalog {
    pub tax_year: u16,
    pub note: Option<String>,
    pub blocks: Vec<CatalogBlock>,
}

impl Catalog {
    /// The catalog for a year the build carries. Loads through
    /// [`Params::load`] first, so a year that cannot compute cannot be listed
    /// either (same exit codes: 4 for a year the build lacks).
    pub fn load(year: u16) -> Result<Catalog, CliError> {
        Params::load(year)?;
        let raw = params_json(year).expect("Params::load found the year");
        let root: serde_json::Value = serde_json::from_str(raw)
            .map_err(|e| CliError::Other(format!("params/ty{year}.json is corrupt: {e}")))?;
        let obj = root
            .as_object()
            .ok_or_else(|| CliError::Other(format!("params/ty{year}.json is not a JSON object")))?;
        let mut blocks = Vec::new();
        for (key, value) in obj {
            if META_KEYS.contains(&key.as_str()) {
                continue;
            }
            collect_block(key, value, &mut blocks)
                .map_err(|e| CliError::Other(format!("params/ty{year}.json block `{key}`: {e}")))?;
        }
        Ok(Catalog {
            tax_year: year,
            note: obj.get("note").and_then(|n| n.as_str()).map(str::to_string),
            blocks,
        })
    }

    /// Names of the pending blocks, in file order.
    pub fn pending(&self) -> Vec<&str> {
        self.blocks
            .iter()
            .filter(|b| b.confidence == Confidence::Pending)
            .map(|b| b.name.as_str())
            .collect()
    }

    fn leaves(&self) -> Vec<(&str, &CatalogBlock, &serde_json::Value)> {
        self.blocks
            .iter()
            .flat_map(|b| b.values.iter().map(move |(p, v)| (p.as_str(), b, v)))
            .collect()
    }
}

fn is_cited(value: &serde_json::Value) -> bool {
    value.get("value").is_some()
        && value.get("source").is_some()
        && value.get("confidence").is_some()
}

/// Read one cited block (and any cited blocks nested in its value) into
/// `out`. The parent is pushed before its nested citations.
fn collect_block(
    name: &str,
    cited: &serde_json::Value,
    out: &mut Vec<CatalogBlock>,
) -> Result<(), String> {
    if !is_cited(cited) {
        return Err("expected an object with `value`, `source` and `confidence`".into());
    }
    let text = |k: &str| cited.get(k).and_then(|v| v.as_str()).map(str::to_string);
    let confidence: Confidence = serde_json::from_value(cited["confidence"].clone())
        .map_err(|e| format!("confidence: {e}"))?;
    let at = out.len();
    out.push(CatalogBlock {
        name: name.to_string(),
        source: text("source").unwrap_or_default(),
        confidence,
        note: text("note"),
        confirm_with: text("confirm_with"),
        values: Vec::new(),
    });
    let mut values = Vec::new();
    let mut nested = Vec::new();
    walk(name, &cited["value"], &mut values, &mut nested);
    out[at].values = values;
    for (path, inner) in nested {
        collect_block(&path, inner, out)?;
    }
    Ok(())
}

fn walk<'a>(
    path: &str,
    value: &'a serde_json::Value,
    leaves: &mut Vec<(String, serde_json::Value)>,
    nested: &mut Vec<(String, &'a serde_json::Value)>,
) {
    match value {
        serde_json::Value::Object(_) if is_cited(value) => {
            nested.push((path.to_string(), value));
        }
        serde_json::Value::Object(map) => {
            for (k, v) in map {
                walk(&format!("{path}.{k}"), v, leaves, nested);
            }
        }
        serde_json::Value::Array(items) => {
            for (i, v) in items.iter().enumerate() {
                walk(&format!("{path}[{i}]"), v, leaves, nested);
            }
        }
        leaf => leaves.push((path.to_string(), leaf.clone())),
    }
}

/// How one parameter path differs between two years.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DiffKind {
    Changed,
    Unchanged,
    /// Present only in the later year.
    Added,
    /// Present only in the earlier year.
    Removed,
}

impl DiffKind {
    pub fn as_str(self) -> &'static str {
        match self {
            DiffKind::Changed => "changed",
            DiffKind::Unchanged => "unchanged",
            DiffKind::Added => "added",
            DiffKind::Removed => "removed",
        }
    }
}

/// One leaf of a two-year comparison.
#[derive(Debug, Clone, PartialEq)]
pub struct DiffRow {
    pub path: String,
    pub block: String,
    pub kind: DiffKind,
    pub from: Option<serde_json::Value>,
    pub to: Option<serde_json::Value>,
    /// `to − from` for whole-dollar figures; `None` for rates, dates, and
    /// anything absent on one side.
    pub delta: Option<Amount>,
    /// `delta ÷ from` when `delta` is known and `from` is positive.
    pub pct: Option<Rate>,
    pub from_confidence: Option<Confidence>,
    pub to_confidence: Option<Confidence>,
}

/// A whole-dollar figure (`"24800"`) — the shape every indexed amount takes.
/// Rates (`"0.10"`) and dates carry a `.` or `-` and are compared as text.
fn whole_dollars(value: &serde_json::Value) -> Option<Amount> {
    let s = value.as_str()?;
    if s.is_empty() || !s.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    Amount::parse(s).ok()
}

/// Compare two years leaf by leaf: every path of `from` in its order, then
/// the paths only `to` has. The caller picks the direction.
pub fn diff(from: &Catalog, to: &Catalog) -> Vec<DiffRow> {
    let to_leaves = to.leaves();
    let find_to = |path: &str| to_leaves.iter().find(|(p, _, _)| *p == path);
    let mut rows = Vec::new();
    for (path, block, fv) in from.leaves() {
        let row = match find_to(path) {
            Some((_, tb, tv)) => {
                let delta = whole_dollars(fv).zip(whole_dollars(tv)).map(|(a, b)| b - a);
                let pct = delta.and_then(|d| Rate::ratio(d, whole_dollars(fv)?));
                DiffRow {
                    path: path.to_string(),
                    block: block.name.clone(),
                    kind: if fv == *tv {
                        DiffKind::Unchanged
                    } else {
                        DiffKind::Changed
                    },
                    from: Some(fv.clone()),
                    to: Some((*tv).clone()),
                    delta,
                    pct,
                    from_confidence: Some(block.confidence),
                    to_confidence: Some(tb.confidence),
                }
            }
            None => DiffRow {
                path: path.to_string(),
                block: block.name.clone(),
                kind: DiffKind::Removed,
                from: Some(fv.clone()),
                to: None,
                delta: None,
                pct: None,
                from_confidence: Some(block.confidence),
                to_confidence: None,
            },
        };
        rows.push(row);
    }
    let from_leaves = from.leaves();
    for (path, block, tv) in to_leaves.iter() {
        if from_leaves.iter().any(|(p, _, _)| p == path) {
            continue;
        }
        rows.push(DiffRow {
            path: path.to_string(),
            block: block.name.clone(),
            kind: DiffKind::Added,
            from: None,
            to: Some((*tv).clone()),
            delta: None,
            pct: None,
            from_confidence: None,
            to_confidence: Some(block.confidence),
        });
    }
    rows
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Every advertised year must actually load — the guarantee behind
    /// deriving `supported_years()` and the loader from one table, so a future
    /// year cannot be half-registered.
    #[test]
    fn every_supported_year_loads() {
        let years = supported_years();
        assert!(!years.is_empty());
        for year in years {
            let p = Params::load(year)
                .unwrap_or_else(|e| panic!("supported year {year} must load: {e}"));
            assert_eq!(p.tax_year, year);
        }
    }

    #[test]
    fn the_committed_params_file_parses() {
        let p = Params::load(2026).expect("params/ty2026.json parses");
        assert_eq!(p.tax_year, 2026);
        assert_eq!(p.standard_deduction.value.mfj, Amount::from_dollars(32_200));
        assert_eq!(p.ordinary_brackets.value.mfj.len(), 7);
        assert!(p
            .ordinary_brackets
            .value
            .mfj
            .last()
            .unwrap()
            .up_to
            .is_none());
        assert_eq!(p.estimated_tax_due_dates.value.len(), 4);
        // The MA surtax threshold is the one TY2026 figure still on a proxy;
        // SALT and the student-loan bands are transcribed from primary text.
        assert!(p.ma.value.surtax_threshold.is_pending());
        assert!(!p.salt.is_pending());
        assert!(!p.student_loan_interest.is_pending());
        assert!(!p.standard_deduction.is_pending());
    }

    /// TY2027's indexed blocks are transcribed from Rev. Proc. 2026-35 and
    /// Notice 2026-66. What stays pending waits on a publication neither
    /// covers: the quarterly underpayment rates, the Massachusetts DOR,
    /// Pub. 15-T (2027) and SSA's wage base. A block moving between the lists
    /// is a deliberate edit.
    #[test]
    fn ty2027_pending_blocks_wait_on_publications_not_yet_transcribed() {
        let catalog = Catalog::load(2027).unwrap();
        let confidence = |name: &str| {
            catalog
                .blocks
                .iter()
                .find(|b| b.name == name)
                .unwrap_or_else(|| panic!("block {name}"))
                .confidence
        };
        for name in [
            "underpayment_penalty",
            "underpayment_penalty.projected_rates",
            "ma.surtax_threshold",
            "payroll_withholding",
            "fica.social_security_wage_base",
            "section_179",
            "qbi",
        ] {
            assert_eq!(confidence(name), Confidence::Pending, "{name}");
        }
        for name in [
            "ordinary_brackets",
            "standard_deduction",
            "additional_standard_deduction",
            "capital_gain_breakpoints",
            "child_tax_credit",
            "amt",
            "student_loan_interest",
            "elective_deferral_401k",
            "ira",
            "medical_agi_floor",
            "charitable_agi_floor",
            "salt",
            "capital_loss_deduction_cap",
            "passive_loss",
            "additional_medicare_tax",
            "niit",
            "safe_harbor",
            "estimated_tax_due_dates",
            "annualized_installment",
            "hsa_limits",
            "ma",
            "fica",
            "dependent_care_credit",
            "dependent_care_exclusion",
            "education_credits",
            "foreign_tax_credit",
        ] {
            assert_eq!(confidence(name), Confidence::Confirmed, "{name}");
        }
        assert_eq!(catalog.blocks.len(), 34);
        assert_eq!(catalog.pending().len(), 7);
    }

    /// A pending figure must say what will confirm it, in every year, and a
    /// confirmed one no longer names a publication still to come.
    #[test]
    fn every_pending_block_names_what_confirms_it() {
        for year in supported_years() {
            for block in Catalog::load(year).unwrap().blocks {
                match block.confidence {
                    Confidence::Pending => assert!(
                        block.confirm_with.as_deref().is_some_and(|w| !w.is_empty()),
                        "TY{year} `{}` is pending without `confirm_with`",
                        block.name
                    ),
                    Confidence::Confirmed => assert!(
                        block.confirm_with.is_none(),
                        "TY{year} `{}` is confirmed but keeps `confirm_with`",
                        block.name
                    ),
                }
            }
        }
    }

    /// Statutory, non-indexed blocks carry over from TY2026 unchanged.
    #[test]
    fn statutory_blocks_carry_over_to_2027_unchanged() {
        let rows = diff(&Catalog::load(2026).unwrap(), &Catalog::load(2027).unwrap());
        for block in [
            "medical_agi_floor",
            "charitable_agi_floor",
            "capital_loss_deduction_cap",
            "passive_loss",
            "additional_medicare_tax",
            "niit",
            "foreign_tax_credit",
            "safe_harbor",
            "annualized_installment",
            "fica",
            "dependent_care_credit",
            "dependent_care_exclusion",
            "education_credits",
        ] {
            let of_block: Vec<_> = rows.iter().filter(|r| r.block == block).collect();
            assert!(!of_block.is_empty(), "{block}");
            for row in of_block {
                assert_eq!(row.kind, DiffKind::Unchanged, "{}", row.path);
            }
        }
    }

    /// § 164(b)(7): the 2027 SALT cap and threshold are 101% of 2026's, MFS
    /// half.
    #[test]
    fn ty2027_salt_is_the_statutory_one_percent_step() {
        let (a, b) = (Params::load(2026).unwrap(), Params::load(2027).unwrap());
        let step = |x: Amount| Rate::parse("1.01").unwrap().apply(x);
        assert_eq!(b.salt.value.cap.mfj, step(a.salt.value.cap.mfj));
        assert_eq!(
            b.salt.value.phasedown_threshold.mfj,
            step(a.salt.value.phasedown_threshold.mfj)
        );
        assert_eq!(b.salt.value.cap.mfs, Amount::from_dollars(20_402));
        assert_eq!(
            b.salt.value.phasedown_threshold.mfs,
            Amount::parse("255025").unwrap()
        );
    }

    /// Rev. Proc. 2026-35 § 3.01 Tables 1-4 publish the cumulative tax at
    /// each bracket floor. If the piecewise sum over the transcribed tops
    /// reproduces every one of them, the four tables are transcribed right.
    #[test]
    fn ty2027_bracket_tax_matches_the_published_cumulative_amounts() {
        let p = Params::load(2027).unwrap();
        let tables: [(FilingStatus, [(i64, &str); 6]); 4] = [
            (
                FilingStatus::Mfj,
                [
                    (25_600, "2560"),
                    (104_050, "11974"),
                    (218_250, "37098"),
                    (416_650, "84714"),
                    (529_100, "120698"),
                    (793_650, "213290.50"),
                ],
            ),
            (
                FilingStatus::Hoh,
                [
                    (18_250, "1825"),
                    (69_650, "7993"),
                    (109_100, "16672"),
                    (208_300, "40480"),
                    (264_550, "58480"),
                    (661_350, "197360"),
                ],
            ),
            (
                FilingStatus::Single,
                [
                    (12_800, "1280"),
                    (52_025, "5987"),
                    (109_125, "18549"),
                    (208_325, "42357"),
                    (264_550, "60349"),
                    (661_375, "199237.75"),
                ],
            ),
            (
                FilingStatus::Mfs,
                [
                    (12_800, "1280"),
                    (52_025, "5987"),
                    (109_125, "18549"),
                    (208_325, "42357"),
                    (264_550, "60349"),
                    (396_825, "106645.25"),
                ],
            ),
        ];
        for (status, rows) in tables {
            let tops: Vec<Option<Amount>> = p
                .ordinary_brackets
                .value
                .get(status)
                .iter()
                .map(|b| b.up_to)
                .collect();
            for (i, (top, cumulative)) in rows.into_iter().enumerate() {
                let top = Amount::from_dollars(top);
                assert_eq!(tops[i], Some(top), "{status:?} bracket {i}");
                assert_eq!(
                    p.ordinary_tax(status, top),
                    Amount::parse(cumulative).unwrap(),
                    "{status:?} at {top}"
                );
            }
        }
    }

    /// The other Rev. Proc. 2026-35 figures, as published. § 3.11 also
    /// prints each AMT complete-phaseout amount, which is the threshold plus
    /// the exemption ÷ the 50% phaseout rate: that checks the exemption and
    /// threshold transcriptions against each other.
    #[test]
    fn ty2027_figures_match_rev_proc_2026_35() {
        let p = Params::load(2027).unwrap();
        let d = Amount::from_dollars;
        // § 3.15(1): the head-of-household amount is not a multiple of $50.
        let sd = &p.standard_deduction.value;
        assert_eq!(
            [sd.mfj, sd.mfs, sd.single, sd.hoh],
            [d(33_200), d(16_600), d(16_600), d(24_925)]
        );
        // § 3.03.
        let cg = &p.capital_gain_breakpoints.value.bands;
        assert_eq!(
            [cg.mfj.zero_rate_top, cg.mfj.fifteen_rate_top],
            [d(102_100), d(633_600)]
        );
        assert_eq!(
            [cg.hoh.zero_rate_top, cg.hoh.fifteen_rate_top],
            [d(68_350), d(598_400)]
        );
        // § 3.05.
        let ctc = &p.child_tax_credit.value;
        assert_eq!(
            [ctc.amount_per_child, ctc.refundable_portion],
            [d(2_300), d(1_800)]
        );
        // § 3.11.
        let amt = &p.amt.value;
        assert_eq!(amt.phaseout_rate, Rate::parse("0.50").unwrap());
        for (status, complete) in [
            (FilingStatus::Mfj, 1_321_300),
            (FilingStatus::Single, 701_950),
            (FilingStatus::Hoh, 701_950),
            (FilingStatus::Mfs, 660_650),
        ] {
            let exemption = *amt.exemption.get(status);
            assert_eq!(
                *amt.phaseout_threshold.get(status) + exemption + exemption,
                d(complete),
                "{status:?}"
            );
        }
        assert_eq!(amt.exemption.single, d(93_000));
        assert_eq!(
            [amt.rate_breakpoint.mfj, amt.rate_breakpoint.mfs],
            [d(252_500), d(126_250)]
        );
        // § 3.31.
        let sli = &p.student_loan_interest.value;
        assert_eq!(
            [sli.phaseout_start.mfj, sli.phaseout_end.mfj],
            [d(180_000), d(210_000)]
        );
        assert_eq!(
            [sli.phaseout_start.single, sli.phaseout_end.single],
            [d(90_000), d(105_000)]
        );
    }

    /// Notice 2026-66: the 2027 § 402(g)(1) limit and the IRA figures.
    #[test]
    fn ty2027_plan_limits_match_notice_2026_66() {
        let p = Params::load(2027).unwrap();
        let d = Amount::from_dollars;
        assert_eq!(p.elective_deferral_401k.value, d(25_500));
        let ira = &p.ira.value;
        assert_eq!(
            [ira.contribution_limit, ira.catch_up_50],
            [d(7_500), d(1_100)]
        );
        let band = |b: &PhaseoutBand| [b.start, b.end];
        assert_eq!(
            band(&ira.active_participant_phaseout.mfj),
            [d(133_000), d(153_000)]
        );
        assert_eq!(
            band(&ira.active_participant_phaseout.single),
            [d(83_000), d(93_000)]
        );
        assert_eq!(band(&ira.spouse_covered_phaseout), [d(250_000), d(260_000)]);
        assert_eq!(band(&ira.roth_phaseout.mfj), [d(250_000), d(260_000)]);
        assert_eq!(band(&ira.roth_phaseout.hoh), [d(158_000), d(173_000)]);
        assert_eq!(band(&ira.roth_phaseout.mfs), [d(0), d(10_000)]);
    }

    /// `load_with_pending` marks a top-level and a nested block pending and
    /// leaves the rest as committed.
    #[test]
    fn load_with_pending_marks_only_the_named_blocks() {
        let p = Params::load_with_pending(
            2026,
            &["standard_deduction", "fica.social_security_wage_base"],
        );
        assert_eq!(
            p.pending_blocks(),
            vec![
                "standard_deduction",
                "underpayment_penalty.projected_rates",
                "ma.surtax_threshold",
                "fica.social_security_wage_base",
            ]
        );
        assert!(p
            .standard_deduction
            .pending_warning("standard_deduction")
            .is_some());
    }

    /// The TY2027 tables are internally consistent: ascending bracket tops, the
    /// statutory rates unchanged from TY2026, MFS half of joint where the
    /// statute says so.
    #[test]
    fn ty2027_tables_are_consistent() {
        let (a, b) = (Params::load(2026).unwrap(), Params::load(2027).unwrap());
        for status in [
            FilingStatus::Mfj,
            FilingStatus::Mfs,
            FilingStatus::Single,
            FilingStatus::Hoh,
        ] {
            let (old, new) = (
                a.ordinary_brackets.value.get(status),
                b.ordinary_brackets.value.get(status),
            );
            assert_eq!(old.len(), new.len());
            let mut prev = Amount::ZERO;
            for (o, n) in old.iter().zip(new) {
                assert_eq!(o.rate, n.rate);
                if let (Some(ot), Some(nt)) = (o.up_to, n.up_to) {
                    assert!(nt > prev && nt > ot, "{status:?} tops rise");
                    prev = nt;
                }
            }
            assert!(new.last().unwrap().up_to.is_none());
        }
        let half = |x: Amount| Rate::parse("0.5").unwrap().apply(x);
        let mfj = &b.ordinary_brackets.value.mfj;
        let mfs = &b.ordinary_brackets.value.mfs;
        for (j, s) in mfj.iter().zip(mfs).take(6) {
            assert_eq!(s.up_to, j.up_to.map(half));
        }
        assert_eq!(b.amt.value.exemption.mfs, half(b.amt.value.exemption.mfj));
        assert_eq!(b.estimated_tax_due_dates.value.len(), 4);
        assert_eq!(b.estimated_tax_due_dates.value[3], "2028-01-18");
    }

    #[test]
    fn the_catalog_lists_every_block_with_nested_citations_split_out() {
        let c = Catalog::load(2026).unwrap();
        let names: Vec<&str> = c.blocks.iter().map(|b| b.name.as_str()).collect();
        // Blocks the engine does not consume are still listed.
        assert!(names.contains(&"additional_standard_deduction"));
        // The nested MA citation is its own row, right after its parent, and
        // its value is not repeated under the parent.
        let ma = names.iter().position(|n| *n == "ma").unwrap();
        assert_eq!(names[ma + 1], "ma.surtax_threshold");
        let parent = &c.blocks[ma];
        assert!(parent
            .values
            .iter()
            .all(|(p, _)| !p.starts_with("ma.surtax_threshold")));
        assert_eq!(
            c.blocks[ma + 1].values,
            vec![("ma.surtax_threshold".to_string(), "1083150".into())]
        );
        // Array paths index the element; an unbounded top stays null.
        let brackets = &c.blocks[0];
        assert!(brackets.values.contains(&(
            "ordinary_brackets.mfj[6].up_to".into(),
            serde_json::Value::Null
        )));
        // The penalty's unannounced 2027 quarters are the only other pending
        // figure.
        assert_eq!(
            c.pending(),
            vec![
                "underpayment_penalty.projected_rates",
                "ma.surtax_threshold"
            ]
        );
    }

    /// The published TY2026 rows, spot-read from Pub. 15-T (2026) page 11
    /// (`estimate::pub15t` proves the construction reproduces all of them).
    #[test]
    fn ty2026_payroll_rows_match_pub_15t() {
        use crate::estimate::W4Status;
        let p = Params::load(2026).unwrap();
        let pw = &p.payroll_withholding.value;
        let (standard, checkbox) = (pw.standard.as_ref().unwrap(), pw.checkbox.as_ref().unwrap());
        let mfj = standard.get(W4Status::Mfj);
        assert_eq!(mfj[1].at_least, Amount::from_dollars(19_300));
        assert_eq!(mfj[7].base, Amount::parse("206583.50").unwrap());
        let single_box = checkbox.get(W4Status::Single);
        assert_eq!(single_box[5].at_least, Amount::from_dollars(108_938));
        assert_eq!(single_box[7].base, Amount::parse("96489.63").unwrap());
        assert_eq!(
            checkbox.get(W4Status::Hoh)[4].base,
            Amount::parse("8077.50").unwrap()
        );
        assert_eq!(
            p.fica.value.social_security_wage_base.value,
            Amount::from_dollars(184_500)
        );
        assert!(!p.payroll_withholding.is_pending());
    }

    /// The typed list and the generic catalog agree, except for blocks the
    /// engine does not consume (the 65+/blind deduction).
    #[test]
    fn pending_blocks_match_the_catalog() {
        for year in supported_years() {
            let typed = Params::load(year).unwrap().pending_blocks();
            let catalog = Catalog::load(year).unwrap();
            let generic: Vec<&str> = catalog
                .pending()
                .into_iter()
                .filter(|n| *n != "additional_standard_deduction")
                .collect();
            assert_eq!(typed, generic, "TY{year}");
        }
    }

    #[test]
    fn unknown_catalog_year_is_not_found() {
        assert_eq!(Catalog::load(2025).unwrap_err().exit_code(), 4);
    }

    #[test]
    fn diff_reports_dollar_deltas_and_confidence_moves() {
        let rows = diff(&Catalog::load(2026).unwrap(), &Catalog::load(2027).unwrap());
        let row = |path: &str| rows.iter().find(|r| r.path == path).unwrap();
        let std = row("standard_deduction.mfj");
        assert_eq!(std.kind, DiffKind::Changed);
        assert_eq!(std.delta, Some(Amount::from_dollars(1_000)));
        assert_eq!(std.pct.unwrap().to_string(), "0.031056");
        assert_eq!(std.from_confidence, Some(Confidence::Confirmed));
        assert_eq!(std.to_confidence, Some(Confidence::Confirmed));
        // SSA's TY2026 wage base is published; TY2027's is still projected.
        let wage_base = row("fica.social_security_wage_base");
        assert_eq!(wage_base.delta, Some(Amount::from_dollars(5_700)));
        assert_eq!(wage_base.from_confidence, Some(Confidence::Confirmed));
        assert_eq!(wage_base.to_confidence, Some(Confidence::Pending));
        // A rate is compared as text: no delta.
        let rate = row("ordinary_brackets.mfj[0].rate");
        assert_eq!(rate.kind, DiffKind::Unchanged);
        assert_eq!(rate.delta, None);
        // Dates change without a delta.
        let date = row("estimated_tax_due_dates[0]");
        assert_eq!(date.kind, DiffKind::Changed);
        assert_eq!(date.delta, None);
        assert!(rows.iter().all(|r| r.kind != DiffKind::Added));
    }

    #[test]
    fn diff_names_paths_present_on_one_side_only() {
        let block = |name: &str, values: Vec<(&str, &str)>| CatalogBlock {
            name: name.into(),
            source: "s".into(),
            confidence: Confidence::Confirmed,
            note: None,
            confirm_with: None,
            values: values
                .into_iter()
                .map(|(p, v)| (p.to_string(), serde_json::Value::from(v)))
                .collect(),
        };
        let from = Catalog {
            tax_year: 2026,
            note: None,
            blocks: vec![block("a", vec![("a.x", "1"), ("a.gone", "2")])],
        };
        let to = Catalog {
            tax_year: 2027,
            note: None,
            blocks: vec![
                block("a", vec![("a.x", "1")]),
                block("b", vec![("b.new", "3")]),
            ],
        };
        let rows = diff(&from, &to);
        let kinds: Vec<(&str, DiffKind)> = rows.iter().map(|r| (r.path.as_str(), r.kind)).collect();
        assert_eq!(
            kinds,
            vec![
                ("a.x", DiffKind::Unchanged),
                ("a.gone", DiffKind::Removed),
                ("b.new", DiffKind::Added),
            ]
        );
    }

    #[test]
    fn unknown_year_is_not_found() {
        let err = Params::load(2025).unwrap_err();
        assert_eq!(err.exit_code(), 4);
    }

    /// Bracket arithmetic checked against Rev. Proc. 2025-32 Table 1, which
    /// publishes the cumulative tax at each bracket floor. If the piecewise
    /// sum reproduces those constants, the table transcription is right.
    #[test]
    fn mfj_bracket_tax_matches_the_published_cumulative_amounts() {
        let p = Params::load(2026).unwrap();
        let at = |dollars: i64| p.ordinary_tax(FilingStatus::Mfj, Amount::from_dollars(dollars));
        assert_eq!(at(24_800), Amount::from_dollars(2_480));
        assert_eq!(at(100_800), Amount::from_dollars(11_600));
        assert_eq!(at(211_400), Amount::from_dollars(35_932));
        assert_eq!(at(403_550), Amount::from_dollars(82_048));
        assert_eq!(at(512_450), Amount::from_dollars(116_896));
        assert_eq!(at(768_700), Amount::parse("206583.50").unwrap());
        assert_eq!(at(0), Amount::ZERO);
    }

    /// The ladder is the auditable decomposition of `ordinary_tax`: slices
    /// tile the taxable amount contiguously (each floor is the previous top),
    /// each row's tax is its own rate × income, and the rows sum to the
    /// published cumulative figure.
    #[test]
    fn the_ordinary_ladder_partitions_taxable_income_and_sums_to_the_tax() {
        let p = Params::load(2026).unwrap();
        // $211,400 is the MFJ 22%-bracket top (cumulative $35,932 above), so
        // the ladder ends exactly at a boundary: three full slices.
        let taxable = Amount::from_dollars(211_400);
        let ladder = p.ordinary_ladder(FilingStatus::Mfj, taxable);
        assert_eq!(ladder.len(), 3);
        let mut floor = Amount::ZERO;
        for slice in &ladder {
            assert_eq!(slice.from, floor);
            assert_eq!(slice.tax, slice.rate.apply(slice.income));
            floor += slice.income;
        }
        assert_eq!(floor, taxable);
        let sum: Amount = ladder.iter().map(|s| s.tax).sum();
        assert_eq!(sum, p.ordinary_tax(FilingStatus::Mfj, taxable));
        assert_eq!(sum, Amount::from_dollars(35_932));
        assert_eq!(ladder.last().unwrap().up_to, Some(taxable));

        // Mid-bracket, the last slice is partial: its income stops at the
        // taxable amount while its bracket top sits above it.
        let mid = p.ordinary_ladder(FilingStatus::Mfj, Amount::from_dollars(250_000));
        assert_eq!(mid.len(), 4);
        let last = mid.last().unwrap();
        assert_eq!(last.from + last.income, Amount::from_dollars(250_000));
        assert!(last.up_to.unwrap() > Amount::from_dollars(250_000));

        // Nothing taxable → an empty ladder, not a zero-income first row.
        assert!(p
            .ordinary_ladder(FilingStatus::Mfj, Amount::ZERO)
            .is_empty());
    }

    #[test]
    fn single_mfs_and_hoh_tables_match_their_published_cumulative_amounts() {
        let p = Params::load(2026).unwrap();
        // Table 3 (single): $58,448 at the top of the 32% bracket.
        assert_eq!(
            p.ordinary_tax(FilingStatus::Single, Amount::from_dollars(256_225)),
            Amount::from_dollars(58_448)
        );
        assert_eq!(
            p.ordinary_tax(FilingStatus::Single, Amount::from_dollars(640_600)),
            Amount::parse("192979.25").unwrap()
        );
        // Table 4 (MFS): the 37% bracket starts at $384,350 with $103,291.75.
        assert_eq!(
            p.ordinary_tax(FilingStatus::Mfs, Amount::from_dollars(384_350)),
            Amount::parse("103291.75").unwrap()
        );
        // Table 2 (HOH): $56,631 at $256,200 and $191,171 at $640,600.
        assert_eq!(
            p.ordinary_tax(FilingStatus::Hoh, Amount::from_dollars(256_200)),
            Amount::from_dollars(56_631)
        );
        assert_eq!(
            p.ordinary_tax(FilingStatus::Hoh, Amount::from_dollars(640_600)),
            Amount::from_dollars(191_171)
        );
    }

    #[test]
    fn marginal_rate_walks_the_table() {
        let p = Params::load(2026).unwrap();
        let r = |d: i64| {
            p.marginal_rate(FilingStatus::Mfj, Amount::from_dollars(d))
                .to_string()
        };
        assert_eq!(r(10_000), "0.1");
        assert_eq!(r(24_800), "0.1");
        assert_eq!(r(24_801), "0.12");
        assert_eq!(r(900_000), "0.37");
    }

    #[test]
    fn next_ordinary_rate_is_the_bracket_above_the_marginal_one() {
        let p = Params::load(2026).unwrap();
        let n = |d: i64| {
            p.next_ordinary_rate(FilingStatus::Mfj, Amount::from_dollars(d))
                .map(|r| r.to_string())
        };
        // Inside the 10% bracket, at its top (still 10%), and just past it.
        assert_eq!(n(10_000).as_deref(), Some("0.12"));
        assert_eq!(n(24_800).as_deref(), Some("0.12"));
        assert_eq!(n(24_801).as_deref(), Some("0.22"));
        // The unbounded top bracket has no next rate.
        assert_eq!(n(900_000), None);
        // Agrees with the ladder's last slice on every status: the next rate
        // is the table row after the one the ladder stops in.
        for status in [
            FilingStatus::Mfj,
            FilingStatus::Mfs,
            FilingStatus::Single,
            FilingStatus::Hoh,
        ] {
            for d in [1, 50_000, 120_000, 300_000, 700_000] {
                let taxable = Amount::from_dollars(d);
                let rungs = p.ordinary_ladder(status, taxable).len();
                let table = p.ordinary_brackets.value.get(status);
                assert_eq!(
                    p.next_ordinary_rate(status, taxable),
                    table.get(rungs).map(|b| b.rate),
                    "{status:?} {d}"
                );
            }
        }
    }
}
