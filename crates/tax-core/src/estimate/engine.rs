//! The estimate engine: scenario + parameters → a projected federal
//! liability, a projected balance, and a safe-harbor analysis.
//!
//! Pure functions over plain data — no I/O, no clock, no config. `as_of` is
//! passed in rather than read from the system clock so the quarterly schedule
//! is reproducible in tests and can answer "what if I plan from September".
//!
//! ## What v0 models, in 1040 order
//!
//! 1. Gross income — with each spouse's Form 8606 (Roth conversions and IRA
//!    distributions under the pro-rata rule, `estimate::form_8606`, run in
//!    two passes around the IRA deduction) → above-the-line adjustments (HSA
//!    contributions made outside payroll, Form 8889; traditional IRA
//!    contributions under the § 219(g) phaseouts; student-loan interest,
//!    § 221) → AGI, with Schedule D netting and the per-status capital-loss
//!    allowance.
//! 2. Standard vs itemized, auto-picked, both reported (medical 7.5% floor,
//!    SALT cap with its phase-down, the new 0.5% charitable floor).
//! 3. Taxable income split into ordinary and preferential, with long-term
//!    gains and qualified dividends **stacked on top of** ordinary income —
//!    the Qualified Dividends and Capital Gain Tax Worksheet, as bands.
//! 4. Tax, then the simplified Form 6251 AMT (`estimate::amt`) — which raises
//!    the ceiling the nonrefundable credits can be used against (1040 line
//!    18) — then the credits in the order their limit worksheets take them
//!    (`estimate::credits`): the child and dependent care credit (Form 2441),
//!    the nonrefundable education credits (Form 8863), then the CTC with its
//!    phaseout and Schedule 8812, whose Credit Limit Worksheet A subtracts
//!    the first two — the part tax cannot absorb is refundable as the
//!    Additional Child Tax Credit up to the per-child and earned-income
//!    limits. The refundable 40% of the American Opportunity credit is a
//!    payment (1040 line 29). Form 2441 Part III — the dependent care
//!    benefits exclusion — runs before AGI: the taxable excess is wages.
//! 5. Additional Medicare Tax (Form 8959) and NIIT (Form 8960).
//! 6. Payments, balance, and the § 6654 safe-harbor analysis — the regular
//!    installments here; Form 2210 Schedule AI and the penalty under both
//!    methods in `estimate::annualized`.
//!
//! Everything it does *not* model lands in `warnings` — the design rule for
//! this command is that a gap is either computed or named, never silent.

use std::collections::BTreeMap;

use super::amount::{percent, Amount, Rate};
use super::amt::{compute_amt, AmtAnalysis, AmtInputs};
use super::closing::Settlement;
use super::credits::{DependentCare, Education};
// The mid-month proration lives with the rest of the depreciation
// computation (one source of truth); re-exported for the engine's callers.
use super::business::{BusinessOwner, CostCategory};
pub use super::depreciation::prorate_mid_month;
use super::depreciation::{
    percent_label, DepreciationSchedule, SaleAccumulated, OVERRIDE_TOLERANCE,
};
use super::foreign_tax::ForeignTaxCredit;
use super::form_4797::Section1231;
use super::form_8606::{self, Form8606};
use super::params::{BracketSlice, Cited, Params};
use super::qbi::QbiDeduction;
use super::retirement::{self, HsaDeduction, IraDeduction, IraOwner};
use super::scenario::{HouseholdFigures, RentalSale, Scenario, ScheduleEProperty};
use super::schedule_c::{ScheduleC, Treatment};
use super::schedule_e::PropertyKey;
use super::schedule_se::ScheduleSe;
use super::FilingStatus;

/// A named gap or caveat attached to a result. `code` is stable for machine
/// consumers; `message` is the human sentence.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Warning {
    pub code: String,
    pub message: String,
}

#[derive(Default)]
pub(super) struct Warnings(Vec<Warning>);

impl Warnings {
    pub(super) fn push(&mut self, code: &str, message: impl Into<String>) {
        let message = message.into();
        if !self.0.iter().any(|w| w.code == code) {
            self.0.push(Warning {
                code: code.into(),
                message,
            });
        }
    }

    /// Every warning, in push order.
    pub(super) fn into_vec(self) -> Vec<Warning> {
        self.0
    }

    /// Like [`Self::push`], but a second message under a code already present
    /// joins the first ("; ") instead of being dropped — for a code one
    /// computation raises once per holder (the spouse's IRA beside the
    /// taxpayer's), where every message carries a different figure.
    pub(super) fn push_joined(&mut self, code: &str, message: impl Into<String>) {
        let message = message.into();
        match self.0.iter_mut().find(|w| w.code == code) {
            Some(w) => {
                w.message.push_str("; ");
                w.message.push_str(&message);
            }
            None => self.0.push(Warning {
                code: code.into(),
                message,
            }),
        }
    }

    /// A parameter whose primary citation is still outstanding moved a number
    /// on this run — say so, and say which one.
    pub(super) fn note_pending<T>(&mut self, name: &str, cited: &Cited<T>) {
        if let Some((code, message)) = cited.pending_warning(name) {
            self.push(&code, message);
        }
    }
}

/// Schedule D netting: short-term and long-term gains against each other and
/// against a carryforward, then the annual capital-loss allowance.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Capital {
    pub short_term_gains: Amount,
    pub long_term_gains: Amount,
    /// Long-term capital-gain distributions (1099-DIV box 2a, Schedule D
    /// line 13), netted in the long-term class beside `long_term_gains`.
    pub capital_gain_distributions: Amount,
    /// Prior-year loss carryover applied this year (total of the two below).
    pub carryforward_applied: Amount,
    /// Prior-year **short-term** loss carryover applied (`short_term_loss_carryforward`).
    pub short_term_carryforward_applied: Amount,
    /// Prior-year **long-term** loss carryover applied (`long_term_loss_carryforward`).
    pub long_term_carryforward_applied: Amount,
    pub short_term_net: Amount,
    pub long_term_net: Amount,
    pub net_total: Amount,
    /// Net gain taxed at ordinary rates (short-term), never negative.
    pub ordinary_component: Amount,
    /// Net gain taxed at preferential rates (long-term), never negative.
    pub preferential_component: Amount,
    /// The per-status § 1211(b) cap in force.
    pub loss_cap: Amount,
    /// Net loss actually deductible against ordinary income this year.
    pub deductible_loss: Amount,
    /// Loss carried to next year (total of the two below), with character preserved.
    pub carryforward_to_next_year: Amount,
    /// **Short-term** loss carried to next year (the annual deduction absorbs
    /// short-term first, per the Capital Loss Carryover Worksheet).
    pub short_term_carryforward_to_next_year: Amount,
    /// **Long-term** loss carried to next year.
    pub long_term_carryforward_to_next_year: Amount,
}

impl Capital {
    /// The amount capital activity contributes to AGI: the net gain, or the
    /// negative of the allowed loss deduction.
    pub fn agi_component(&self) -> Amount {
        if self.net_total.is_negative() {
            -self.deductible_loss
        } else {
            self.net_total
        }
    }
}

/// The § 469 passive-activity-loss treatment of the rental Schedule E. v0 models
/// the entire aggregate Schedule E net as ONE active-participation rental activity
/// (the single-activity simplification named in `warnings`): a gain flows to AGI
/// (prior suspended losses release against it first); a loss offsets nonpassive
/// income only up to the phased $25k special allowance, and the disallowed part
/// suspends and carries forward. A real-estate-professional election makes the
/// activity non-passive, so the loss is fully allowed and nothing suspends.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Passive {
    /// Aggregate Schedule E net before the limitation — the economic result.
    pub rental_net: Amount,
    /// Suspended passive loss carried IN (the opening balance, a positive
    /// magnitude). The amount *released* this year is `prior_suspended` minus the
    /// part still in `suspended_carryforward`.
    pub prior_suspended: Amount,
    /// The § 469(i) special allowance in force after the MAGI phaseout (0 at/above
    /// the phaseout end); zero when the activity is a gain or non-passive.
    pub special_allowance: Amount,
    /// MAGI used for the allowance phaseout (income excluding the passive loss).
    pub allowance_magi: Amount,
    /// What the activity contributes to AGI this year: the net gain (after prior
    /// suspended losses release against it), or the negative of the loss the
    /// special allowance lets through. A gain is never suspended.
    pub allowed: Amount,
    /// Suspended passive loss carried OUT (the closing balance, a positive
    /// magnitude): the opening balance plus this year's disallowed loss, less any
    /// released against passive income. Under the REP branch it equals the opening
    /// balance (v0 does not release a former activity's suspended loss).
    pub suspended_carryforward: Amount,
    /// True when the rental is treated as non-passive (real-estate professional).
    pub non_passive: bool,
    /// True when the activity was disposed of this year (§ 469(g)): the § 469 limit
    /// is lifted and ALL suspended losses release in full, so `allowed` includes the
    /// released `prior_suspended` and `suspended_carryforward` is zero.
    pub disposed: bool,
    /// The passive loss made NON-passive by the disposition (a positive
    /// magnitude): the carried-in `prior_suspended` plus this year's own rental
    /// loss, every dollar of which deducts against all income. Zero without a
    /// release (no disposition, or a related-party sale).
    pub released: Amount,
    /// The Form 8582 allocation across activities when the household has
    /// MORE than one (two or more `schedule_e` worksheets, or a worksheet
    /// beside a flat `schedule_e_net` / carried-in balance); empty for one
    /// activity, whose figures are the ones above. Rows sum to `allowed`
    /// and `suspended_carryforward` exactly. See [`allocate_activities`].
    pub activities: Vec<PassiveActivity>,
}

/// One passive activity's share of the § 469 result (Form 8582 Worksheets
/// 1, 5 and 6, every activity a rental with active participation, Part I).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PassiveActivity {
    /// The worksheet's label, else its property key, else `schedule_e[i]`;
    /// `unattributed` for the flat `schedule_e_net` and the carried-in
    /// suspended balance.
    pub label: String,
    /// This year's net income or loss (Worksheet 1 columns (a)/(b)).
    pub net: Amount,
    /// The prior-year unallowed loss carried in for it (column (c)). The
    /// scenario holds the carried-in balance as ONE household figure, so it
    /// sits on the `unattributed` row.
    pub prior: Amount,
    /// What reaches AGI from it this year (negative: an allowed loss).
    pub allowed: Amount,
    /// Its unallowed loss, suspended to next year (Worksheet 5).
    pub unallowed: Amount,
}

/// Allocate the household § 469 result across its activities as Form 8582
/// does when every activity is rental real estate with active
/// participation (all in Part I, sharing one special allowance):
///
/// - an activity's overall result is its net less its prior unallowed loss;
/// - an overall gain is income in full (it absorbs other activities' losses
///   through the aggregate, never its own suspension);
/// - the year's unallowed loss — the household `suspended_carryforward` —
///   is spread over the activities with an overall LOSS in proportion to
///   their losses (Worksheet 5, column (b) ratio); each one's allowed loss
///   is its loss less that share (Worksheet 6);
/// - a non-passive (real-estate professional) household: every activity's
///   net is allowed in full and the carried-in balance stays where it sat;
///   a § 469(g) disposition: everything is released.
///
/// Cents are allocated exactly: each share is rounded and the last loss
/// activity takes the remainder, so the rows sum to the household figures.
pub fn allocate_activities(rows: &[ActivityRow], passive: &Passive) -> Vec<PassiveActivity> {
    let mut out: Vec<PassiveActivity> = rows
        .iter()
        .map(|r| PassiveActivity {
            label: r.label.clone(),
            net: r.net,
            prior: r.prior,
            allowed: r.net - r.prior,
            unallowed: Amount::ZERO,
        })
        .collect();
    if passive.non_passive {
        for a in &mut out {
            a.allowed = a.net;
            a.unallowed = a.prior;
        }
        return out;
    }
    let suspended = passive.suspended_carryforward;
    if passive.disposed || !suspended.is_positive() {
        return out;
    }
    let losses: Vec<usize> = (0..out.len())
        .filter(|i| out[*i].allowed.is_negative())
        .collect();
    let total_loss: i128 = losses
        .iter()
        .map(|i| i128::from(out[*i].allowed.cents().abs()))
        .sum();
    if total_loss == 0 {
        return out;
    }
    let mut left = suspended.cents();
    for (n, i) in losses.iter().enumerate() {
        let share = if n + 1 == losses.len() {
            left
        } else {
            let loss = i128::from(out[*i].allowed.cents().abs());
            let exact = i128::from(suspended.cents()) * loss;
            // Round half away from zero.
            i64::try_from((exact + total_loss / 2) / total_loss).unwrap_or(i64::MAX)
        };
        left -= share;
        out[*i].unallowed = Amount::from_cents(share);
        out[*i].allowed += Amount::from_cents(share);
    }
    out
}

/// What a passive activity row stands for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ActivityKind {
    /// One property: its `schedule_e[]` worksheet(s).
    Worksheet,
    /// The flat `schedule_e_net` and the carried-in suspended balance — the
    /// household figures no worksheet owns.
    Unattributed,
}

/// One passive activity before the allocation: its display label, what it
/// is, this year's net, and its prior-year unallowed loss.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ActivityRow {
    pub label: String,
    pub kind: ActivityKind,
    pub net: Amount,
    pub prior: Amount,
}

/// How worksheets are told apart as activities: a keyed worksheet by its
/// property key, an unkeyed one by its label, an unlabelled one by its
/// position. A keyed `oak` and a hand worksheet labelled `Oak` are two.
#[derive(PartialEq, Eq)]
enum ActivityIdentity {
    Key(PropertyKey),
    Label(String),
    Position(usize),
}

/// The household's passive activities, in scenario order: one per
/// property, then the [`ActivityKind::Unattributed`] row for the flat
/// `schedule_e_net` and the carried-in balance when either is nonzero.
///
/// Worksheets naming the same property are ONE activity: a joint
/// property's two spouse parts, combined for the joint return, are one
/// rental, not two.
fn activity_rows(figures: &HouseholdFigures) -> Vec<ActivityRow> {
    let mut rows: Vec<ActivityRow> = Vec::new();
    let mut identities: Vec<ActivityIdentity> = Vec::new();
    for (i, w) in figures.schedule_e.iter().enumerate() {
        let key = PropertyKey::new(&w.key);
        let identity = if !key.is_empty() {
            ActivityIdentity::Key(key)
        } else if !w.property.trim().is_empty() {
            ActivityIdentity::Label(w.property.trim().to_lowercase())
        } else {
            ActivityIdentity::Position(i)
        };
        match identities.iter().position(|x| *x == identity) {
            Some(at) => rows[at].net += w.net(),
            None => {
                identities.push(identity);
                let label = [w.property.trim(), w.key.trim()]
                    .into_iter()
                    .find(|s| !s.is_empty())
                    .map_or_else(|| format!("schedule_e[{i}]"), str::to_string);
                rows.push(ActivityRow {
                    label,
                    kind: ActivityKind::Worksheet,
                    net: w.net(),
                    prior: Amount::ZERO,
                });
            }
        }
    }
    if !figures.schedule_e_net.is_zero() || !figures.passive_loss_carryforward.is_zero() {
        rows.push(ActivityRow {
            label: "unattributed".into(),
            kind: ActivityKind::Unattributed,
            net: figures.schedule_e_net,
            prior: figures.passive_loss_carryforward,
        });
    }
    rows
}

impl Passive {
    /// What replaces `schedule_e_net_effective()` in **gross income**: the
    /// currently-includible passive result, net of the § 469 limitation.
    pub fn agi_component(&self) -> Amount {
        self.allowed
    }

    /// What the activity contributes to the **§ 1411 NII base**. Today this equals
    /// [`Self::agi_component`], a deliberate v0 approximation: a non-passive
    /// (real-estate-professional) rental's result generally is NOT § 1411 net
    /// investment income at all, so the REP branch's loss should arguably not
    /// reduce the NII base — refining that touches only this accessor, not the AGI
    /// path. Named in the `qbi_pal_1411` caveat.
    pub fn nii_component(&self) -> Amount {
        self.allowed
    }
}

/// Income that is not the passive rental activity — the shared base of both gross
/// income and the § 469 allowance MAGI, so a new income source added here enters
/// BOTH (the phaseout MAGI cannot silently drift from gross income).
///
/// `section_1231_ordinary` is the Form 4797 netting's ordinary result (signed:
/// a § 1231(c) recapture adds, a net § 1231 loss subtracts).
/// `taxable_care_benefits` is Form 2441 line 26 (1040 line 1e).
/// `ira_income` is the taxable IRA conversions and distributions the sum
/// counts: Form 8606's first-pass figure for the MAGIs before the IRA
/// deduction, its final 1040 line 4b for gross income (`compute_as` names
/// the two `ira_income_in_magi` and `ira_taxable`). § 469(i)(3)(F) leaves
/// none of it out of the allowance MAGI.
fn nonpassive_income(
    figures: &HouseholdFigures,
    capital: &Capital,
    section_1231_ordinary: Amount,
    taxable_care_benefits: Amount,
    ira_income: Amount,
    business_net: Amount,
) -> Amount {
    figures.wages
        + taxable_care_benefits
        + business_net
        + figures.interest
        + figures.ordinary_dividends
        + ira_income
        + capital.agi_component()
        + section_1231_ordinary
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ItemizedDetail {
    pub medical_paid: Amount,
    pub medical_floor: Amount,
    pub medical_deductible: Amount,
    pub salt_paid: Amount,
    pub salt_cap: Amount,
    pub salt_deductible: Amount,
    pub mortgage_interest: Amount,
    pub charitable_paid: Amount,
    pub charitable_floor: Amount,
    pub charitable_deductible: Amount,
    pub total: Amount,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DeductionKind {
    Standard,
    Itemized,
}

impl DeductionKind {
    pub fn as_str(self) -> &'static str {
        match self {
            DeductionKind::Standard => "standard",
            DeductionKind::Itemized => "itemized",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Deduction {
    pub standard: Amount,
    pub itemized: ItemizedDetail,
    pub chosen: DeductionKind,
    pub amount: Amount,
}

/// One band of the preferential-rate stack.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PreferentialBand {
    pub rate: Rate,
    pub income: Amount,
    pub tax: Amount,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TaxBreakdown {
    pub taxable_income: Amount,
    /// The § 199A deduction taken before `taxable_income` (1040 line 13).
    pub qbi_deduction: Amount,
    pub ordinary_income: Amount,
    pub preferential_income: Amount,
    pub ordinary_tax: Amount,
    /// The bracket-by-bracket decomposition of `ordinary_tax`: each bracket
    /// the ordinary income reaches, with its range, the slice landing in it,
    /// and the tax on that slice. The rows sum to `ordinary_tax` exactly.
    pub ordinary_bands: Vec<BracketSlice>,
    /// The ordinary bracket rate at the top of the ordinary income — the rate
    /// the last ordinary dollar paid (preferential income stacks above and has
    /// its own bands; surtaxes are not in this figure). `None` when there is
    /// no ordinary income at all (an all-preferential or zero-taxable year):
    /// no ordinary dollar exists to have a rate — the same no-base convention
    /// as the effective rates.
    pub marginal_ordinary_rate: Option<Rate>,
    /// The unrecaptured § 1250 slice of the preferential income (capped by
    /// the net capital gain and by taxable income) — taxed outside the 0/15/20
    /// bands, per the Schedule D Tax Worksheet.
    pub unrecaptured_1250: Amount,
    /// The part of `unrecaptured_1250` that fits below the top of the last
    /// ordinary bracket under 25% (the 24% bracket; worksheet lines 19–21)
    /// and is taxed at those ordinary rates — 25% is a ceiling, not a floor.
    pub unrecaptured_1250_at_ordinary: Amount,
    /// The rest of the slice, taxed at the 25% ceiling (worksheet line 39).
    pub unrecaptured_1250_at_25: Amount,
    /// The whole slice's tax: its ordinary-rate part plus 25% × the rest.
    pub unrecaptured_1250_tax: Amount,
    pub preferential_bands: Vec<PreferentialBand>,
    pub preferential_tax: Amount,
    /// Ordinary tax + preferential tax — the stacked computation.
    pub stacked_tax: Amount,
    /// Ordinary rates applied to ALL taxable income, preferential income
    /// included. The worksheet takes the smaller of this and `stacked_tax`.
    pub all_ordinary_tax: Amount,
    /// True when the all-ordinary figure was the smaller one, i.e. the
    /// preferential rates would have cost more than ordinary rates.
    pub worksheet_cap_applied: bool,
    pub before_credits: Amount,
}

/// The Child Tax Credit as Schedule 8812 computes it: the phaseout first,
/// then the nonrefundable part used against tax (Part I), then the
/// refundable Additional Child Tax Credit out of what is left (Part II).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Ctc {
    pub children: u32,
    pub claimed: Amount,
    pub phaseout_reduction: Amount,
    /// Schedule 8812 line 12.
    pub after_phaseout: Amount,
    /// Line 13: the tax the nonrefundable credit can offset — Credit Limit
    /// Worksheet A: regular tax plus AMT (1040 line 18) less the foreign
    /// tax credit, the care credit and the nonrefundable education credits
    /// (Schedule 3 lines 1 through 3), floored at zero.
    pub tax_limit: Amount,
    /// Line 14 → 1040 line 19: the nonrefundable credit.
    pub allowed: Amount,
    pub limited_by_tax: bool,
    /// Part II: the refundable remainder → 1040 line 28.
    pub additional: Actc,
}

/// Schedule 8812 Part II — the Additional Child Tax Credit (§ 24(d)).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Actc {
    /// Line 16a: the credit after phaseout that tax could not absorb.
    pub unused: Amount,
    /// Line 16b: `refundable_portion` × qualifying children.
    pub refundable_cap: Amount,
    /// Line 17: the smaller of 16a and 16b.
    pub capped: Amount,
    /// Line 18a: earned income — W-2 box-1 wages plus taxable dependent
    /// care benefits, 1040 line 1z (the scenario models no self-employment
    /// income).
    pub earned_income: Amount,
    /// Line 19: earned income over the threshold, floored at zero.
    pub earned_income_over_threshold: Amount,
    /// Line 20: `earned_income_rate` × line 19.
    pub earned_income_limit: Amount,
    /// Part II-B (lines 21-25), present only when it was reached: three or
    /// more qualifying children and line 20 below line 17.
    pub social_security: Option<ActcSocialSecurity>,
    /// Line 26 (or line 20 when Part II-B is skipped): the earned-income
    /// side of the limit.
    pub refundable_limit: Amount,
    /// Line 27 → 1040 line 28: the refundable credit.
    pub amount: Amount,
    /// Which limit set `amount`.
    pub limited_by: ActcLimit,
}

/// Schedule 8812 Part II-B: social security taxes less the earned income
/// credit, the alternative limit for three or more qualifying children
/// (§ 24(d)(1)(B)(ii)). The taxes are derived from box-1 wages at the
/// statutory employee rates, not read from W-2 boxes 4 and 6.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ActcSocialSecurity {
    /// Employee social security tax: rate × wages up to the wage base.
    pub social_security_tax: Amount,
    /// Employee Medicare tax: rate × wages.
    pub medicare_tax: Amount,
    /// Additional Medicare Tax withheld (W-2 box 6 above the 1.45%).
    pub additional_medicare_withheld: Amount,
    /// Line 23: the three above (no self-employment or unreported-tip tax
    /// is modeled, so line 22 is zero).
    pub total: Amount,
    /// Line 24: the earned income credit. Not modeled, so zero.
    pub earned_income_credit: Amount,
    /// Line 25: total less the EIC, floored at zero.
    pub net: Amount,
}

/// The limit that decided the Additional Child Tax Credit.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ActcLimit {
    /// Nothing was left after tax, or every unused dollar was refunded.
    None,
    /// The per-child refundable portion (line 16b).
    RefundableCap,
    /// 15% of earned income over the threshold (line 20).
    EarnedIncome,
    /// Social security taxes less the EIC (line 25, three or more children).
    SocialSecurity,
}

impl ActcLimit {
    pub fn as_str(self) -> &'static str {
        match self {
            ActcLimit::None => "none",
            ActcLimit::RefundableCap => "refundable_cap",
            ActcLimit::EarnedIncome => "earned_income",
            ActcLimit::SocialSecurity => "social_security",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AdditionalMedicare {
    pub threshold: Amount,
    pub wages_over_threshold: Amount,
    pub rate: Rate,
    pub liability: Amount,
    pub withheld: Amount,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Niit {
    pub threshold: Amount,
    pub net_investment_income: Amount,
    pub magi_over_threshold: Amount,
    pub base: Amount,
    pub rate: Rate,
    pub liability: Amount,
}

/// The student-loan interest adjustment (§ 221): `paid` capped at the statutory
/// max, then linearly phased out over the MAGI band. `deductible` is what
/// reduces AGI. MFS is barred and forced to zero.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StudentLoanDeduction {
    pub paid: Amount,
    pub capped: Amount,
    pub magi: Amount,
    pub phaseout_start: Amount,
    pub phaseout_end: Amount,
    pub deductible: Amount,
    pub barred_mfs: bool,
}

/// Above-the-line adjustments to income (Schedule 1 Part II), in the order
/// their modified-AGI rules chain: the HSA deduction (line 13) is taken
/// first, the IRA deduction (line 20) keys on AGI before itself and before
/// student-loan interest (§ 219(g)(3)(A)), and student-loan interest (line
/// 21) keys on AGI after the IRA deduction (§ 221(b)(2)(C)).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Adjustments {
    pub hsa: HsaDeduction,
    /// Schedule 1 line 15: half the self-employment tax (§ 164(f)).
    pub self_employment_tax: Amount,
    /// `None` when the scenario carries no `ira` block.
    pub ira: Option<IraDeduction>,
    pub student_loan_interest: StudentLoanDeduction,
    pub total: Amount,
}

/// The scenario's structured `withholding_plan`, projected: the per-check
/// inputs echoed back plus the products the surfaces show ("8 checks ×
/// ($1,250.25 regular + $2,000.00 extra)"). Present on [`Payments`] only when
/// the scenario carries a plan.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PlannedWithholding {
    pub remaining_checks: u16,
    pub per_check_regular: Amount,
    pub per_check_extra: Amount,
    /// `remaining_checks × per_check_regular`.
    pub remaining_regular: Amount,
    /// `remaining_checks × per_check_extra`.
    pub remaining_extra: Amount,
    /// The whole projected remaining withholding (regular + extra).
    pub remaining_total: Amount,
    /// The `planned_additional_withholding` lump this plan superseded (zero
    /// when the scenario set no lump). Named in the
    /// `withholding_plan_overrides_lump` warning when positive.
    pub superseded_lump: Amount,
}

impl PlannedWithholding {
    /// The wire shape of this block — the ONE serializer behind both DTOs that
    /// publish it (`tax-estimate` and `tax-withholding`), owned beside the
    /// fields so a new field lands in every DTO or none. Deliberately the only
    /// place engine code touches JSON; the DTOs proper stay in the commands.
    pub fn json(&self) -> serde_json::Value {
        serde_json::json!({
            "remaining_checks": self.remaining_checks,
            "per_check_regular": self.per_check_regular.money(),
            "per_check_extra": self.per_check_extra.money(),
            "remaining_regular": self.remaining_regular.money(),
            "remaining_extra": self.remaining_extra.money(),
            "remaining_total": self.remaining_total.money(),
            "superseded_lump": self.superseded_lump.money(),
        })
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Payments {
    pub federal_withholding_ytd: Amount,
    /// The withholding still to come: the `withholding_plan` projection when
    /// the scenario carries one (superseding the lump), else the
    /// `planned_additional_withholding` lump itself.
    pub planned_additional_withholding: Amount,
    pub withholding_total: Amount,
    pub additional_medicare_withheld: Amount,
    /// Federal income tax withheld from dividends and interest (1099 box 4,
    /// backup withholding): 1040 line 25b, inside `withholding_credit`.
    pub backup_withholding: Amount,
    /// Federal income tax withheld from retirement distributions (Form
    /// 1099-R box 4): 1040 line 25b, inside `withholding_credit`.
    pub retirement_withholding: Amount,
    /// Everything treated as paid evenly through the year (§ 6654(g)).
    pub withholding_credit: Amount,
    pub estimated_payments_total: Amount,
    /// Withholding plus estimated payments — what the safe harbor credits.
    pub total: Amount,
    /// The refundable credits: the Additional Child Tax Credit (1040 line
    /// 28) and the refundable American Opportunity credit (line 29). Netted
    /// in `total_liability`, so NOT part of `total`; listed here because the
    /// return reports them as payments.
    pub refundable_credits: Amount,
    /// `total` + `refundable_credits`: 1040 line 33. The refund or balance
    /// due is this against `total_tax`, the same figure `balance` reaches as
    /// `total_liability − total`.
    pub total_with_refundable_credits: Amount,
    /// The structured plan behind `planned_additional_withholding`, when the
    /// scenario supplied one — so surfaces can show the regular/extra split.
    pub withholding_plan: Option<PlannedWithholding>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SafeHarborTarget {
    pub id: String,
    pub label: String,
    pub amount: Amount,
    pub available: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Installment {
    pub due: String,
    pub cumulative_required: Amount,
    pub cumulative_credited: Amount,
    /// `met` / `short` for a due date already past, `upcoming` otherwise.
    pub status: &'static str,
    /// Recommended 1040-ES payment on this date (whole dollars).
    pub pay: Amount,
}

/// The projected end-of-year withholding, decomposed into the parts a surface
/// can show side by side. Every row is § 6654(g)-even withholding; the rows sum
/// to `total`, which is the credit the safe-harbor math uses.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WithholdingOutlook {
    /// Federal income tax withheld to date (the machine-pulled past).
    pub ytd: Amount,
    /// Remaining regular withholding from the structured plan (zero without one).
    pub remaining_regular: Amount,
    /// Remaining elected-extra withholding from the plan (zero without one).
    pub remaining_extra: Amount,
    /// The unstructured `planned_additional_withholding` lump in force — zero
    /// when a `withholding_plan` superseded it.
    pub planned_lump: Amount,
    /// Employer-withheld Additional Medicare Tax — withholding too, and
    /// § 6654(g)-even like the rest.
    pub additional_medicare: Amount,
    /// Backup withholding from dividends and interest (1099 box 4) —
    /// withheld income tax, even like the rest.
    pub backup: Amount,
    /// Withholding from retirement distributions (Form 1099-R box 4) —
    /// wage withholding by § 3405(f)(1), even like the rest.
    pub retirement: Amount,
    /// The projected end-of-year withholding credit: the sum of every row.
    pub total: Amount,
}

/// The safe-harbor verdict, explained: the binding rule in prose-ready parts,
/// the projected year-end withholding and its split, what withholding alone
/// leaves uncovered, and the § 6654(g) timing note. The ENGINE owns every
/// sentence here — surfaces quote them verbatim rather than paraphrasing tax
/// rules (two copies of a rule drift; one already did).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SafeHarborExplain {
    /// Stable rule id a consumer can branch on: `prior_year_110`,
    /// `prior_year_100`, or `current_year_90` (derived from the params'
    /// percentages, so a changed statute renames it rather than lying).
    pub rule_id: String,
    /// The binding rule as one prose sentence, figures included.
    pub rule: String,
    /// The prior-year total tax the rule multiplies (Form 1040 line 24 less
    /// refundable credits — Form 2210 line 8), when
    /// the prior-year target binds.
    pub prior_year_tax: Option<Amount>,
    /// The prior-year AGI that selected the 100%-vs-110% multiplier.
    pub prior_year_agi: Option<Amount>,
    /// The multiplier that produced the floor (0.9, 1.0, or 1.1).
    pub multiplier: Rate,
    /// The binding floor — `required`, restated beside its explanation.
    pub floor: Amount,
    pub projected_withholding: WithholdingOutlook,
    /// What the floor still lacks counting WITHHOLDING alone (§ 6654(g)-even).
    /// Estimated payments — which bind to their dates — are excluded here, so
    /// this is the gap a withholding raise by Dec 31 would have to cover.
    pub shortfall_after_withholding: Amount,
    /// Closing the whole shortfall through payroll instead of vouchers: the
    /// per-check raise over the plan's remaining checks (whole dollars, rounded
    /// UP so the plan never lands under). Present only when the harbor is short
    /// and a `withholding_plan` supplies the check count.
    pub per_check_equivalent: Option<Amount>,
    /// The § 6654(g) even-spread rule and the two ways to close a gap.
    pub withholding_timing_note: String,
}

/// How the binding target was decided — captured at the point of decision (the
/// target selection in [`safe_harbor`]) so the explain prose is composed from
/// the SAME facts and can never re-derive or disagree with them: no string
/// keys, no `expect` on a far-away invariant, one place that knows the
/// high-income test.
enum Binding {
    /// The prior-year safe harbor binds: `multiplier × total_tax`.
    PriorYear {
        multiplier: Rate,
        /// Prior-year AGI exceeded the high-income threshold (the 110% case).
        high_income: bool,
        threshold: Amount,
        total_tax: Amount,
        agi: Amount,
    },
    /// The current-year target binds — or is the only one available.
    CurrentYear {
        multiplier: Rate,
        /// A prior-year target existed and simply cost more.
        had_prior: bool,
    },
}

impl Binding {
    fn id(&self) -> &'static str {
        match self {
            Binding::PriorYear { .. } => "prior_year",
            Binding::CurrentYear { .. } => "current_year",
        }
    }

    fn multiplier(&self) -> Rate {
        match self {
            Binding::PriorYear { multiplier, .. } | Binding::CurrentYear { multiplier, .. } => {
                *multiplier
            }
        }
    }
}

/// The rule id's numeric suffix: the multiplier as a percent, digits only
/// (`0.9` → `90`, `1.1` → `110`, `0.075` → `7_5`). Derived from the [`Rate`]
/// numerically — never through the human `percent()` formatter — so a display
/// change cannot silently rename the published id; only a changed statute does
/// (renames rather than lies).
fn rule_suffix(rate: Rate) -> String {
    let percent_millionths = rate.millionths() * 100;
    let whole = percent_millionths / 1_000_000;
    let frac = format!("{:06}", (percent_millionths % 1_000_000).abs());
    let frac = frac.trim_end_matches('0');
    if frac.is_empty() {
        format!("{whole}")
    } else {
        format!("{whole}_{frac}")
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SafeHarbor {
    pub targets: Vec<SafeHarborTarget>,
    pub binding_id: String,
    pub binding_label: String,
    pub required: Amount,
    pub projected_payments: Amount,
    pub shortfall: Amount,
    pub de_minimis_threshold: Amount,
    pub de_minimis_applies: bool,
    pub status: &'static str,
    pub prior_year_multiplier: Option<Rate>,
    pub schedule: Vec<Installment>,
    pub schedule_total: Amount,
    /// The verdict above, explained in engine-owned prose parts.
    pub explain: SafeHarborExplain,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Estimate {
    pub filing_status: FilingStatus,
    pub as_of: String,
    pub wages: Amount,
    /// 1040 line 1z: box-1 `wages` plus the taxable dependent care benefits
    /// (line 1e) — the earned income the ACTC, Form 2441 and the IRA
    /// compensation limit read.
    pub total_wages: Amount,
    pub interest: Amount,
    /// 1040 line 2a: reported, in no taxable figure.
    pub tax_exempt_interest: Amount,
    pub ordinary_dividends: Amount,
    pub qualified_dividends: Amount,
    pub schedule_e_net: Amount,
    /// The per-property worksheets behind `schedule_e_net` (the flat
    /// `schedule_e_net` catch-all is the remainder), carried so a surface can
    /// show each property's lines — and the owner-paid split — not just the
    /// one net figure.
    pub schedule_e: Vec<ScheduleEProperty>,
    /// Each business's Schedule C; `schedule_c.net` is in gross income
    /// (Schedule 1 line 3, 1040 line 8).
    pub schedule_c: ScheduleC,
    /// Schedule SE: in `total_tax` (Schedule 2 lines 4 and, through Form
    /// 8959 Part II, 11), and half of it in `adjustments`.
    pub schedule_se: ScheduleSe,
    /// § 199A: off taxable income (1040 line 13).
    pub qbi: QbiDeduction,
    pub capital: Capital,
    /// The § 469 passive-activity-loss treatment of `schedule_e_net`.
    pub passive: Passive,
    /// The net § 1231 ORDINARY loss (a positive magnitude; zero unless the
    /// year's § 1231 results net to a loss — Form 4797 line 7 below zero).
    /// Already inside `section_1231.ordinary`, which is what `gross_income`
    /// and the § 1411 base carry.
    pub section_1231_loss: Amount,
    /// Form 4797 Part I: the year's § 1231 results netted, the § 1231(c)
    /// lookback, and where the net landed.
    pub section_1231: Section1231,
    /// Each traditional IRA on the return with a conversion, a distribution
    /// or basis: its Form 8606 (or none, for a distribution with no basis)
    /// and its share of 1040 lines 4a and 4b. Taxpayer first.
    pub ira_8606: Vec<Form8606>,
    /// Total income before above-the-line adjustments.
    pub gross_income: Amount,
    pub adjustments: Adjustments,
    pub agi: Amount,
    pub deduction: Deduction,
    pub tax: TaxBreakdown,
    /// Form 6251 v0 (simplified) — see `estimate::amt` for exactly what is and
    /// isn't modeled. Its `amt` is included in `total_liability`.
    pub amt: AmtAnalysis,
    /// Schedule 3 line 1: the foreign tax paid and the credit taken for it
    /// (see `estimate::foreign_tax`).
    pub foreign_tax: ForeignTaxCredit,
    /// Form 2441 (and its Part III benefits exclusion); `None` when the
    /// scenario records no care expenses and no benefits.
    pub dependent_care: Option<DependentCare>,
    /// Form 8863; `None` when the scenario records no education expenses.
    pub education: Option<Education>,
    pub ctc: Ctc,
    pub additional_medicare: AdditionalMedicare,
    pub niit: Niit,
    /// Form 1040 line 24: tax after the nonrefundable credits, plus the
    /// surtaxes — before any refundable credit.
    pub total_tax: Amount,
    /// The year's net federal tax: `total_tax` less the refundable credits
    /// (the Additional Child Tax Credit and the refundable American
    /// Opportunity credit) — Form 2210's "current year tax" (line 4), which
    /// is what the safe harbor, the year comparisons and the rollover
    /// measure. Negative when the refundable credits exceed the tax.
    pub total_liability: Amount,
    /// `total_liability ÷ AGI` — the share of adjusted gross income going to
    /// federal tax (credits and surtaxes included). `None` when AGI is not
    /// positive (a rate "of" nothing has no meaning).
    pub effective_rate_agi: Option<Rate>,
    /// `total_liability ÷ taxable income` — the same liability measured
    /// against the post-deduction base. `None` when taxable income is zero.
    pub effective_rate_taxable: Option<Rate>,
    pub payments: Payments,
    /// Positive = balance due, negative = refund.
    pub balance: Amount,
    pub safe_harbor: SafeHarbor,
    /// The structured rental sale's outcome, when the scenario entered one.
    pub rental_sale: Option<SaleOutcome>,
    /// Depreciation computed from the worksheets' recorded assets — the
    /// schedule behind each computed `depreciation` line and the sale's
    /// accumulated figure. Empty when no worksheet records assets.
    pub depreciation: DepreciationSchedule,
    /// Form 2210 Schedule AI beside the regular installments, with the
    /// penalty under each. The engine itself never fills it — it is the
    /// year's estimate run again once per Schedule AI column, so only the
    /// surfaces that report it pay for it ([`super::annualized::attach`],
    /// called by `estimate::analyses`). `None` means not computed.
    pub annualized: Option<super::annualized::Annualized>,
    pub warnings: Vec<Warning>,
}

/// The balances one year's return closes with — what the next year opens
/// with. The one projection of an engine run into the next year: the year
/// rollover writes it (as `rollover::EngineCarry`) and `--sale-compare`
/// rolls the held return's into the later close.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ClosingBalances {
    /// `capital.short_term_carryforward_to_next_year`.
    pub short_term_loss: Amount,
    /// `capital.long_term_carryforward_to_next_year`.
    pub long_term_loss: Amount,
    /// `passive.suspended_carryforward`.
    pub passive_loss: Amount,
    /// `total_liability` — the year's net tax (1040 line 24 less the
    /// refundable credit), what Form 2210 line 8 asks of the prior year.
    pub total_liability: Amount,
    /// `agi`.
    pub agi: Amount,
    /// `section_1231.losses_to_next_year`: the § 1231(c) lookback ledger,
    /// keyed `ty<YYYY>` as the scenario spells it.
    pub section_1231_losses: BTreeMap<String, Amount>,
    /// Form 8606 line 14 for each IRA the return computed one for: the basis
    /// the next year's line 2 opens with (`ira.<owner>.basis_carryforward`).
    /// An IRA the return does not carry (the spouse's on a separate return)
    /// is absent, not zero.
    pub ira_basis: Vec<(IraOwner, Amount)>,
}

impl ClosingBalances {
    /// The closing balances of one engine run.
    pub fn of(e: &Estimate) -> Self {
        ClosingBalances {
            short_term_loss: e.capital.short_term_carryforward_to_next_year,
            long_term_loss: e.capital.long_term_carryforward_to_next_year,
            passive_loss: e.passive.suspended_carryforward,
            total_liability: e.total_liability,
            agi: e.agi,
            section_1231_losses: e.section_1231.next_year_ledger(),
            ira_basis: e
                .ira_8606
                .iter()
                .map(|f| (f.owner, f.basis_to_next_year()))
                .collect(),
        }
    }

    /// A carryforward balance's closing amount.
    pub fn amount(&self, carryforward: Carryforward) -> Amount {
        match carryforward {
            Carryforward::ShortTerm => self.short_term_loss,
            Carryforward::LongTerm => self.long_term_loss,
            Carryforward::Passive => self.passive_loss,
        }
    }
}

/// The scalar loss balances one year's return carries into the next. A
/// closed set: every consumer iterates [`Carryforward::ALL`] and matches
/// exhaustively, so a new balance is a compile error wherever it must be
/// handled.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Carryforward {
    ShortTerm,
    LongTerm,
    Passive,
}

impl Carryforward {
    pub const ALL: [Carryforward; 3] = [
        Carryforward::ShortTerm,
        Carryforward::LongTerm,
        Carryforward::Passive,
    ];

    /// The scenario field the balance opens the next year in.
    pub fn scenario_key(self) -> &'static str {
        match self {
            Carryforward::ShortTerm => "short_term_loss_carryforward",
            Carryforward::LongTerm => "long_term_loss_carryforward",
            Carryforward::Passive => "passive_loss_carryforward",
        }
    }

    /// The balance in prose.
    pub fn label(self) -> &'static str {
        match self {
            Carryforward::ShortTerm => "short-term capital loss",
            Carryforward::LongTerm => "long-term capital loss",
            Carryforward::Passive => "suspended passive loss",
        }
    }

    /// The estimate field the closing balance is read from.
    pub fn engine_path(self) -> &'static str {
        match self {
            Carryforward::ShortTerm => "capital.short_term_carryforward_to_next_year",
            Carryforward::LongTerm => "capital.long_term_carryforward_to_next_year",
            Carryforward::Passive => "passive.suspended_carryforward",
        }
    }

    /// The form line the filed return carries it on.
    pub fn form(self) -> &'static str {
        match self {
            Carryforward::ShortTerm => "Schedule D line 6 (the Capital Loss Carryover Worksheet)",
            Carryforward::LongTerm => "Schedule D line 14 (the Capital Loss Carryover Worksheet)",
            Carryforward::Passive => "Form 8582 (the unallowed loss carried to the next year)",
        }
    }

    /// The scenario figure the balance opens.
    pub fn field_mut(self, figures: &mut HouseholdFigures) -> &mut Amount {
        match self {
            Carryforward::ShortTerm => &mut figures.short_term_loss_carryforward,
            Carryforward::LongTerm => &mut figures.long_term_loss_carryforward,
            Carryforward::Passive => &mut figures.passive_loss_carryforward,
        }
    }
}

impl Estimate {
    /// Form 2441 line 26 → 1040 line 1e: dependent care benefits over what
    /// is excludable, taxed as wages.
    pub fn taxable_care_benefits(&self) -> Amount {
        self.dependent_care
            .as_ref()
            .and_then(|d| d.benefits.as_ref())
            .map_or(Amount::ZERO, |b| b.taxable)
    }

    /// Schedule 3 line 2: the child and dependent care credit.
    pub fn care_credit(&self) -> Amount {
        self.dependent_care
            .as_ref()
            .map_or(Amount::ZERO, |d| d.credit)
    }

    /// Schedule 3 line 3: the nonrefundable education credits.
    pub fn education_credit(&self) -> Amount {
        self.education
            .as_ref()
            .map_or(Amount::ZERO, |e| e.nonrefundable)
    }

    /// Schedule 3 line 1: the foreign tax credit.
    pub fn foreign_tax_credit(&self) -> Amount {
        self.foreign_tax.credit
    }

    /// Schedule 3 line 8 → 1040 line 20: the nonrefundable credits other
    /// than the CTC — the foreign tax credit, the care credit and the
    /// education credits.
    pub fn other_nonrefundable_credits(&self) -> Amount {
        self.foreign_tax_credit() + self.care_credit() + self.education_credit()
    }

    /// 1040 line 4a: every IRA conversion and distribution on the return —
    /// `None` when there is none, or when each is fully taxable with no
    /// Form 8606 behind it (the 1040 instructions put those on line 4b
    /// alone). A Form 8606 on either spouse puts the total on 4a ("More than
    /// one distribution").
    pub fn ira_distributions(&self) -> Option<Amount> {
        self.ira_8606
            .iter()
            .any(Form8606::files)
            .then(|| self.ira_8606.iter().map(Form8606::gross).sum())
    }

    /// 1040 line 4b: the taxable IRA conversions and distributions.
    pub fn ira_taxable(&self) -> Amount {
        self.ira_8606.iter().map(|f| f.taxable).sum()
    }

    /// 1040 line 29: the refundable American Opportunity credit.
    pub fn refundable_aotc(&self) -> Amount {
        self.education
            .as_ref()
            .map_or(Amount::ZERO, |e| e.aotc_refundable)
    }

    pub fn balance_kind(&self) -> &'static str {
        if self.balance.is_negative() {
            "refund"
        } else {
            "due"
        }
    }
}

/// Run the engine for the scenario's own filing status, over its *effective*
/// figures — which, for a `filing_split` scenario that left its top-level figures
/// empty, are the two spouses combined (see [`Scenario::effective_figures`]), so
/// a split-only file reports the real household rather than $0.
pub fn compute(params: &Params, scenario: &Scenario, as_of: &str) -> Estimate {
    let figures = scenario.effective_figures();
    compute_as(params, &figures, scenario.filing_status, as_of)
}

/// Which filing path costs less. A closed set the compiler can check
/// exhaustively — the crate idiom (cf. [`DeductionKind`], `FilingStatus`) for a
/// domain choice, rather than a bare string a renderer must catch-all over.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Cheaper {
    Mfj,
    Mfs,
    Equal,
}

impl Cheaper {
    pub fn as_str(self) -> &'static str {
        match self {
            Cheaper::Mfj => "mfj",
            Cheaper::Mfs => "mfs",
            Cheaper::Equal => "equal",
        }
    }

    /// The verdict from `separate − joint`: positive → joint is cheaper.
    pub fn from_delta(separate_minus_joint: Amount) -> Cheaper {
        if separate_minus_joint.is_positive() {
            Cheaper::Mfj
        } else if separate_minus_joint.is_negative() {
            Cheaper::Mfs
        } else {
            Cheaper::Equal
        }
    }
}

/// The verdict of an MFJ-vs-MFS comparison: the two separate returns summed,
/// how that compares to the joint return, and which wins. Lives in the engine
/// (not the command shell) so the judgement is unit-testable in isolation.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SplitComparison {
    /// Spouse A + spouse B total liability, filing separately.
    pub mfs_combined: Amount,
    /// `mfs_combined - mfj`. Positive → filing jointly costs less.
    pub delta: Amount,
    pub cheaper: Cheaper,
}

impl SplitComparison {
    /// Compare a joint return against the two separate returns on total tax.
    pub fn of(mfj: &Estimate, mfs_a: &Estimate, mfs_b: &Estimate) -> SplitComparison {
        let mfs_combined = mfs_a.total_liability + mfs_b.total_liability;
        let delta = mfs_combined - mfj.total_liability;
        SplitComparison {
            mfs_combined,
            delta,
            cheaper: Cheaper::from_delta(delta),
        }
    }
}

/// A joint-return figure on which two representations of the same household can
/// disagree. A closed set with `as_str()` — the same idiom as [`Cheaper`], so a
/// consumer (the DTO, a `--json` client, the GUI) can branch on it rather than
/// string-match a sentence.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DivergentFigure {
    Agi,
    TaxableIncome,
    TaxBeforeCredits,
    TotalTax,
}

impl DivergentFigure {
    /// Machine-readable tag for the DTO.
    pub fn as_str(self) -> &'static str {
        match self {
            DivergentFigure::Agi => "agi",
            DivergentFigure::TaxableIncome => "taxable_income",
            DivergentFigure::TaxBeforeCredits => "tax_before_credits",
            DivergentFigure::TotalTax => "total_tax",
        }
    }

    /// Human label for the prose caveat.
    pub fn label(self) -> &'static str {
        match self {
            DivergentFigure::Agi => "AGI",
            DivergentFigure::TaxableIncome => "taxable income",
            DivergentFigure::TaxBeforeCredits => "tax before credits",
            DivergentFigure::TotalTax => "total tax",
        }
    }
}

/// The joint-return figures on which a `filing_split`'s combined MFJ disagrees
/// with the scenario's own top-level figures — i.e. the two ways the one
/// scenario represents the household would report different joint numbers. Empty
/// means they agree (offsetting input differences that net to the same return
/// deliberately do not appear). A free function, not a method: it compares two
/// same-status `Estimate`s and touches no [`SplitComparison`] data. Engine-owned
/// so the set of compared figures is unit-testable, not buried in the shell.
pub fn divergences(top_level_mfj: &Estimate, split_mfj: &Estimate) -> Vec<DivergentFigure> {
    let mut differ = Vec::new();
    if top_level_mfj.agi != split_mfj.agi {
        differ.push(DivergentFigure::Agi);
    }
    if top_level_mfj.tax.taxable_income != split_mfj.tax.taxable_income {
        differ.push(DivergentFigure::TaxableIncome);
    }
    if top_level_mfj.tax.before_credits != split_mfj.tax.before_credits {
        differ.push(DivergentFigure::TaxBeforeCredits);
    }
    if top_level_mfj.total_liability != split_mfj.total_liability {
        differ.push(DivergentFigure::TotalTax);
    }
    differ
}

/// Run the engine under a specified filing status — the same scenario figures
/// with the status-dependent parameters swapped. This is what `--compare`
/// uses; it does **not** split income between spouses.
pub fn compute_as(
    params: &Params,
    figures: &HouseholdFigures,
    status: FilingStatus,
    as_of: &str,
) -> Estimate {
    let mut warn = Warnings::default();

    // Hand-entered `unlinked_*` income (a spouse's legally-unreachable
    // accounts) folds into the base figures FIRST — before the rental sale and
    // everything downstream — so machine-fed and hand-fed income compose into
    // one household figure set. Pure sums; no judgement, no warning needed.
    let figures = &with_additional(figures);
    // Form 2441 Part III: dependent care benefits over what is excludable
    // are wages (1040 line 1e) — income, so before anything sums income.
    let care_benefits = super::credits::care_benefits(params, figures, status);
    let taxable_care_benefits = care_benefits.as_ref().map_or(Amount::ZERO, |b| b.taxable);
    let total_wages = figures.wages + taxable_care_benefits;
    // Depreciation computed from each worksheet's recorded assets (Pub 946
    // Table A-6) lands on its `depreciation` line before anything reads the
    // worksheets — unless a hand override sits there. The rental sale reads
    // the same schedule for its proration and accumulated depreciation.
    let depreciation = super::depreciation::schedule(params.tax_year, figures);
    let figures = &super::depreciation::apply(figures, &depreciation);
    depreciation_warnings(&depreciation, &mut warn);
    // A structured rental sale folds its computed § 1001 gain into the long-term
    // class BEFORE anything else runs, so every downstream consumer (capital,
    // NIIT, the MAGI proxies) sees one consistent set of figures.
    let (figures, rental_sale) = with_rental_sale(figures, &depreciation, &mut warn);
    // Form 4797 Part I: the sale's § 1231 result nets with the year's other
    // § 1231 items. A net GAIN (after the § 1231(c) lookback) folds into the
    // long-term class here; the ordinary result — a lookback recapture, or a
    // net LOSS — comes off gross income (and the § 1411 base) directly,
    // outside both the capital netting and the § 469 limit.
    let (figures, section_1231) =
        super::form_4797::net(params.tax_year, figures, rental_sale.as_ref(), &mut warn);
    let figures = &figures;
    // Schedule C: each business's profit or loss from its ledger — 1040
    // line 8, nonpassive income (the owner is taken to materially
    // participate, with the money at risk; `schedule_c_warnings` says so).
    let schedule_c = super::schedule_c::compute(
        &figures.businesses,
        i64::from(params.tax_year),
        &super::equipment::Context {
            status,
            wages: figures.wages,
            section_179: &params.section_179.value,
        },
    );
    schedule_c_warnings(&schedule_c, status, &mut warn);
    if schedule_c.equipment.section_179.is_some() {
        warn.note_pending("section_179", &params.section_179);
    }
    let schedule_se = schedule_se(params, figures, status, &schedule_c, &mut warn);
    // The adjustments taken before every modified AGI the engine keys on:
    // the HSA deduction and half the self-employment tax (§ 164(f)). Neither
    // is added back by § 469(i)(3)(F), § 219(g)(3)(A) or § 221(b)(2)(C).
    let section_1231_ordinary = section_1231.ordinary;
    let section_1231_loss = (-section_1231_ordinary).clamp_low();
    // § 469(g) applies only to a fully-taxable sale to an unrelated party; a
    // related-party sale keeps the losses suspended even though the property
    // was disposed of.
    let disposition_releases = figures.rental_disposed
        && rental_sale
            .as_ref()
            .is_none_or(|s| s.releases_passive_losses);

    let capital = net_capital(params, figures, status, &mut warn);
    // The HSA deduction depends on no income figure, and the § 469 allowance
    // MAGI below is taken after it (§ 469(i)(3)(F) does not add it back), so
    // it is computed first.
    let hsa = retirement::hsa_deduction(figures, status, &params.hsa_limits.value, &mut warn);
    if hsa.direct.is_positive() {
        warn.note_pending("hsa_limits", &params.hsa_limits);
    }
    let early_adjustments = hsa.deductible + schedule_se.deduction;
    // Form 8606, first pass: the taxable IRA conversions and distributions
    // every MAGI before the IRA deduction counts (Pub 590-B Worksheet 1-1
    // where the contribution may not be fully deductible — see
    // `estimate::form_8606`). Whether it may not be is read against the
    // § 219(g) MAGI without any IRA income — a floor, since that income only
    // raises the MAGI (and shrinks the § 469 allowance).
    let ira_magi_floor = if figures.ira.is_some() {
        let passive_floor = passive_aggregate(
            params,
            figures,
            status,
            &capital,
            section_1231_ordinary,
            taxable_care_benefits,
            Amount::ZERO,
            schedule_c.net,
            disposition_releases,
            early_adjustments,
        );
        nonpassive_income(
            figures,
            &capital,
            section_1231_ordinary,
            taxable_care_benefits,
            Amount::ZERO,
            schedule_c.net,
        ) + passive_floor.agi_component()
            - early_adjustments
    } else {
        Amount::ZERO
    };
    let ira_pending = form_8606::prepare(
        figures,
        status,
        total_wages,
        ira_magi_floor,
        &params.ira.value,
        params.tax_year,
        &mut warn,
    );
    // The taxable IRA income the MAGIs before the IRA deduction count.
    let ira_income_in_magi = ira_pending.magi_income();
    // The § 469 passive limit runs before AGI: a suspended rental loss must not
    // reach gross income. Its allowance MAGI (income excluding the passive loss)
    // is computed inside `passive_loss` from the same `nonpassive_income` base, so
    // it cannot drift from the sum here.
    let passive_limit = |ira_income: Amount| {
        passive_loss(
            params,
            figures,
            status,
            &capital,
            section_1231_ordinary,
            taxable_care_benefits,
            ira_income,
            schedule_c.net,
            disposition_releases,
            early_adjustments,
        )
    };
    let gross_with = |ira_income: Amount, passive: &Passive| {
        nonpassive_income(
            figures,
            &capital,
            section_1231_ordinary,
            taxable_care_benefits,
            ira_income,
            schedule_c.net,
        ) + passive.agi_component()
    };
    let mut passive = passive_limit(ira_income_in_magi);

    // The IRA deduction keys on § 219(g)(3)(A) MAGI — gross income less the
    // HSA deduction — and the Roth limit on that less the conversion income
    // (§ 408A(c)(3)(B)(i)). Form 8606's second pass then takes line 1 from
    // it.
    let ira = retirement::ira_deduction(
        figures,
        status,
        gross_with(ira_income_in_magi, &passive) - early_adjustments,
        ira_pending.conversion_income(),
        total_wages,
        &params.ira.value,
        &mut warn,
    );
    if ira.is_some() {
        warn.note_pending("ira", &params.ira);
    }
    let ira_8606 = form_8606::complete(&ira_pending, ira.as_ref(), &mut warn);
    // Tax withheld from a retirement distribution is a payment; the
    // distribution is income. A payment with no distribution on the
    // return counts the one without the other.
    if figures.retirement_withholding.is_positive()
        && !ira_8606.iter().any(|f| f.gross().is_positive())
    {
        warn.push(
            "retirement_withholding_without_distribution",
            format!(
                "{} of federal income tax withheld from a retirement distribution \
                 (`retirement_withholding`, Form 1099-R box 4) is counted as a payment, but \
                 the scenario records no IRA distribution or conversion, so the \
                 distribution's taxable amount (1099-R box 2a) is in no income figure and the \
                 balance is understated by the tax on it. Record a traditional, SEP or SIMPLE \
                 IRA's distribution in `ira.<owner>.distributions` (a conversion in \
                 `conversions`); a Roth IRA's and a workplace plan's distributions (1040 \
                 lines 4 and 5) are not modeled",
                figures.retirement_withholding.money()
            ),
        );
    }
    // 1040 line 4b. It differs from the first pass's figure only where
    // Worksheet 1-1 set the deduction's MAGI and Form 8606 then ran in full;
    // the deduction stays as the worksheet set it, but the § 469(i)
    // allowance counts the taxable IRA income on the return
    // (§ 469(i)(3)(F) leaves out only the § 219 deduction), so the passive
    // limit runs again on it.
    let ira_taxable: Amount = ira_8606.iter().map(|f| f.taxable).sum();
    if ira_taxable != ira_income_in_magi {
        passive = passive_limit(ira_taxable);
    }
    let gross_income = gross_with(ira_taxable, &passive);

    // Above-the-line adjustments reduce gross income to AGI. Each MAGI is
    // gross income less the adjustments its rule takes first (the exclusions
    // the MAGI definitions add back — foreign earned income, savings-bond
    // interest, adoption benefits — are not modeled).
    let adjustments = adjustments(
        params,
        figures,
        status,
        gross_income,
        hsa,
        schedule_se.deduction,
        ira,
        &mut warn,
    );
    // AGI can be negative (an NOL from large losses) — do not clamp; the
    // adjustment simply reduces it further, as the above-the-line rules allow.
    let agi = gross_income - adjustments.total;

    let deduction = deduction(params, figures, status, agi, &mut warn);
    // § 199A on every Schedule C, from taxable income before it (1040 line
    // 13 comes off line 11 less line 12).
    let qbi = super::qbi::compute(
        &schedule_c,
        &schedule_se,
        &figures
            .businesses
            .iter()
            .map(|b| b.sstb)
            .collect::<Vec<_>>(),
        &super::qbi::Inputs {
            params: &params.qbi.value,
            status,
            year: i64::from(params.tax_year),
            taxable_income: agi - deduction.amount,
            net_capital_gain: figures.qualified_dividends + capital.preferential_component,
        },
    );
    qbi_warnings(&qbi, &mut warn);
    if qbi.deduction.is_positive() {
        warn.note_pending("qbi", &params.qbi);
    }
    // The unrecaptured § 1250 slice left after the Form 4797 netting and the
    // lookback gets its own treatment in the worksheet below; without a sale
    // the slice is zero and nothing changes.
    let unrecaptured_1250 = section_1231.unrecaptured_1250;
    let tax = tax(
        params,
        figures,
        status,
        &capital,
        agi,
        &deduction,
        qbi.deduction,
        unrecaptured_1250,
    );
    // Form 6251 (simplified) — the AMT rides on top of the regular tax and,
    // per the 1040's ordering (line 17 before line 19), raises the ceiling the
    // CTC can be used against. The engine owns the addback judgement (it owns
    // `Deduction`); the amt module sees only plain figures.
    let amt_addback = match deduction.chosen {
        DeductionKind::Standard => deduction.amount,
        DeductionKind::Itemized => deduction.itemized.salt_deductible,
    };
    let amt = compute_amt(
        params,
        status,
        &AmtInputs {
            taxable_income: tax.taxable_income,
            addback: amt_addback,
            private_activity_bond_interest: figures.private_activity_bond_interest,
            preferential_income: tax.preferential_income,
            preferential_tax: tax.preferential_tax + tax.unrecaptured_1250_tax,
            regular_before_credits: tax.before_credits,
        },
    );
    if figures.private_activity_bond_interest > figures.tax_exempt_interest {
        warn.push(
            "private_activity_exceeds_exempt",
            format!(
                "`private_activity_bond_interest` ({}) is more than `tax_exempt_interest` \
                 ({}): private activity bond interest is part of the tax-exempt interest \
                 (1099-INT box 9 within box 8, 1099-DIV box 13 within box 12), so one of \
                 the two figures is wrong. AMTI adds the figure as stated",
                figures.private_activity_bond_interest.money(),
                figures.tax_exempt_interest.money()
            ),
        );
    }
    // Schedule 3 line 1, the first nonrefundable credit: the foreign tax
    // credit under the § 904(j) election, against the regular tax (Form
    // 1116 instructions, line 20: 1040 line 16). It leaves the AMT as it
    // is (see `estimate::amt`).
    let foreign_tax = super::foreign_tax::credit(
        figures.foreign_tax_paid,
        *params.foreign_tax_credit.value.de_minimis.get(status),
        tax.before_credits,
    );
    if let Some(sentence) = foreign_tax.sentence() {
        warn.note_pending("foreign_tax_credit", &params.foreign_tax_credit);
        let code = match foreign_tax.path {
            super::foreign_tax::Path::NeedsForm1116 => "foreign_tax_credit_needs_form_1116",
            _ => "foreign_tax_credit",
        };
        warn.push(code, sentence);
    }
    // The other nonrefundable credits in their worksheets' order: Form 2441
    // against 1040 line 18 (tax plus AMT) less Schedule 3 line 1, Form 8863
    // against what those left, and the CTC against what all three left
    // (Schedule 8812 Credit Limit Worksheet A subtracts Schedule 3 lines 1
    // through 3).
    let line_18 = (tax.before_credits + amt.amt).clamp_low();
    let after_foreign = line_18 - foreign_tax.credit;
    let dependent_care = super::credits::dependent_care(
        params,
        figures,
        status,
        agi,
        care_benefits.as_ref(),
        total_wages,
        after_foreign,
        &mut warn,
    );
    let care_credit = dependent_care.as_ref().map_or(Amount::ZERO, |d| d.credit);
    let education = super::credits::education(
        params,
        figures,
        status,
        agi,
        after_foreign - care_credit,
        &mut warn,
    );
    let education_nonrefundable = education.as_ref().map_or(Amount::ZERO, |e| e.nonrefundable);
    let aotc_refundable = education
        .as_ref()
        .map_or(Amount::ZERO, |e| e.aotc_refundable);
    let ctc = ctc(
        params,
        figures,
        status,
        agi,
        after_foreign - care_credit - education_nonrefundable,
        total_wages,
        &mut warn,
    );
    // The rate tables and credits, named when pending by the same rule as the
    // deduction's: only when they moved a number on this run. (A projected
    // year such as TY2027 carries all four as `pending` until its Rev. Proc.)
    if tax.taxable_income.is_positive() {
        warn.note_pending("ordinary_brackets", &params.ordinary_brackets);
    }
    if tax.preferential_income.is_positive() {
        warn.note_pending("capital_gain_breakpoints", &params.capital_gain_breakpoints);
    }
    if amt.amt.is_positive() {
        warn.note_pending("amt", &params.amt);
    }
    if figures.dependents_ctc > 0 {
        warn.note_pending("child_tax_credit", &params.child_tax_credit);
    }
    let additional_medicare = additional_medicare(params, figures, status, &mut warn);
    let niit = niit(
        params,
        figures,
        status,
        &capital,
        &passive,
        section_1231_ordinary,
        agi,
    );

    let total_tax = tax.before_credits + amt.amt
        - foreign_tax.credit
        - care_credit
        - education_nonrefundable
        - ctc.allowed
        + additional_medicare.liability
        + schedule_se.tax
        + schedule_se.additional_medicare.tax
        + niit.liability;
    let refundable_credits = ctc.additional.amount + aotc_refundable;
    let total_liability = total_tax - refundable_credits;

    // The structured withholding plan projects the rest-of-year withholding
    // (checks × (regular + extra)) and SUPERSEDES the unstructured lump — two
    // statements of the same future are never added. Setting both is legal but
    // warned, naming both figures so the stale one gets removed.
    let withholding_plan = figures.withholding_plan.as_ref().map(|plan| {
        if figures.planned_additional_withholding.is_positive() {
            warn.push(
                "withholding_plan_overrides_lump",
                format!(
                    "the scenario sets BOTH a withholding_plan — {} remaining checks × \
                     ({} regular + {} extra) = {} — and a planned_additional_withholding \
                     lump of {}; they are two statements of the same future withholding, \
                     so the structured plan supersedes the lump (nothing is added twice). \
                     Remove planned_additional_withholding once the plan is right",
                    plan.remaining_checks,
                    plan.per_check_regular,
                    plan.per_check_extra,
                    plan.remaining_total(),
                    figures.planned_additional_withholding
                ),
            );
        }
        PlannedWithholding {
            remaining_checks: plan.remaining_checks,
            per_check_regular: plan.per_check_regular,
            per_check_extra: plan.per_check_extra,
            remaining_regular: plan.remaining_regular(),
            remaining_extra: plan.remaining_extra(),
            remaining_total: plan.remaining_total(),
            superseded_lump: figures.planned_additional_withholding,
        }
    });
    let withholding_total = figures.withholding_total();
    // Backup withholding is withheld income tax (§ 31(c), § 3406), and so is
    // a retirement distribution's (§ 3405, treated as wage withholding by
    // § 3405(f)(1); both chapter 24, credited by § 31(a)): each is treated
    // as paid evenly through the year like the W-2's (§ 6654(g)(1)).
    let withholding_credit = withholding_total
        + figures.additional_medicare_withheld
        + figures.backup_withholding
        + figures.retirement_withholding;
    let estimated_payments_total = figures.estimated_payments_total();
    let payments = Payments {
        federal_withholding_ytd: figures.federal_withholding_ytd,
        planned_additional_withholding: figures.planned_future_withholding(),
        withholding_total,
        additional_medicare_withheld: figures.additional_medicare_withheld,
        backup_withholding: figures.backup_withholding,
        retirement_withholding: figures.retirement_withholding,
        withholding_credit,
        estimated_payments_total,
        total: withholding_credit + estimated_payments_total,
        refundable_credits,
        total_with_refundable_credits: withholding_credit
            + estimated_payments_total
            + refundable_credits,
        withholding_plan,
    };
    let balance = total_liability - payments.total;

    let safe_harbor = safe_harbor(
        params,
        figures,
        status,
        total_liability,
        &payments,
        as_of,
        &mut warn,
    );

    scope_warnings(
        params, figures, status, &capital, &passive, &deduction, &tax, &ctc, &amt, &mut warn,
    );

    Estimate {
        filing_status: status,
        as_of: as_of.to_string(),
        wages: figures.wages,
        total_wages,
        interest: figures.interest,
        tax_exempt_interest: figures.tax_exempt_interest,
        ordinary_dividends: figures.ordinary_dividends,
        qualified_dividends: figures.qualified_dividends,
        schedule_e_net: figures.schedule_e_net_effective(),
        schedule_e: figures.schedule_e.clone(),
        schedule_c,
        schedule_se,
        qbi,
        capital,
        passive,
        section_1231_loss,
        section_1231,
        ira_8606,
        gross_income,
        adjustments,
        agi,
        deduction,
        amt,
        foreign_tax,
        dependent_care,
        education,
        ctc,
        additional_medicare,
        niit,
        total_tax,
        total_liability,
        effective_rate_agi: Rate::ratio(total_liability, agi),
        effective_rate_taxable: Rate::ratio(total_liability, tax.taxable_income),
        tax,
        payments,
        balance,
        safe_harbor,
        rental_sale,
        depreciation,
        annualized: None,
        warnings: warn.0,
    }
}

/// What the Schedule C computation assumed or left out, named per business.
/// Schedule SE for the return, and the warning when a person's Social
/// Security wages are assumed where they could change the tax.
fn schedule_se(
    params: &Params,
    figures: &HouseholdFigures,
    status: FilingStatus,
    c: &ScheduleC,
    warn: &mut Warnings,
) -> ScheduleSe {
    let joint = status == FilingStatus::Mfj;
    let a = &params.additional_medicare_tax.value;
    let se = super::schedule_se::compute(
        c,
        &super::schedule_se::Inputs {
            fica: &params.fica.value,
            social_security_wages: [
                (BusinessOwner::Taxpayer, figures.social_security_wages),
                (BusinessOwner::Spouse, figures.spouse_social_security_wages),
            ],
            // One earner: the box-1 wages are the filer's. Joint: whose they
            // are is unknown, and zero leaves the most wage base to tax.
            default_wages: [
                (
                    BusinessOwner::Taxpayer,
                    if joint { Amount::ZERO } else { figures.wages },
                ),
                (BusinessOwner::Spouse, Amount::ZERO),
            ],
            additional_medicare_threshold: *a.threshold.get(status),
            medicare_wages: figures.wages,
            additional_medicare_rate: a.rate,
        },
    );
    let base = params.fica.value.social_security_wage_base.value;
    for p in &se.people {
        // The assumption matters only when wages and self-employment income
        // together could reach the wage base.
        if p.wages_assumed
            && p.self_employment_income.is_positive()
            && figures.wages + p.self_employment_income > base
        {
            warn.push_joined(
                "self_employment_wages_assumed",
                format!(
                    "the {}'s Social Security wages (W-2 boxes 3 and 7) are not recorded, so \
                     Schedule SE assumes {} of them; with {} of self-employment income the \
                     {} wage base could be reached. Record `{}`",
                    p.owner.as_str(),
                    p.social_security_wages.money(),
                    p.self_employment_income.money(),
                    base.money(),
                    match p.owner {
                        BusinessOwner::Taxpayer => "social_security_wages",
                        BusinessOwner::Spouse => "spouse_social_security_wages",
                    }
                ),
            );
        }
    }
    if se.tax.is_positive() {
        warn.note_pending("fica", &params.fica);
    }
    if se.additional_medicare.tax.is_positive() {
        warn.note_pending("additional_medicare_tax", &params.additional_medicare_tax);
    }
    se
}

/// A net business loss for § 199A carries to next year, which the engine
/// does not read back in.
fn qbi_warnings(q: &QbiDeduction, warn: &mut Warnings) {
    if q.loss_carryforward.is_positive() {
        warn.push(
            "qbi_loss_carryforward",
            format!(
                "the businesses' qualified business income nets to a loss of {}: no § 199A \
                 deduction this year, and the loss reduces next year's (§ 199A(c)(2)), which \
                 the estimate does not carry",
                q.loss_carryforward.money()
            ),
        );
    }
}

fn schedule_c_warnings(c: &ScheduleC, status: FilingStatus, warn: &mut Warnings) {
    for (code, message) in &c.equipment.warnings {
        warn.push_joined(code, message.clone());
    }
    for b in &c.businesses {
        let who = if b.name.is_empty() {
            format!("businesses[{}]", b.index)
        } else {
            format!("businesses[{}] ({})", b.index, b.name)
        };
        if b.net_profit.is_negative() {
            warn.push_joined(
                "business_loss_assumed_deductible",
                format!(
                    "{who}: its Schedule C loss of {} is deducted against other income, which \
                     assumes the owner materially participates (§ 469(h)), has the money at \
                     risk (§ 465) and runs it for profit (§ 183); a loss over the § 461(l) \
                     excess business loss threshold would carry forward instead, which is \
                     not modeled",
                    (-b.net_profit).money()
                ),
            );
        }
        if !b.begun {
            if let Some(s) = &b.startup {
                warn.push_joined(
                    "business_not_begun",
                    format!(
                        "{who}: {} of start-up costs wait for the business to begin (§ 195): \
                         nothing is deducted for them this year. Record `began` once it \
                         opens",
                        s.pool.money()
                    ),
                );
            }
        }
        let later = b
            .costs
            .iter()
            .filter(|t| t.treatment == Treatment::LaterYear)
            .count();
        if later > 0 {
            warn.push_joined(
                "business_costs_after_year",
                format!(
                    "{who}: {later} cost(s) dated after this tax year are kept in the ledger \
                     but not deducted"
                ),
            );
        }
        // Reg. § 1.263(a)-5(d)(3): formation costs of an operating business
        // are de minimis (deductible) only while they total $5,000 or less.
        let formation: Amount = b
            .costs
            .iter()
            .filter(|t| {
                t.treatment == Treatment::Expense && t.category == CostCategory::Organizational
            })
            .map(|t| t.deductible)
            .sum();
        if formation > Amount::from_cents(500_000) {
            warn.push_joined(
                "business_formation_costs_over_de_minimis",
                format!(
                    "{who}: {} of organizational costs paid after the business began is \
                     deducted as other expenses, but formation costs over $5,000 in total \
                     must be capitalized (Treas. Reg. § 1.263(a)-5(a)(6), (d)(3)), which \
                     is not modeled",
                    formation.money()
                ),
            );
        }
        if b.owner == BusinessOwner::Spouse && status != FilingStatus::Mfj {
            warn.push_joined(
                "business_spouse_owner_not_joint",
                format!(
                    "{who} is the spouse's business, but the return is not a joint one: a \
                     spouse's Schedule C belongs on the spouse's own return. Its profit or \
                     loss is counted here as entered"
                ),
            );
        }
    }
}

/// Fold the hand-entered `unlinked_*` figures (income the data pipes cannot
/// reach — see the scenario field docs) into their machine-fed base fields:
/// wages, federal withholding, Additional Medicare withholding, short/long-term gains, both dividend figures,
/// and interest. Pure addition, done once at the top of [`compute_as`] so no
/// downstream consumer can see a half-summed household.
fn with_additional(figures: &HouseholdFigures) -> HouseholdFigures {
    let mut f = figures.clone();
    f.wages += f.unlinked_wages;
    f.federal_withholding_ytd += f.unlinked_federal_withholding_ytd;
    f.additional_medicare_withheld += f.unlinked_additional_medicare_withheld;
    f.short_term_gains += f.unlinked_short_term_gains;
    f.long_term_gains += f.unlinked_long_term_gains;
    f.ordinary_dividends += f.unlinked_ordinary_dividends;
    f.qualified_dividends += f.unlinked_qualified_dividends;
    f.interest += f.unlinked_interest;
    // Zero the addends: past this seam the struct has ONE reading — the base
    // fields ARE the household, and nothing can double-count a figure that has
    // already been folded in.
    f.unlinked_wages = Amount::ZERO;
    f.unlinked_federal_withholding_ytd = Amount::ZERO;
    f.unlinked_additional_medicare_withheld = Amount::ZERO;
    f.unlinked_short_term_gains = Amount::ZERO;
    f.unlinked_long_term_gains = Amount::ZERO;
    f.unlinked_ordinary_dividends = Amount::ZERO;
    f.unlinked_qualified_dividends = Amount::ZERO;
    f.unlinked_interest = Amount::ZERO;
    f
}

/// Which of the three dual-basis zones a rental sale lands in. A converted
/// residence carries two bases (Reg. § 1.165-9(b)(2)): an amount realized
/// above the gain basis is a gain, one below the loss basis is a loss, and
/// one BETWEEN them is neither — no gain, no loss, nothing to report but the
/// depreciation already taken.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SaleZone {
    /// Amount realized > gain basis: a § 1231 gain, long-term capital here,
    /// with its unrecaptured § 1250 slice.
    Gain,
    /// Amount realized < loss basis: a § 1231 loss — ORDINARY, deducted
    /// against all income.
    Loss,
    /// Between the two bases: no gain and no loss.
    Neither,
}

impl SaleZone {
    pub fn as_str(self) -> &'static str {
        match self {
            SaleZone::Gain => "gain",
            SaleZone::Loss => "loss",
            SaleZone::Neither => "neither",
        }
    }
}

/// The sale-year depreciation proration (mid-month convention, § 168(d)(4)(B)
/// for residential rental property): the year's allowance runs through the
/// middle of the month of disposition.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DepreciationProration {
    pub close_date: String,
    /// The worksheets' `depreciation` lines summed — read as the FULL-year
    /// figure the hand line carries.
    pub full_year: Amount,
    /// Half-months of depreciation allowed: `2 × close month − 1` of 24.
    pub half_months: u32,
    /// `full_year × half_months / 24`, the sale-year allowance actually
    /// deducted on Schedule E.
    pub prorated: Amount,
}

/// The outcome of a structured rental sale, alongside the adjusted figures.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SaleOutcome {
    /// `sale_price − selling_costs` (§ 1001(b)), with the closing
    /// statement's property-tax adjustment when its credits differ from the
    /// § 164(d) shares (`closing`).
    pub amount_realized: Amount,
    /// The closing statement's prorations settled — the credits, their
    /// effect on the cash at close and on the amount realized. `None` when
    /// the scenario states no `closing_statement` and the projection
    /// computed none.
    pub closing: Option<Settlement>,
    /// `cost_basis − accumulated_depreciation`: the basis a GAIN is measured
    /// against.
    pub gain_basis: Amount,
    /// `min(cost_basis, fmv_at_conversion) − accumulated_depreciation`: the
    /// basis a LOSS is measured against. Equals `gain_basis` when no FMV at
    /// conversion is given (a property bought as a rental) or the FMV was at
    /// or above cost.
    pub loss_basis: Amount,
    /// True when `fmv_at_conversion` was supplied — the loss basis is then
    /// the converted-residence dual basis, not simply cost.
    pub fmv_used: bool,
    pub zone: SaleZone,
    /// The § 1231 gain (`amount_realized − gain_basis`) in the gain zone;
    /// zero otherwise.
    pub gain: Amount,
    /// The RECOGNIZED § 1231 loss (`loss_basis − amount_realized`, a positive
    /// magnitude) in the loss zone; zero otherwise, and zero on a related-
    /// party sale (§ 267(a)(1) — see `disallowed_loss_267`). It enters the
    /// Form 4797 netting ([`Section1231`]).
    pub loss_1231: Amount,
    /// A loss-zone sale to a related party: the loss § 267(a)(1) disallows
    /// (a positive magnitude; zero otherwise). Never deducted by the seller;
    /// the buyer may use it against their own later gain (§ 267(d)).
    pub disallowed_loss_267: Amount,
    /// `min(gain, accumulated_depreciation)` — the sale's own unrecaptured
    /// § 1250 slice, before the Form 4797 netting and lookback
    /// (`Section1231::unrecaptured_1250` is what the tax worksheet sees).
    pub unrecaptured_1250: Amount,
    /// Whether the sale's result entered the return (a gain or a recognized
    /// loss). False in the neither zone and for a § 267 disallowed loss.
    pub included: bool,
    /// Whether the disposition releases the suspended passive losses
    /// (§ 469(g)(1)(A)): true for a fully-taxable sale to an unrelated party,
    /// false for a related-party sale (§ 469(g)(1)(B) — the losses stay
    /// suspended until the property leaves the family).
    pub releases_passive_losses: bool,
    /// The sale-year depreciation proration, when a `close_date` and a
    /// worksheet `depreciation` line were both present to prorate.
    pub depreciation: Option<DepreciationProration>,
}

/// The sale-year depreciation (mid-month convention, § 168(d)(4)(B)): the
/// worksheets' `depreciation` lines are FULL-year figures; with a close date
/// each is cut to the half-months through the middle of the closing month, in
/// place on `adjusted`. Three cases carry a warning — prorated, a line but no
/// close date, a close date but no worksheet line (a bare `schedule_e_net`).
/// The fourth, neither a close date nor a line, is silent on purpose: there is
/// no depreciation figure the sale could have changed.
fn prorate_sale_year_depreciation(
    adjusted: &mut HouseholdFigures,
    sale: &RentalSale,
    computed: &DepreciationSchedule,
    warn: &mut Warnings,
) -> Option<DepreciationProration> {
    let full_year: Amount = adjusted.schedule_e.iter().map(|w| w.depreciation).sum();
    match (sale.close_civil(), full_year.is_zero()) {
        (Some((_, month, _)), false) => {
            for (i, w) in adjusted.schedule_e.iter_mut().enumerate() {
                // A line computed from assets takes the asset schedule's own
                // disposition-year allowance (the same proration, plus the
                // first- and final-year stubs); a hand line is prorated.
                w.depreciation = match computed.worksheet(i) {
                    Some(c) => c.sale_year_line(month),
                    None => prorate_mid_month(w.depreciation, month),
                };
            }
            let prorated: Amount = adjusted.schedule_e.iter().map(|w| w.depreciation).sum();
            let half_months = month * 2 - 1;
            warn.push(
                "rental_sale_depreciation_prorated",
                format!(
                    "the worksheet's {} depreciation is a full-year figure; the property \
                     closed {} so the sale year's allowance runs through the middle of \
                     the closing month (mid-month convention, § 168(d)(4)(B)): {} of 24 \
                     half-months → {} deducted on Schedule E",
                    full_year.money(),
                    sale.close_date.as_deref().unwrap_or_default(),
                    half_months,
                    prorated.money()
                ),
            );
            Some(DepreciationProration {
                close_date: sale.close_date.clone().unwrap_or_default(),
                full_year,
                half_months,
                prorated,
            })
        }
        (None, false) => {
            warn.push(
                "rental_sale_depreciation_not_prorated",
                format!(
                    "rental_sale has no close_date, so the worksheet's {} depreciation is \
                     deducted as a full year; set close_date to prorate it to the month of \
                     sale (mid-month convention)",
                    full_year.money()
                ),
            );
            None
        }
        (Some(_), true) => {
            warn.push(
                "rental_sale_depreciation_no_line",
                format!(
                    "rental_sale closes {} but no schedule_e worksheet carries a \
                     `depreciation` line, so nothing is prorated: any depreciation inside a \
                     hand-entered schedule_e_net is taken as entered — prorate the sale \
                     year's allowance to the middle of the closing month yourself, or move \
                     the rental onto a schedule_e worksheet",
                    sale.close_date.as_deref().unwrap_or_default()
                ),
            );
            None
        }
        (None, true) => None,
    }
}

/// The sale's accumulated depreciation: the hand `accumulated_depreciation`
/// when entered, else — with assets recorded — the asset schedule's total
/// through the close (the same computation the Schedule E line reads). A
/// hand figure that disagrees with the computed one by more than $1 stays
/// (an override) and is named.
fn accumulated_depreciation(
    sale: &RentalSale,
    computed: &DepreciationSchedule,
    warn: &mut Warnings,
) -> Amount {
    let resolved = computed.sale_accumulated(sale.accumulated_depreciation);
    let through = || match computed.close {
        Some((y, m)) => format!("the middle of {y:04}-{m:02} (the close)"),
        None => format!("the end of {}", computed.year),
    };
    match resolved {
        SaleAccumulated::Computed(total) => warn.push(
            "rental_sale_accumulated_computed",
            format!(
                "rental_sale.accumulated_depreciation is computed from the worksheets' \
                 assets: {} allowed through {} (Pub 946 Table A-6). It sets the gain and \
                 loss bases and caps the unrecaptured § 1250 slice",
                total.money(),
                through()
            ),
        ),
        SaleAccumulated::Hand {
            hand,
            computed: Some(total),
        } if (hand - total).abs() > OVERRIDE_TOLERANCE => warn.push(
            "rental_sale_accumulated_differs",
            format!(
                "rental_sale.accumulated_depreciation is hand-entered at {} but the \
                 worksheets' assets compute {} through {}: the hand figure is used. \
                 Remove it to take the computed total, or correct the assets (a prior \
                 year deducted less than allowable still counts — \"allowed or allowable\", \
                 § 1016(a)(2))",
                hand.money(),
                total.money(),
                through()
            ),
        ),
        SaleAccumulated::Hand { .. } => {}
    }
    resolved.amount()
}

/// Name what the asset schedule computed, and every hand line that departs
/// from it.
fn depreciation_warnings(computed: &DepreciationSchedule, warn: &mut Warnings) {
    if computed.worksheets.is_empty() {
        return;
    }
    let describe = |c: &super::depreciation::WorksheetDepreciation| {
        let assets = c
            .assets
            .iter()
            .map(|a| {
                format!(
                    "{} (placed {}, {} depreciable, year {}, {}) {}",
                    if a.label.is_empty() {
                        "asset"
                    } else {
                        &a.label
                    },
                    a.placed_in_service,
                    a.depreciable_basis.money(),
                    a.recovery_year.max(0),
                    percent_label(a.percent_milli),
                    a.full_year.money()
                )
            })
            .collect::<Vec<_>>()
            .join(" + ");
        let label = if c.property.is_empty() {
            format!("schedule_e[{}]", c.index)
        } else {
            format!("schedule_e[{}] `{}`", c.index, c.property)
        };
        format!("{label}: {assets} = {}", c.full_year.money())
    };
    warn.push(
        "depreciation_computed",
        format!(
            "depreciation computed from basis for {} — 27.5-year straight line, mid-month \
             convention, Pub 946 Table A-6: {}",
            computed.year,
            computed
                .worksheets
                .iter()
                .map(describe)
                .collect::<Vec<_>>()
                .join("; ")
        ),
    );
    let differs: Vec<String> = computed
        .worksheets
        .iter()
        .filter(|c| c.override_differs())
        .map(|c| {
            format!(
                "schedule_e[{}].depreciation is {} by hand vs {} computed",
                c.index,
                c.hand.unwrap_or_default().money(),
                c.full_year.money()
            )
        })
        .collect();
    if !differs.is_empty() {
        warn.push(
            "depreciation_override_differs",
            format!(
                "{} — the hand line is an OVERRIDE and is used; set it to 0 to take the \
                 computed figure, or correct the assets",
                differs.join("; ")
            ),
        );
    }
    let early: Vec<String> = computed
        .worksheets
        .iter()
        .flat_map(|c| c.assets.iter().map(move |a| (c.index, a)))
        .filter(|(_, a)| a.recovery_year < 1)
        .map(|(i, a)| {
            format!(
                "schedule_e[{i}] {} (placed {})",
                a.label, a.placed_in_service
            )
        })
        .collect();
    if !early.is_empty() {
        warn.push(
            "depreciation_asset_not_in_service",
            format!(
                "placed in service after {}, so nothing is allowed this year: {}",
                computed.year,
                early.join(", ")
            ),
        );
    }
}

/// Apply a structured `rental_sale` to the figures. Computes the amount
/// realized, the dual basis, and the zone: a GAIN (with its unrecaptured
/// § 1250 slice quantified) or a recognized LOSS is returned in the outcome
/// for [`form_4797`] to net with the year's other § 1231 results; NEITHER —
/// or a loss § 267(a)(1) disallows on a related-party sale — enters nothing.
/// The figures change only by the sale-year depreciation proration. Also prorates the sale-year depreciation
/// line (mid-month, from `close_date`) and decides whether the disposition
/// releases the suspended passive losses (§ 469(g)). Warns about exactly what
/// was and wasn't modeled. No sale → the figures pass through untouched.
fn with_rental_sale(
    figures: &HouseholdFigures,
    computed: &DepreciationSchedule,
    warn: &mut Warnings,
) -> (HouseholdFigures, Option<SaleOutcome>) {
    let Some(sale) = &figures.rental_sale else {
        return (figures.clone(), None);
    };
    // Validation guarantees a basis. A figure set built in code without one
    // is a programming error: loud in debug builds, a zero cost basis (never
    // a panic) in release.
    debug_assert!(
        sale.cost_basis_effective().is_some(),
        "rental_sale reached the engine without a basis — validate() rejects this"
    );
    let depreciation = accumulated_depreciation(sale, computed, warn);
    let cost_basis = sale.cost_basis_given(depreciation).unwrap_or(Amount::ZERO);
    // What the rental projection computed at the close rides on the
    // projected scenario it landed (`rental_projection::Landing`), as its
    // worksheet additions do; a scenario the projection never landed
    // carries none, and the statement's figures are taken as they stand.
    let closing = super::closing::settle(sale, sale.computed_closing.as_ref());
    let closing_adjustment = closing
        .as_ref()
        .map_or(Amount::ZERO, |c| c.amount_realized_adjustment);
    let amount_realized = closing.as_ref().map_or(
        sale.sale_price - sale.selling_costs,
        Settlement::amount_realized,
    );
    if let Some(c) = &closing {
        warn.push("rental_sale_closing_statement", c.summary());
    }
    // How the amount realized is made up, for the zone's message.
    let realized_terms = if closing_adjustment.is_zero() {
        format!(
            "{} − {} selling costs",
            sale.sale_price.money(),
            sale.selling_costs.money()
        )
    } else {
        format!(
            "{} − {} selling costs {} {} closing-statement property-tax adjustment",
            sale.sale_price.money(),
            sale.selling_costs.money(),
            if closing_adjustment.is_negative() {
                "−"
            } else {
                "+"
            },
            closing_adjustment.abs().money()
        )
    };
    let gain_basis = (cost_basis - depreciation).clamp_low();
    let fmv_used = sale.fmv_at_conversion.is_some();
    let loss_basis = (sale
        .fmv_at_conversion
        .map_or(cost_basis, |fmv| cost_basis.min(fmv))
        - depreciation)
        .clamp_low();

    let mut adjusted = figures.clone();

    let proration = prorate_sale_year_depreciation(&mut adjusted, sale, computed, warn);

    // § 469(g): only a fully-taxable disposition to an UNRELATED party frees
    // the suspended losses.
    let releases_passive_losses = !sale.related_party;
    if sale.related_party {
        warn.push(
            "rental_sale_related_party",
            "rental_sale.related_party is set: a sale to a related party (§ 267(b)) is not \
             a fully-taxable disposition for § 469(g)(1)(B), so the suspended passive \
             losses are NOT released — they stay suspended (and this year's rental loss \
             is still limited by the special allowance) until the property is sold \
             outside the family. A gain is still recognized; a LOSS is disallowed \
             outright (§ 267(a)(1) — see `rental_sale_267_disallowed`)",
        );
    }
    if !fmv_used {
        warn.push(
            "rental_sale_fmv_absent",
            format!(
                "rental_sale has no fmv_at_conversion, so the loss basis equals the gain \
                 basis ({}: cost {} − {} depreciation). That is right for a property bought \
                 as a rental; a converted residence whose value had FALLEN by the day it \
                 became a rental carries a lower loss basis (the lesser of cost or FMV at \
                 conversion) — supply it to model the dual basis",
                gain_basis.money(),
                cost_basis.money(),
                depreciation.money()
            ),
        );
    }

    let outcome =
        |zone, gain, loss_1231, disallowed_loss_267, unrecaptured_1250, included| SaleOutcome {
            amount_realized,
            closing: closing.clone(),
            gain_basis,
            loss_basis,
            fmv_used,
            zone,
            gain,
            loss_1231,
            disallowed_loss_267,
            unrecaptured_1250,
            included,
            releases_passive_losses,
            depreciation: proration.clone(),
        };

    if amount_realized > gain_basis {
        let gain = amount_realized - gain_basis;
        let unrecaptured_1250 = gain.min(depreciation);
        warn.push(
            "rental_sale_1250",
            format!(
                "the rental sale's {} gain ({} realized ({realized_terms}) − {} gain \
                 basis) is a § 1231 gain, netted on Form 4797 (`section_1231`) and taxed \
                 as long-term capital unless the netting says otherwise. Its {} \
                 unrecaptured § 1250 slice is taxed at ordinary rates while they are \
                 under 25% and at the 25% ceiling above that (Schedule D Tax Worksheet)",
                gain.money(),
                amount_realized.money(),
                gain_basis.money(),
                unrecaptured_1250.money()
            ),
        );
        return (
            adjusted,
            Some(outcome(
                SaleZone::Gain,
                gain,
                Amount::ZERO,
                Amount::ZERO,
                unrecaptured_1250,
                true,
            )),
        );
    }

    if amount_realized < loss_basis {
        let loss = loss_basis - amount_realized;
        if sale.related_party {
            // § 267(a)(1): no deduction for a loss on a sale to a related
            // person — not ordinary, not capital, not netted. The buyer's
            // basis stays their cost; § 267(d) lets them offset a later gain.
            warn.push(
                "rental_sale_267_disallowed",
                format!(
                    "the rental sold at a {} loss ({} realized below the {} loss basis), but \
                     the buyer is a related party: § 267(a)(1) disallows the loss, so \
                     nothing is deducted and nothing enters the Form 4797 netting. The \
                     buyer can use it to reduce a gain on their own later sale (§ 267(d)); \
                     it is lost to the seller for good. § 267(b) relatives are siblings, \
                     a spouse, ancestors and lineal descendants — not in-laws",
                    loss.money(),
                    amount_realized.money(),
                    loss_basis.money()
                ),
            );
            return (
                adjusted,
                Some(outcome(
                    SaleZone::Loss,
                    Amount::ZERO,
                    Amount::ZERO,
                    loss,
                    Amount::ZERO,
                    false,
                )),
            );
        }
        warn.push(
            "rental_sale_1231_loss",
            format!(
                "the rental sold at a {} § 1231 loss: {} realized ({realized_terms}) \
                 is below the {} loss basis ({}{} − {} depreciation). A § 1231 loss on a \
                 rental is netted with the year's other § 1231 results on Form 4797 \
                 (`section_1231`); a net § 1231 loss is ORDINARY — deducted against all \
                 income (AGI and the § 1411 base both fall by it), not a capital loss \
                 subject to the $3,000 cap",
                loss.money(),
                amount_realized.money(),
                loss_basis.money(),
                if fmv_used {
                    "the lesser of cost and FMV at conversion "
                } else {
                    "cost "
                },
                (loss_basis + depreciation).money(),
                depreciation.money()
            ),
        );
        return (
            adjusted,
            Some(outcome(
                SaleZone::Loss,
                Amount::ZERO,
                loss,
                Amount::ZERO,
                Amount::ZERO,
                true,
            )),
        );
    }

    warn.push(
        "rental_sale_no_gain_no_loss",
        format!(
            "the rental sale shows neither a gain nor a loss: {} realized sits between the \
             {} loss basis (the lesser of cost and FMV at conversion, less depreciation) \
             and the {} gain basis (cost less depreciation) — the converted-residence dual \
             basis (Reg. § 1.165-9(b)(2)). Nothing is recognized and nothing is deducted; \
             the § 469(g) release still applies to a fully-taxable sale",
            amount_realized.money(),
            loss_basis.money(),
            gain_basis.money()
        ),
    );
    (
        adjusted,
        Some(outcome(
            SaleZone::Neither,
            Amount::ZERO,
            Amount::ZERO,
            Amount::ZERO,
            Amount::ZERO,
            false,
        )),
    )
}

/// Schedule D in miniature, with **character-preserving** loss carryovers: the
/// prior short-term carryover (`short_term_loss_carryforward`) nets within short-term
/// and the long-term carryover (`long_term_loss_carryforward`) within long-term.
/// On a net loss year, the annual § 1211(b) deduction absorbs SHORT-term loss
/// first (per the Capital Loss Carryover Worksheet), and what survives carries to
/// next year keeping its character — so a long-term carryover is no longer
/// silently reported as short-term.
fn net_capital(
    params: &Params,
    figures: &HouseholdFigures,
    status: FilingStatus,
    warn: &mut Warnings,
) -> Capital {
    let cap = *params.capital_loss_deduction_cap.value.get(status);

    let short_term_net = figures.short_term_gains - figures.short_term_loss_carryforward;
    // A fund's capital-gain distributions are long-term whatever the
    // holding period (§ 852(b)(3)(B)), Schedule D line 13.
    let long_term_net = figures.long_term_gains + figures.capital_gain_distributions
        - figures.long_term_loss_carryforward;
    let net_total = short_term_net + long_term_net;

    let mut ordinary_component = Amount::ZERO;
    let mut preferential_component = Amount::ZERO;
    let mut deductible_loss = Amount::ZERO;
    let mut short_term_carryforward = Amount::ZERO;
    let mut long_term_carryforward = Amount::ZERO;

    if net_total.is_negative() {
        deductible_loss = net_total.abs().min(cap);
        // The cap only moves a number on a net capital LOSS, so — per the module
        // rule that a pending parameter is named only when it actually influenced
        // the result — the note belongs here, not on every scenario reporting a gain.
        warn.note_pending(
            "capital_loss_deduction_cap",
            &params.capital_loss_deduction_cap,
        );
        // Loss surviving in each class after cross-class netting (a gain in one
        // class absorbs the other's loss): the two sum to the total net loss.
        let short_term_loss = (-short_term_net).clamp_low().min(net_total.abs());
        let long_term_loss = net_total.abs() - short_term_loss;
        // The annual deduction is drawn from short-term first, then long-term.
        short_term_carryforward = (short_term_loss - deductible_loss).clamp_low();
        let deductible_after_short = (deductible_loss - short_term_loss).clamp_low();
        long_term_carryforward = (long_term_loss - deductible_after_short).clamp_low();
    } else if short_term_net.is_negative() {
        // A net short-term loss is absorbed by long-term gain; what survives keeps
        // the long-term character.
        preferential_component = net_total;
    } else if long_term_net.is_negative() {
        // A net long-term loss is absorbed by short-term gain.
        ordinary_component = net_total;
    } else {
        ordinary_component = short_term_net;
        preferential_component = long_term_net;
    }

    Capital {
        short_term_gains: figures.short_term_gains,
        long_term_gains: figures.long_term_gains,
        capital_gain_distributions: figures.capital_gain_distributions,
        carryforward_applied: figures.short_term_loss_carryforward
            + figures.long_term_loss_carryforward,
        short_term_carryforward_applied: figures.short_term_loss_carryforward,
        long_term_carryforward_applied: figures.long_term_loss_carryforward,
        short_term_net,
        long_term_net,
        net_total,
        ordinary_component,
        preferential_component,
        loss_cap: cap,
        deductible_loss,
        carryforward_to_next_year: short_term_carryforward + long_term_carryforward,
        short_term_carryforward_to_next_year: short_term_carryforward,
        long_term_carryforward_to_next_year: long_term_carryforward,
    }
}

/// § 469 passive-activity-loss limitation for the rental Schedule E. See [`Passive`]
/// for the modeling scope. The § 469 modified-AGI proxy for the $25k allowance
/// phaseout is computed here — [`nonpassive_income`] plus rental *income* (a loss
/// is excluded), the same base as gross income so the two cannot drift. A gain
/// (after any carried-in suspended loss releases against it) is fully includible;
/// a loss is allowed only up to the phased allowance, with the remainder suspended.
#[allow(clippy::too_many_arguments)]
fn passive_loss(
    params: &Params,
    figures: &HouseholdFigures,
    status: FilingStatus,
    capital: &Capital,
    section_1231_ordinary: Amount,
    taxable_care_benefits: Amount,
    ira_income: Amount,
    business_net: Amount,
    disposition_releases: bool,
    hsa_deduction: Amount,
) -> Passive {
    let mut passive = passive_aggregate(
        params,
        figures,
        status,
        capital,
        section_1231_ordinary,
        taxable_care_benefits,
        ira_income,
        business_net,
        disposition_releases,
        hsa_deduction,
    );
    // More than one activity: two properties' worksheets, or a worksheet
    // beside a flat hand net. (The carried-in balance alone is no activity
    // of its own.)
    let rows = activity_rows(figures);
    let worksheets = rows
        .iter()
        .filter(|r| r.kind == ActivityKind::Worksheet)
        .count();
    if worksheets + usize::from(!figures.schedule_e_net.is_zero()) >= 2 {
        passive.activities = allocate_activities(&rows, &passive);
    }
    passive
}

/// The household-level § 469 computation behind [`passive_loss`] — the
/// aggregate Form 8582 Part I/II result every activity shares.
#[allow(clippy::too_many_arguments)]
fn passive_aggregate(
    params: &Params,
    figures: &HouseholdFigures,
    status: FilingStatus,
    capital: &Capital,
    section_1231_ordinary: Amount,
    taxable_care_benefits: Amount,
    ira_income: Amount,
    business_net: Amount,
    disposition_releases: bool,
    hsa_deduction: Amount,
) -> Passive {
    let rental_net = figures.schedule_e_net_effective();
    let prior = figures.passive_loss_carryforward;
    // Income excluding the passive loss itself, less the HSA deduction —
    // § 469(i)(3)(F) adds back the IRA and student-loan deductions but not
    // the HSA's, so it is the one adjustment that lowers this MAGI.
    let allowance_magi = nonpassive_income(
        figures,
        capital,
        section_1231_ordinary,
        taxable_care_benefits,
        ira_income,
        business_net,
    ) + rental_net.clamp_low()
        - hsa_deduction;

    // Disposition (§ 469(g)): a fully-taxable sale of the entire interest to an
    // unrelated party lifts the passive limit — this year's result AND every
    // carried-in suspended loss become deductible in full against ALL income.
    // Checked first: it dominates the REP and allowance paths. (`compute_as`
    // decides `disposition_releases` from the flag and the sale's related-party
    // input; the sale's own gain/loss is folded in before this runs.)
    if disposition_releases {
        return Passive {
            rental_net,
            prior_suspended: prior,
            special_allowance: Amount::ZERO,
            allowance_magi,
            allowed: rental_net - prior,
            suspended_carryforward: Amount::ZERO,
            non_passive: false,
            disposed: true,
            released: prior + (-rental_net).clamp_low(),
            activities: Vec::new(),
        };
    }

    // Real-estate professional: the activity is non-passive, so the loss is fully
    // allowed now. Prior suspended losses stay suspended — they release on passive
    // income or a disposition, which v0 does not model — so they carry through
    // unchanged (opening balance == closing balance).
    if figures.real_estate_professional {
        return Passive {
            rental_net,
            prior_suspended: prior,
            special_allowance: Amount::ZERO,
            allowance_magi,
            allowed: rental_net,
            suspended_carryforward: prior,
            non_passive: true,
            disposed: false,
            released: Amount::ZERO,
            activities: Vec::new(),
        };
    }

    // Net this year's activity against the carried-in suspended loss.
    let net_position = rental_net - prior;
    if !net_position.is_negative() {
        // Net passive income: the carried loss released against it in full, and
        // nothing remains suspended.
        return Passive {
            rental_net,
            prior_suspended: prior,
            special_allowance: Amount::ZERO,
            allowance_magi,
            allowed: net_position,
            suspended_carryforward: Amount::ZERO,
            non_passive: false,
            disposed: false,
            released: Amount::ZERO,
            activities: Vec::new(),
        };
    }

    // Net passive loss: allow up to the $25k special allowance, phased out by
    // `phaseout_rate` of MAGI over `phaseout_start` (zero at start + allowance/rate).
    let pl = &params.passive_loss.value;
    let over = (allowance_magi - *pl.phaseout_start.get(status)).clamp_low();
    let special_allowance =
        (*pl.special_allowance.get(status) - pl.phaseout_rate.apply(over)).clamp_low();
    let loss = net_position.abs();
    let allowed_loss = loss.min(special_allowance);
    Passive {
        rental_net,
        prior_suspended: prior,
        special_allowance,
        allowance_magi,
        allowed: -allowed_loss,
        suspended_carryforward: loss - allowed_loss,
        non_passive: false,
        disposed: false,
        released: Amount::ZERO,
        activities: Vec::new(),
    }
}

/// Above-the-line adjustments to income. `gross_income` is total income;
/// the HSA and IRA deductions come in computed (the IRA's keys on gross
/// income less the HSA deduction — § 219(g)(3)(A): before the IRA and
/// student-loan deductions — and `compute_as` runs it between Form 8606's
/// two passes). The student-loan phaseout keys on gross income less both
/// (§ 221(b)(2)(C)).
#[allow(clippy::too_many_arguments)]
fn adjustments(
    params: &Params,
    figures: &HouseholdFigures,
    status: FilingStatus,
    gross_income: Amount,
    hsa: HsaDeduction,
    self_employment_tax: Amount,
    ira: Option<IraDeduction>,
    warn: &mut Warnings,
) -> Adjustments {
    let ira_total = ira.as_ref().map_or(Amount::ZERO, |i| i.total);
    let magi = gross_income - hsa.deductible - self_employment_tax - ira_total;
    let paid = figures.student_loan_interest_paid;
    // MFS is barred (§ 221(e)(2)); its params are zeroed, but be explicit so the
    // bar doesn't depend on a param value being right.
    let barred_mfs = matches!(status, FilingStatus::Mfs);
    // Surface the pending-param caveat only when the pending endpoints could
    // actually have moved the number — the deduction is claimed AND claimable
    // (MFS is zeroed regardless of the endpoints, so it hasn't). Below the
    // phaseout start the endpoints could still change the answer if the 2026
    // proxy is wrong, so the caveat is still earned there.
    if paid.is_positive() && !barred_mfs {
        warn.note_pending("student_loan_interest", &params.student_loan_interest);
    }
    let p = &params.student_loan_interest.value;

    let capped = paid.min(p.max_deduction).clamp_low();
    let start = *p.phaseout_start.get(status);
    let end = *p.phaseout_end.get(status);

    let deductible = if barred_mfs || capped.is_zero() || magi >= end {
        Amount::from_cents(0)
    } else if magi <= start {
        capped
    } else {
        // Linear phaseout: capped × (end − magi) / (end − start), exact integer
        // math in cents (i128 to hold the product).
        let numer = (end - magi).cents() as i128;
        let denom = (end - start).cents().max(1) as i128;
        Amount::from_cents((capped.cents() as i128 * numer / denom) as i64)
    };

    // A claimed deduction that produced nothing must be *named*, not silently
    // zeroed (module rule: a gap is either computed or named). The pending-param
    // note above is about parameter confidence; these are about the input.
    if paid.is_positive() && deductible.is_zero() {
        if barred_mfs {
            warn.push(
                "student_loan_interest_barred",
                "married-filing-separately cannot claim the student-loan interest deduction \
                 (§ 221(e)(2)); the interest paid produced no adjustment",
            );
        } else {
            warn.push(
                "student_loan_interest_phased_out",
                format!(
                    "student-loan interest is fully phased out — MAGI {} is at or above the {} \
                     phaseout end, so the {} of interest paid produced no adjustment",
                    magi.money(),
                    end.money(),
                    paid.money()
                ),
            );
        }
    }

    Adjustments {
        total: hsa.deductible + self_employment_tax + ira_total + deductible,
        hsa,
        self_employment_tax,
        ira,
        student_loan_interest: StudentLoanDeduction {
            paid,
            capped,
            magi,
            phaseout_start: start,
            phaseout_end: end,
            deductible,
            barred_mfs,
        },
    }
}

fn deduction(
    params: &Params,
    figures: &HouseholdFigures,
    status: FilingStatus,
    agi: Amount,
    warn: &mut Warnings,
) -> Deduction {
    let standard = *params.standard_deduction.value.get(status);
    let it = &figures.itemized;

    // AGI-relative floors are computed on a non-negative AGI. A negative AGI
    // would otherwise yield a negative floor, which *adds* to the deduction
    // and publishes more deductible than was ever paid.
    let floor_base = agi.clamp_low();

    let medical_floor = params.medical_agi_floor.value.apply(floor_base);
    let medical_deductible = (it.medical_paid - medical_floor).clamp_low();

    let salt = &params.salt.value;
    let over = (agi - *salt.phasedown_threshold.get(status)).clamp_low();
    let salt_cap =
        (*salt.cap.get(status) - salt.phasedown_rate.apply(over)).max(*salt.floor.get(status));
    let salt_deductible = it.salt_paid.min(salt_cap);

    let charitable_floor = params.charitable_agi_floor.value.apply(floor_base);
    let charitable_deductible = (it.charitable - charitable_floor).clamp_low();

    let total = medical_deductible + salt_deductible + it.mortgage_interest + charitable_deductible;

    let itemized = ItemizedDetail {
        medical_paid: it.medical_paid,
        medical_floor,
        medical_deductible,
        salt_paid: it.salt_paid,
        salt_cap,
        salt_deductible,
        mortgage_interest: it.mortgage_interest,
        charitable_paid: it.charitable,
        charitable_floor,
        charitable_deductible,
        total,
    };

    // Ties go to the standard deduction: same number, no substantiation.
    let chosen = if total > standard {
        DeductionKind::Itemized
    } else {
        DeductionKind::Standard
    };

    // Pending-parameter notes follow the module's own rule — a parameter is
    // named only when it actually moved a number on this run. The standard
    // deduction matters when it wins; the SALT figures matter when itemizing
    // wins, or when the cap bound the deduction and so decided the choice.
    if chosen == DeductionKind::Standard {
        warn.note_pending("standard_deduction", &params.standard_deduction);
    } else {
        if !it.medical_paid.is_zero() {
            warn.note_pending("medical_agi_floor", &params.medical_agi_floor);
        }
        if !it.charitable.is_zero() {
            warn.note_pending("charitable_agi_floor", &params.charitable_agi_floor);
        }
    }
    if !it.salt_paid.is_zero() && (chosen == DeductionKind::Itemized || it.salt_paid > salt_cap) {
        warn.note_pending("salt", &params.salt);
    }
    Deduction {
        standard,
        itemized,
        chosen,
        amount: if chosen == DeductionKind::Itemized {
            total
        } else {
            standard
        },
    }
}

/// Ordinary tax from the bracket table, then preferential income stacked on
/// top of it through the 0/15/20 bands.
#[allow(clippy::too_many_arguments)]
fn tax(
    params: &Params,
    figures: &HouseholdFigures,
    status: FilingStatus,
    capital: &Capital,
    agi: Amount,
    deduction: &Deduction,
    qbi_deduction: Amount,
    unrecaptured_1250: Amount,
) -> TaxBreakdown {
    // 1040 line 15: AGI less the standard or itemized deduction and § 199A.
    let taxable_income = (agi - deduction.amount - qbi_deduction).clamp_low();
    let preferential_income =
        (figures.qualified_dividends + capital.preferential_component).min(taxable_income);
    let ordinary_income = taxable_income - preferential_income;

    // The ladder IS the ordinary-tax computation — its rows sum to the total,
    // so the breakdown can never drift from the figure it explains.
    let ordinary_bands = params.ordinary_ladder(status, ordinary_income);
    let ordinary_tax: Amount = ordinary_bands.iter().map(|s| s.tax).sum();
    let marginal_ordinary_rate = ordinary_income
        .is_positive()
        .then(|| params.marginal_rate(status, ordinary_income));

    // Schedule D Tax Worksheet, lines 10–40 (the 28%-rate gain is not
    // modeled, so lines 41–44 are zero). The unrecaptured § 1250 slice —
    // capped by the net capital gain (line 12) — is taxed at ORDINARY rates
    // as far as it fits below the top of the last bracket under 25% (lines
    // 19–21; § 1(h)(1)(A)(ii)), and at the 25% ceiling only above that
    // (lines 35–40; § 1(h)(1)(E)). The rest of the preferential income runs
    // through the 0/15/20 bands. With no § 1250 slice every line reduces to
    // the Qualified Dividends and Capital Gain Tax Worksheet.
    let bp = &params.capital_gain_breakpoints.value;
    let band = bp.bands.get(status);
    let below_25_top = params
        .ordinary_brackets
        .value
        .get(status)
        .iter()
        .take_while(|b| b.rate < bp.unrecaptured_1250_rate)
        .last()
        .and_then(|b| b.up_to);
    let line1 = taxable_income;
    let line10 = figures.qualified_dividends + capital.preferential_component;
    let line12 = unrecaptured_1250.min(capital.preferential_component);
    let line13 = line10 - line12;
    let line14 = (line1 - line13).clamp_low();
    let line16 = line1.min(band.zero_rate_top);
    let line17 = line14.min(line16);
    let line18 = ordinary_income;
    let line19 = below_25_top.map_or(line1, |top| line1.min(top));
    let line21 = line18.max(line14.min(line19));
    let at_zero = line16 - line17; // line 22
    let line23 = line1.min(line13);
    let line25 = line23 - at_zero;
    let line27 = line1.min(band.fifteen_rate_top);
    let line29 = (line27 - (line21 + at_zero)).clamp_low();
    let at_fifteen = line25.min(line29); // line 30
    let at_twenty = line25 - at_fifteen; // line 33
    let line38 = (line10 + line21 - line1).clamp_low();
    let at_25 = (line12 - line38).clamp_low(); // line 39
    let at_ordinary = line21 - line18;
    let unrecaptured = at_ordinary + at_25;
    let unrecaptured_tax = (params.ordinary_tax(status, line21) - ordinary_tax)
        + bp.unrecaptured_1250_rate.apply(at_25);

    let bands: Vec<PreferentialBand> = [
        (Rate::from_millionths(0), at_zero),
        (bp.middle_rate, at_fifteen),
        (bp.top_rate, at_twenty),
    ]
    .into_iter()
    .filter(|(_, income)| income.is_positive())
    .map(|(rate, income)| PreferentialBand {
        rate,
        income,
        tax: rate.apply(income),
    })
    .collect();

    let preferential_tax = bands.iter().map(|b| b.tax).sum();

    // The Qualified Dividends and Capital Gain Tax Worksheet ends by taking
    // the SMALLER of the stacked computation and ordinary rates applied to
    // all taxable income (line 25 vs line 24). That step is not a formality:
    // the 0% capital-gain ceiling sits *below* the top of the 12% ordinary
    // bracket, so a preferential slice landing in that window would be taxed
    // at 15% where ordinary rates would charge 12%. Without the min, this
    // engine would quietly overstate tax for exactly those taxpayers.
    let stacked_tax = ordinary_tax + unrecaptured_tax + preferential_tax;
    let all_ordinary_tax = params.ordinary_tax(status, taxable_income);
    let before_credits = stacked_tax.min(all_ordinary_tax);

    TaxBreakdown {
        taxable_income,
        qbi_deduction,
        ordinary_income,
        preferential_income,
        ordinary_tax,
        ordinary_bands,
        marginal_ordinary_rate,
        unrecaptured_1250: unrecaptured,
        unrecaptured_1250_at_ordinary: at_ordinary,
        unrecaptured_1250_at_25: at_25,
        unrecaptured_1250_tax: unrecaptured_tax,
        preferential_bands: bands,
        preferential_tax,
        stacked_tax,
        all_ordinary_tax,
        worksheet_cap_applied: all_ordinary_tax < stacked_tax,
        before_credits,
    }
}

/// Child Tax Credit (Schedule 8812): $50 off for each $1,000 **or fraction**
/// of MAGI over the threshold; the rest is used against tax first (Part I),
/// and what tax cannot absorb is refundable (Part II) — see [`actc`].
/// `tax_limit` is Credit Limit Worksheet A's line 3 (1040 line 18 less the
/// credits Schedule 3 takes first); `earned_income` is 1040 line 1z.
fn ctc(
    params: &Params,
    figures: &HouseholdFigures,
    status: FilingStatus,
    agi: Amount,
    tax_limit: Amount,
    earned_income: Amount,
    warn: &mut Warnings,
) -> Ctc {
    let c = &params.child_tax_credit.value;
    let claimed = Amount::from_cents(c.amount_per_child.cents() * figures.dependents_ctc as i64);
    let over = (agi - *c.phaseout_threshold.get(status)).clamp_low();
    // Ceiling division: a fraction of a step still costs a full step. A
    // step that is not positive costs nothing rather than dividing by zero.
    let steps = super::credits::steps(over, c.phaseout_step);
    let phaseout_reduction =
        Amount::from_cents(c.phaseout_reduction_per_step.cents() * steps).min(claimed);
    let after_phaseout = claimed - phaseout_reduction;
    let tax_limit = tax_limit.clamp_low();
    let allowed = after_phaseout.min(tax_limit);
    let additional = actc(
        params,
        figures,
        after_phaseout - allowed,
        earned_income,
        warn,
    );
    Ctc {
        children: figures.dependents_ctc,
        claimed,
        phaseout_reduction,
        after_phaseout,
        tax_limit,
        allowed,
        limited_by_tax: allowed < after_phaseout,
        additional,
    }
}

/// Schedule 8812 Part II: the refundable Additional Child Tax Credit out of
/// the credit tax could not absorb (`unused`, line 16a). Two limits apply —
/// the per-child refundable portion (line 16b) and the earned-income formula
/// (line 20; with three or more children, the greater of it and social
/// security taxes less the EIC, Part II-B).
fn actc(
    params: &Params,
    figures: &HouseholdFigures,
    unused: Amount,
    earned_income: Amount,
    warn: &mut Warnings,
) -> Actc {
    let c = &params.child_tax_credit.value;
    let children = figures.dependents_ctc;
    let refundable_cap = Amount::from_cents(c.refundable_portion.cents() * children as i64);
    let capped = unused.min(refundable_cap);
    let earned_income = earned_income.clamp_low();
    let earned_income_over_threshold = (earned_income - c.earned_income_threshold).clamp_low();
    let earned_income_limit = c.earned_income_rate.apply(earned_income_over_threshold);
    // The form reaches Part II-B only for 3+ children whose line 20 falls
    // short of line 17; otherwise line 27 is the smaller of 17 and 20.
    let social_security = (capped.is_positive()
        && children >= c.social_security_alternative_min_children
        && earned_income_limit < capped)
        .then(|| actc_social_security(params, figures, earned_income));
    let refundable_limit = match &social_security {
        Some(ss) => earned_income_limit.max(ss.net),
        None => earned_income_limit,
    };
    let amount = capped.min(refundable_limit);
    let limited_by = if amount == unused {
        ActcLimit::None
    } else if amount == capped {
        ActcLimit::RefundableCap
    } else if social_security
        .as_ref()
        .is_some_and(|ss| ss.net > earned_income_limit)
    {
        ActcLimit::SocialSecurity
    } else {
        ActcLimit::EarnedIncome
    };
    if let Some(ss) = &social_security {
        if ss.net > earned_income_limit {
            warn.note_pending("fica", &params.fica);
            warn.note_pending(
                "fica.social_security_wage_base",
                &params.fica.value.social_security_wage_base,
            );
            warn.push(
                "actc_social_security_derived",
                format!(
                    "the refundable Additional Child Tax Credit uses Schedule 8812 Part II-B \
                     (three or more children): social security taxes of {} were derived from \
                     box-1 wages at the employee FICA rates rather than read from W-2 boxes 4 \
                     and 6, and the earned income credit Part II-B subtracts is not modeled — \
                     a claimable EIC would lower the credit",
                    ss.total
                ),
            );
        }
    }
    Actc {
        unused,
        refundable_cap,
        capped,
        earned_income,
        earned_income_over_threshold,
        earned_income_limit,
        social_security,
        refundable_limit,
        amount,
        limited_by,
    }
}

/// Schedule 8812 lines 21-25, from box-1 wages: 401(k) deferrals are FICA
/// wages but not box-1 wages, so this is a floor on the taxes actually
/// withheld; the wage base is applied to the household's combined wages,
/// another floor for two earners.
fn actc_social_security(
    params: &Params,
    figures: &HouseholdFigures,
    wages: Amount,
) -> ActcSocialSecurity {
    let f = &params.fica.value;
    let social_security_tax = f
        .social_security_rate
        .apply(wages.min(f.social_security_wage_base.value));
    let medicare_tax = f.medicare_rate.apply(wages);
    let additional_medicare_withheld = figures.additional_medicare_withheld;
    let total = social_security_tax + medicare_tax + additional_medicare_withheld;
    let earned_income_credit = Amount::ZERO;
    ActcSocialSecurity {
        social_security_tax,
        medicare_tax,
        additional_medicare_withheld,
        total,
        earned_income_credit,
        net: (total - earned_income_credit).clamp_low(),
    }
}

fn additional_medicare(
    params: &Params,
    figures: &HouseholdFigures,
    status: FilingStatus,
    warn: &mut Warnings,
) -> AdditionalMedicare {
    let a = &params.additional_medicare_tax.value;
    let threshold = *a.threshold.get(status);
    let over = (figures.wages - threshold).clamp_low();
    if over.is_positive() {
        warn.note_pending("additional_medicare_tax", &params.additional_medicare_tax);
    }
    AdditionalMedicare {
        threshold,
        wages_over_threshold: over,
        rate: a.rate,
        liability: a.rate.apply(over),
        withheld: figures.additional_medicare_withheld,
    }
}

/// NIIT base: the lesser of net investment income and the excess of MAGI over
/// the statutory threshold. Investment income here is interest + dividends +
/// net capital result + the § 469-limited Schedule E component (a suspended
/// passive loss is not currently deductible for NIIT either, and a passive gain
/// is included). Whether rental income is in fact § 1411 net investment income
/// depends on facts v0 cannot see, which is why any Schedule E activity still
/// raises a warning. A taxable IRA conversion or distribution is never net
/// investment income (§ 1411(c)(5)) but is in AGI, so it raises the MAGI side
/// of the base only.
fn niit(
    params: &Params,
    figures: &HouseholdFigures,
    status: FilingStatus,
    capital: &Capital,
    passive: &Passive,
    section_1231_ordinary: Amount,
    agi: Amount,
) -> Niit {
    let n = &params.niit.value;
    let threshold = *n.threshold.get(status);
    // A property disposition's gain or loss is § 1411(c)(1)(A)(iii) net
    // investment income: a net § 1231 gain rides in `capital`; the ordinary
    // side of the Form 4797 netting (a lookback recapture is still gain from
    // the disposition; a net § 1231 loss reduces the base) moves the base here
    // just as it moves AGI.
    let net_investment_income = (figures.interest
        + figures.ordinary_dividends
        + capital.agi_component()
        + passive.nii_component()
        + section_1231_ordinary)
        .clamp_low();
    let magi_over_threshold = (agi - threshold).clamp_low();
    let base = net_investment_income.min(magi_over_threshold);
    Niit {
        threshold,
        net_investment_income,
        magi_over_threshold,
        base,
        rate: n.rate,
        liability: n.rate.apply(base),
    }
}

/// § 6654 analysis: which target binds, what it costs, and — when payments
/// fall short — what to send with each remaining 1040-ES voucher.
///
/// Two timing rules do the real work here:
/// - **Withholding is deemed paid evenly** across the four periods
///   (§ 6654(g)), so extra withholding late in the year retroactively cures
///   earlier quarters.
/// - **Estimated payments count when paid**, so a late one cannot fix an
///   earlier installment.
fn safe_harbor(
    params: &Params,
    figures: &HouseholdFigures,
    status: FilingStatus,
    total_liability: Amount,
    payments: &Payments,
    as_of: &str,
    warn: &mut Warnings,
) -> SafeHarbor {
    let sh = &params.safe_harbor.value;
    warn.note_pending("safe_harbor", &params.safe_harbor);

    // A refundable credit larger than the tax leaves nothing to pay ahead.
    let current_target = sh.current_year_pct.apply(total_liability.clamp_low());
    let mut targets = vec![SafeHarborTarget {
        id: "current_year".into(),
        label: format!("{} of current-year tax", percent(sh.current_year_pct)),
        amount: current_target,
        available: true,
    }];

    let mut prior_year_multiplier = None;
    let mut required = current_target;
    // The decision, captured where it is made — the explain prose composes
    // from this, never re-deriving the comparison.
    let mut binding = Binding::CurrentYear {
        multiplier: sh.current_year_pct,
        had_prior: figures.prior_year.is_some(),
    };

    match &figures.prior_year {
        Some(prior) => {
            // § 6654(d)(1)(C)(ii) substitutes $75,000 for a married individual
            // filing a separate return for THIS year (the year whose
            // installments are figured), so the current status keys it
            // (Pub. 505, "Higher income taxpayers").
            let threshold = *sh.high_income_agi_threshold.get(status);
            let high_income = prior.agi > threshold;
            let multiplier = if high_income {
                sh.prior_year_high_income_pct
            } else {
                sh.prior_year_pct
            };
            prior_year_multiplier = Some(multiplier);
            let prior_target = multiplier.apply(prior.total_tax);
            targets.push(SafeHarborTarget {
                id: "prior_year".into(),
                label: format!(
                    "{} of prior-year tax{}",
                    percent(multiplier),
                    if high_income {
                        format!(" (prior-year AGI over {threshold})")
                    } else {
                        String::new()
                    }
                ),
                amount: prior_target,
                available: true,
            });
            if prior_target < required {
                required = prior_target;
                binding = Binding::PriorYear {
                    multiplier,
                    high_income,
                    threshold,
                    total_tax: prior.total_tax,
                    agi: prior.agi,
                };
            }
            if prior.total_tax.is_zero() {
                warn.push(
                    "prior_year_zero_tax",
                    "prior_year.total_tax is zero — if the prior year was a full 12-month year \
                     with no tax liability, § 6654(e)(2) waives the penalty entirely; the \
                     prior-year target below is therefore $0 and may understate what is prudent",
                );
            }
        }
        None => {
            targets.push(SafeHarborTarget {
                id: "prior_year".into(),
                label: "prior-year safe harbor (needs prior_year.total_tax and .agi)".into(),
                amount: Amount::ZERO,
                available: false,
            });
            warn.push(
                "no_prior_year",
                "scenario has no `prior_year` block, so only the 90%-of-current-year safe \
                 harbor is available — add prior_year.total_tax and prior_year.agi (Form 1040 \
                 lines 24 and 11) to use the usually-cheaper 100%/110% prior-year target",
            );
        }
    }

    let binding_id = binding.id().to_string();
    let binding_label = targets
        .iter()
        .find(|t| t.id == binding_id)
        .map(|t| t.label.clone())
        .unwrap_or_default();

    let projected_payments = payments.total;
    let shortfall = (required - projected_payments).clamp_low();

    // § 6654(e)(1): the de-minimis test looks at tax less WITHHOLDING only.
    let de_minimis_applies = (total_liability - payments.withholding_credit) < sh.de_minimis;

    let due_dates = &params.estimated_tax_due_dates.value;
    let n = due_dates.len();
    let withholding_slices = payments.withholding_credit.split(n);
    let per_installment = sh.installment_pct.apply(required);

    let mut schedule = Vec::with_capacity(n);
    let mut cumulative_required = Amount::ZERO;
    let mut cumulative_withholding = Amount::ZERO;
    let mut scheduled_so_far = Amount::ZERO;
    for (i, due) in due_dates.iter().enumerate() {
        // The last installment absorbs rounding so the cumulative
        // requirement lands exactly on `required`.
        cumulative_required = if i + 1 == n {
            required
        } else {
            cumulative_required + per_installment
        };
        cumulative_withholding += withholding_slices[i];
        let credited = cumulative_withholding + figures.estimated_paid_by(due) + scheduled_so_far;
        let upcoming = due.as_str() >= as_of;
        let mut pay = Amount::ZERO;
        let status_str = if de_minimis_applies {
            // § 6654(e)(1) waives the penalty outright, so no installment is
            // "short" — reporting one would contradict the "covered" verdict
            // printed directly above it.
            "waived"
        } else if upcoming {
            pay = (cumulative_required - credited)
                .clamp_low()
                .round_up_dollar();
            scheduled_so_far += pay;
            "upcoming"
        } else if credited >= cumulative_required {
            "met"
        } else {
            "short"
        };
        schedule.push(Installment {
            due: due.clone(),
            cumulative_required,
            cumulative_credited: credited,
            status: status_str,
            pay,
        });
    }

    let schedule_total = schedule.iter().map(|i| i.pay).sum();

    // A payment dated outside the four installment periods still counts in
    // `payments.total` (and so reduces the shortfall) but is credited to no
    // installment, which would make the schedule and the shortfall disagree
    // without explanation.
    if let Some(last) = due_dates.last() {
        if figures
            .estimated_payments
            .iter()
            .any(|p| p.date.as_str() > last.as_str())
        {
            warn.push(
                "payment_outside_installments",
                format!(
                    "an estimated payment is dated after the final installment due date \
                     ({last}) — it still counts toward the projected balance, but § 6654 \
                     credits no installment for it, so the quarterly schedule and the \
                     shortfall will not reconcile"
                ),
            );
        }
    }

    if schedule.iter().any(|i| i.status == "short") {
        warn.push(
            "past_installment_short",
            "an installment whose due date has already passed was under its cumulative target — \
             a § 6654 penalty may already have accrued for that period. Additional WITHHOLDING \
             is spread evenly over the year and can still cure it; a catch-up estimated payment \
             cannot (it counts when paid)",
        );
    }

    let covered = de_minimis_applies || shortfall.is_zero();
    let explain = explain_safe_harbor(&binding, required, total_liability, payments, covered);

    SafeHarbor {
        targets,
        binding_id,
        binding_label,
        required,
        projected_payments,
        shortfall,
        de_minimis_threshold: sh.de_minimis,
        de_minimis_applies,
        status: if covered { "covered" } else { "short" },
        prior_year_multiplier,
        schedule,
        schedule_total,
        explain,
    }
}

/// Compose the [`SafeHarborExplain`] from the captured [`Binding`] decision:
/// the rule sentence is built from the SAME facts the target selection used,
/// so the prose and the arithmetic can never disagree. The engine owns every
/// sentence here — surfaces quote them verbatim rather than paraphrasing tax
/// rules.
fn explain_safe_harbor(
    binding: &Binding,
    required: Amount,
    total_liability: Amount,
    payments: &Payments,
    covered: bool,
) -> SafeHarborExplain {
    let (rule, prior_year_tax, prior_year_agi) = match binding {
        Binding::PriorYear {
            multiplier,
            high_income,
            threshold,
            total_tax,
            agi,
        } => {
            let compared = if *high_income {
                "was over"
            } else {
                "did not exceed"
            };
            let rule = format!(
                "the binding rule is the prior-year safe harbor at {}: prior-year AGI \
                 ({agi}) {compared} {threshold}, so the floor is {} × {total_tax} \
                 (prior-year total tax, Form 1040 line 24 less refundable credits) = \
                 {required}. Paying in at \
                 least that much avoids a § 6654 underpayment penalty no matter what this \
                 year's return finally owes",
                percent(*multiplier),
                percent(*multiplier),
            );
            (rule, Some(*total_tax), Some(*agi))
        }
        Binding::CurrentYear {
            multiplier,
            had_prior,
        } => {
            let tail = if *had_prior {
                " — smaller than the prior-year target, so it binds"
            } else {
                "; with no prior_year block in the scenario the (usually cheaper) \
                 prior-year target cannot be computed"
            };
            let rule = format!(
                "the binding rule is {} of this year's projected tax: {} × \
                 {total_liability} = {required}{tail}. Paying in at least that much \
                 avoids a § 6654 underpayment penalty",
                percent(*multiplier),
                percent(*multiplier),
            );
            (rule, None, None)
        }
    };
    let multiplier = binding.multiplier();
    // `prior_year_110` / `prior_year_100` / `current_year_90` — derived from the
    // params' own percentages, so a changed statute renames the id, never lies.
    let rule_id = format!("{}_{}", binding.id(), rule_suffix(multiplier));

    let plan = payments.withholding_plan.as_ref();
    let projected_withholding = WithholdingOutlook {
        ytd: payments.federal_withholding_ytd,
        remaining_regular: plan.map_or(Amount::ZERO, |p| p.remaining_regular),
        remaining_extra: plan.map_or(Amount::ZERO, |p| p.remaining_extra),
        planned_lump: if plan.is_some() {
            Amount::ZERO
        } else {
            payments.planned_additional_withholding
        },
        additional_medicare: payments.additional_medicare_withheld,
        backup: payments.backup_withholding,
        retirement: payments.retirement_withholding,
        total: payments.withholding_credit,
    };
    let shortfall_after_withholding = (required - payments.withholding_credit).clamp_low();

    // The per-check way to close the WHOLE shortfall through payroll instead of
    // vouchers — computable only when a plan supplies the remaining check count.
    // Reuses the withholding solver so the rounding contract (whole dollars,
    // rounded UP, never landing under) has exactly one implementation.
    let per_check_equivalent = match plan {
        Some(p) if !covered && p.remaining_checks > 0 => {
            super::withholding::solve(
                required,
                payments.total,
                Some(u32::from(p.remaining_checks)),
            )
            .per_period_additional
        }
        _ => None,
    };

    SafeHarborExplain {
        rule_id,
        rule,
        prior_year_tax,
        prior_year_agi,
        multiplier,
        floor: required,
        projected_withholding,
        shortfall_after_withholding,
        per_check_equivalent,
        withholding_timing_note: "withholding is deemed paid evenly across the year \
             (§ 6654(g)) no matter when it is actually withheld, so raising withholding any \
             time before Dec 31 retroactively covers the earlier quarters. The schedule's \
             1040-ES amounts are ONE way to close a gap; a withholding increase by year-end \
             is the other — only estimated payments are bound to the quarterly due dates \
             (they count when paid)"
            .into(),
    }
}

/// Name every unmodeled area the scenario actually touches. The rule: if a
/// field is non-zero and v0 knows it is approximating, it says so here.
#[allow(clippy::too_many_arguments)]
fn scope_warnings(
    params: &Params,
    figures: &HouseholdFigures,
    status: FilingStatus,
    capital: &Capital,
    passive: &Passive,
    deduction: &Deduction,
    tax: &TaxBreakdown,
    ctc: &Ctc,
    amt: &AmtAnalysis,
    warn: &mut Warnings,
) {
    warn.push(
        "state",
        "state income tax is not part of this federal estimate — a part-year \
         Massachusetts household can add the scenario's `ma` block for the MA \
         layer (computed and rendered separately); other states are not modeled",
    );
    warn.push(
        "v0_scope",
        "not modeled in v0: Schedule 1-A deductions (tips, overtime, car-loan interest, the \
         senior deduction), self-employment tax and its above-the-line adjustments, partial-year \
         HSA eligibility (the HSA limit assumes a full year of HDHP coverage), the 65+/blind \
         additional standard deduction, the non-itemizer charitable deduction, and Form 6251 \
         preference items other than private activity bond interest (ISO exercise, \
         depreciation adjustments) — AMT is otherwise computed in simplified form",
    );

    // Form 6251 is COMPUTED (simplified — see `estimate::amt`). When it binds
    // it is already in the liability above; say so with the comparison. The
    // preference items v0 can't see (ISO exercise, depreciation adjustments)
    // live in the unconditional v0_scope-style caveat here, because they
    // could turn a computed $0 into a real bill.
    if amt.amt.is_positive() {
        warn.push(
            "amt_applies",
            format!(
                "the Alternative Minimum Tax binds: tentative minimum tax {} exceeds the \
                 regular {} by {} — included in the total liability (Form 6251, simplified)",
                amt.tentative.money(),
                tax.before_credits.money(),
                amt.amt.money()
            ),
        );
    }
    if passive.activities.is_empty()
        && (!figures.schedule_e_net.is_zero() || !figures.schedule_e.is_empty())
    {
        warn.push(
            "qbi_pal_1411",
            "Schedule E is modeled as a single active-participation rental activity: the \
             § 469 passive-loss limit is applied (see below) but the § 199A QBI deduction, \
             Form 8582 ordering ACROSS multiple activities, and whether rental income is \
             § 1411 net investment income at all are not modeled",
        );
    } else if !passive.activities.is_empty() {
        warn.push(
            "qbi_pal_1411",
            format!(
                "Schedule E is modeled as {} active-participation rental activities sharing \
                 one § 469(i) special allowance (Form 8582 Part I), the household's unallowed \
                 loss allocated across them by Worksheet 5's ratio (see \
                 `passive_activities`); the § 199A QBI deduction, per-activity prior-year \
                 unallowed losses (the carried-in balance is one household figure), and \
                 whether rental income is § 1411 net investment income at all are not modeled",
                passive.activities.len()
            ),
        );
        let rows = passive
            .activities
            .iter()
            .map(|a| {
                format!(
                    "{}: net {}{}, allowed {}, suspended {}",
                    a.label,
                    a.net.money(),
                    if a.prior.is_zero() {
                        String::new()
                    } else {
                        format!(", prior unallowed {}", a.prior.money())
                    },
                    a.allowed.money(),
                    a.unallowed.money()
                )
            })
            .collect::<Vec<_>>()
            .join("; ");
        warn.push(
            "passive_activities",
            format!(
                "Form 8582 by activity — {rows}. The rows sum to the household result: {} \
                 allowed, {} suspended",
                passive.allowed.money(),
                passive.suspended_carryforward.money()
            ),
        );
        if passive.disposed {
            warn.push(
                "passive_disposition_all_activities",
                "rental_disposed releases EVERY activity's loss: the sale model (rental_sale, \
                 its depreciation proration and accumulated depreciation) spans all the \
                 worksheets, so a sale of ONE of several properties — § 469(g) releasing only \
                 that activity's losses, first against the others' net passive income — is \
                 not modeled; enter that year by hand",
            );
        }
    }
    if passive.disposed {
        // With a structured `rental_sale` the gain or loss IS computed (and
        // named in its own `rental_sale_*` warning), so the hand-entry
        // instruction applies only to a bare `rental_disposed`.
        let sale_note = if figures.rental_sale.is_some() {
            "The sale's own gain or loss is computed from `rental_sale` — see the \
             `rental_sale_*` warning"
        } else {
            "Enter the sale's capital gain in `long_term_gains` (or add a `rental_sale` \
             block to have it computed) — its § 1250 unrecaptured depreciation (taxed up \
             to 25%) and the gain itself are NOT computed from a bare `rental_disposed`"
        };
        warn.push(
            "passive_loss_released_on_disposition",
            format!(
                "the rental was disposed of in a fully-taxable sale (§ 469(g)): {} of \
                 passive loss is released as NON-passive this year — {} carried in from \
                 prior years plus {} of this year's own rental loss — and deducts against \
                 all income ({} net rental result reaches AGI). {sale_note}",
                passive.released.money(),
                passive.prior_suspended.money(),
                (-passive.rental_net).clamp_low().money(),
                passive.allowed.money(),
            ),
        );
    }
    // Only a genuinely passive activity that suspends a loss this year — not a
    // non-passive (REP) rental whose opening balance simply carries through.
    if !passive.non_passive && passive.suspended_carryforward.is_positive() {
        let allowed_loss = if passive.allowed.is_negative() {
            passive.allowed.abs()
        } else {
            Amount::ZERO
        };
        warn.push(
            "passive_loss_suspended",
            format!(
                "the rental is a passive activity (§ 469): of its loss, {} is allowed against \
                 other income this year through the {} special allowance (phased out by MAGI \
                 of {}) and {} is SUSPENDED and carries forward — released only against future \
                 passive income or when the property is sold. Set real_estate_professional or \
                 model the sale to release it",
                allowed_loss.money(),
                passive.special_allowance.money(),
                passive.allowance_magi.money(),
                passive.suspended_carryforward.money(),
            ),
        );
    }
    // A MFS passive rental loss — allowed OR suspended — carries the lived-apart
    // ambiguity the § 469(i) allowance depends on, so caveat it whenever a loss is
    // in play (the allowance is only relevant to a loss), not just on suspension.
    let passive_loss_in_play = !passive.non_passive
        && !passive.disposed
        && (passive.allowed.is_negative() || passive.suspended_carryforward.is_positive());
    if matches!(status, FilingStatus::Mfs) && passive_loss_in_play {
        warn.push(
            "mfs_passive_allowance",
            "the § 469(i) special allowance used here ($12,500) assumes married-filing-\
             separately spouses who lived APART the entire year — if you lived together at \
             any time the allowance is $0 and the whole loss suspends; the scenario cannot \
             express which, so verify against Pub. 925",
        );
    }
    if !capital.carryforward_to_next_year.is_zero() {
        warn.push(
            "carryforward_generated",
            format!(
                "{} of capital loss exceeds this year's {} allowance and carries forward to \
                 next year ({} short-term, {} long-term — record each in next year's \
                 `short_term_loss_carryforward` / `long_term_loss_carryforward`)",
                capital.carryforward_to_next_year,
                capital.loss_cap,
                capital.short_term_carryforward_to_next_year,
                capital.long_term_carryforward_to_next_year,
            ),
        );
    }
    if figures.wages
        > params
            .additional_medicare_tax
            .value
            .employer_withholding_threshold
        && figures.additional_medicare_withheld.is_zero()
    {
        warn.push(
            "additional_medicare_withholding",
            format!(
                "household wages exceed {}, the point at which an employer must withhold the \
                 0.9% Additional Medicare Tax from an INDIVIDUAL's pay, but \
                 no Additional Medicare withholding is on file. If one earner is over that \
                 line the withholding exists, is credited on Form 8959, and shows in W-2 box 6 \
                 (NOT box 2) — so the balance due below is overstated until it is recorded. \
                 `tax pull --only withholding` fills `additional_medicare_withheld` from the \
                 linked payroll provider's paystub once that employer starts withholding; \
                 another employer's share goes in `unlinked_additional_medicare_withheld`. If \
                 each earner is under the line, zero is right",
                params
                    .additional_medicare_tax
                    .value
                    .employer_withholding_threshold
            ),
        );
    }
    if ctc.additional.amount.is_positive() {
        warn.push(
            "actc_earned_income",
            "the refundable Additional Child Tax Credit counts W-2 box-1 wages (plus any \
             taxable dependent care benefits) as earned income — self-employment earnings and an elected nontaxable combat-pay amount \
             are not modeled, and every child in `dependents_ctc` is assumed to carry the \
             valid SSN § 24(h)(7) requires",
        );
    }
    if deduction.chosen == DeductionKind::Itemized {
        warn.push(
            "itemized_limits",
            "itemized amounts are taken as given above their floors and caps: the charitable \
             AGI ceilings (60% cash / 30% / 20%), the $750,000 mortgage acquisition-debt limit \
             (supply `mortgage_interest` already limited), and the § 1411 deductions properly \
             allocable to investment income are not modeled",
        );
        if status == FilingStatus::Mfs {
            warn.push(
                "mfs_itemizing",
                "itemizing while married filing separately requires BOTH spouses to itemize \
                 (the other spouse's standard deduction becomes zero) — model that before \
                 acting on this result",
            );
        }
        // The 2/37 haircut is measured against taxable income *before* the
        // itemized deductions came off, so a filer whose deductions straddle
        // the 37% threshold is exposed even though their final taxable income
        // sits below it. Compare on the pre-deduction figure, and read the top
        // rate from the bracket table rather than hardcoding it.
        let top_rate = params.top_rate(status);
        if params.marginal_rate(
            status,
            tax.taxable_income + deduction.amount + tax.qbi_deduction,
        ) == top_rate
        {
            warn.push(
                "itemized_benefit_cap",
                format!(
                    "at the {} marginal rate OBBBA caps the benefit of itemized deductions at 35 \
                     cents per dollar (the 2/37 haircut) — not modeled, so tax here is slightly \
                     understated",
                    percent(top_rate)
                ),
            );
        }
    }
}

#[cfg(test)]
mod tests;
