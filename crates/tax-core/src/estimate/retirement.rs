//! Tax-advantaged accounts: the **above-the-line HSA and IRA deductions** and
//! the **contribution headroom** nudge. Pure functions (no I/O; the engine
//! house rule).
//!
//! - [`hsa_deduction`] — Form 8889: contributions made outside payroll are
//!   deductible up to the § 223 limit left after payroll and employer
//!   contributions (which box-1 wages already exclude, so they are never
//!   deducted twice).
//! - [`ira_deduction`] — § 219: each traditional IRA's deduction limit after
//!   the active-participant phaseout (§ 219(g)), including the spousal band for
//!   a joint filer whose spouse is covered (§ 219(g)(7)), capped by
//!   compensation (§ 219(b)(1)(B), § 219(c) for the spousal IRA); and the
//!   direct Roth limit (§ 408A(c)(3)) the backdoor note compares against.
//! - [`analyze`] — the year-end nudge: for the accounts the household
//!   participates in, the room left and the tax it would save to use it (room
//!   × the marginal ordinary rate). Only participating accounts appear (a
//!   scenario that never mentions retirement gets no nudge). The nudge is
//!   informational; it informs, it does not advise.

use super::amount::{Amount, Rate};
use super::engine::Warnings;
use super::params::{HsaLimits, IraParams, PhaseoutBand};
use super::scenario::{HouseholdFigures, HsaCoverage, IraFigures, IraHolder};
use super::FilingStatus;

// ---------------------------------------------------------------- HSA ----

/// The HSA adjustment (Form 8889). `limit` is the § 223 limit for the
/// coverage tier plus the age-55 catch-ups; `payroll` (W-2 box 12 code W) is
/// already out of box-1 wages and only uses up the limit; `deductible` is the
/// part of `direct` the remaining limit allows.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HsaDeduction {
    pub coverage: HsaCoverage,
    /// Coverage limit + `catch_up_holders` × the catch-up; zero without coverage.
    pub limit: Amount,
    /// Catch-ups counted (capped at one per return unless joint).
    pub catch_up_holders: u32,
    /// Payroll and employer contributions (`hsa_contributed`).
    pub payroll: Amount,
    /// Contributions made outside payroll (`hsa_contributed_direct`).
    pub direct: Amount,
    /// Form 8889 line 13: what reduces AGI.
    pub deductible: Amount,
    /// Contributions over the limit (payroll + direct − limit), floored at zero.
    pub excess: Amount,
}

impl HsaDeduction {
    /// All contributions toward the limit.
    pub fn contributed(&self) -> Amount {
        self.payroll + self.direct
    }

    /// The wire shape of this block — the one serializer, owned beside the
    /// fields so a new field lands in the DTO with them.
    pub fn json(&self) -> serde_json::Value {
        serde_json::json!({
            "coverage": match self.coverage {
                HsaCoverage::None => "none",
                HsaCoverage::SelfOnly => "self_only",
                HsaCoverage::Family => "family",
            },
            "limit": self.limit.money(),
            "catch_up_holders": self.catch_up_holders,
            "payroll": self.payroll.money(),
            "direct": self.direct.money(),
            "deductible": self.deductible.money(),
            "excess": self.excess.money(),
        })
    }
}

/// Form 8889's deduction for the figures' HSA contributions. v0
/// simplifications, named in docs/estimation.md: a full year of HDHP coverage
/// (no last-month rule or partial-year proration), and one limit for the return
/// (two spouses with separate self-only plans each have their own).
pub(super) fn hsa_deduction(
    figures: &HouseholdFigures,
    status: FilingStatus,
    limits: &HsaLimits,
    warn: &mut Warnings,
) -> HsaDeduction {
    let base = match figures.hsa_coverage {
        HsaCoverage::None => None,
        HsaCoverage::SelfOnly => Some(limits.self_only),
        HsaCoverage::Family => Some(limits.family),
    };
    let max_holders = if status == FilingStatus::Mfj { 2 } else { 1 };
    let catch_up_holders = figures.hsa_catch_up_holders.min(max_holders);
    if figures.hsa_catch_up_holders > max_holders {
        warn.push_joined(
            "hsa_catch_up_capped",
            format!(
                "hsa_catch_up_holders is {} but a {} return has one HSA account holder — \
                 one age-55 catch-up is counted",
                figures.hsa_catch_up_holders,
                status.label()
            ),
        );
    }
    let limit = base.map_or(Amount::ZERO, |b| {
        b + Amount::from_cents(limits.catch_up_55.cents() * i64::from(catch_up_holders))
    });
    let payroll = figures.hsa_contributed;
    let direct = figures.hsa_contributed_direct;
    let deductible = direct.min((limit - payroll).clamp_low());
    let excess = (payroll + direct - limit).clamp_low();
    if excess.is_positive() {
        warn.push_joined(
            "hsa_excess_contribution",
            format!(
                "HSA contributions of {} exceed the {} limit by {} — the excess is not \
                 deductible (an employer's excess is taxable wages) and draws the 6% § 4973 \
                 excise each year it stays in the account, unless it and its earnings come \
                 out by the filing deadline",
                (payroll + direct).money(),
                limit.money(),
                excess.money()
            ),
        );
    }
    if status == FilingStatus::Mfs
        && figures.hsa_coverage == HsaCoverage::Family
        && direct.is_positive()
    {
        warn.push_joined(
            "hsa_family_limit_shared",
            "with family HDHP coverage, spouses share one family limit (§ 223(b)(5)) — \
             divided equally unless they agree otherwise; this separate return uses the \
             whole family limit, which overstates the room if the other spouse also \
             contributes",
        );
    }
    HsaDeduction {
        coverage: figures.hsa_coverage,
        limit,
        catch_up_holders,
        payroll,
        direct,
        deductible,
        excess,
    }
}

// ---------------------------------------------------------------- IRA ----

/// Whose IRA.
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, serde::Serialize, serde::Deserialize,
)]
#[serde(rename_all = "lowercase")]
pub enum IraOwner {
    Taxpayer,
    Spouse,
}

impl IraOwner {
    pub const BOTH: [IraOwner; 2] = [IraOwner::Taxpayer, IraOwner::Spouse];

    pub fn as_str(self) -> &'static str {
        match self {
            IraOwner::Taxpayer => "taxpayer",
            IraOwner::Spouse => "spouse",
        }
    }
}

/// Which § 219(g) band reduced the deduction limit, if any.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum IraPhaseout {
    /// Neither the holder nor a spouse is an active participant: no phaseout.
    None,
    /// The holder is an active participant (§ 219(g)(3)(B)).
    ActiveParticipant,
    /// The holder is not covered but the spouse is (§ 219(g)(7) on a joint
    /// return; the MFS band on a separate one).
    SpouseCovered,
}

impl IraPhaseout {
    pub fn as_str(self) -> &'static str {
        match self {
            IraPhaseout::None => "none",
            IraPhaseout::ActiveParticipant => "active_participant",
            IraPhaseout::SpouseCovered => "spouse_covered",
        }
    }
}

/// One traditional IRA on the return.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IraHolderDeduction {
    pub owner: IraOwner,
    pub contributed: Amount,
    /// The § 219(b)(5) dollar limit: the base plus the age-50 catch-up.
    pub limit: Amount,
    /// `limit` capped by compensation (§ 219(b)(1)(B); on a joint return the
    /// combined compensation less the other spouse's contribution, § 219(c)).
    pub contribution_limit: Amount,
    pub phaseout: IraPhaseout,
    /// The band applied (`None` when no phaseout applies).
    pub band: Option<(Amount, Amount)>,
    /// The § 219(g) deduction limit: `limit` after the phaseout, capped by
    /// `contribution_limit`.
    pub deduction_limit: Amount,
    /// Schedule 1 line 20 for this IRA.
    pub deductible: Amount,
    /// Contributed within the contribution limit but over the deduction
    /// limit — Form 8606 basis.
    pub nondeductible: Amount,
    /// Contributed over the contribution limit (§ 4973 excess).
    pub excess: Amount,
    /// The direct Roth contribution limit at this MAGI (§ 408A(c)(3)),
    /// capped by `contribution_limit` — shared with any traditional
    /// contribution.
    pub roth_limit: Amount,
}

impl IraHolderDeduction {
    /// Contribution room left this year (traditional or Roth — one shared limit).
    pub fn remaining(&self) -> Amount {
        (self.contribution_limit - self.contributed).clamp_low()
    }

    /// The part of [`Self::remaining`] that would be deductible.
    pub fn deductible_remaining(&self) -> Amount {
        (self.deduction_limit - self.deductible)
            .clamp_low()
            .min(self.remaining())
    }

    /// The deduction is reduced by the phaseout below the contribution limit.
    pub fn phased_out(&self) -> bool {
        self.deduction_limit < self.contribution_limit
    }

    /// The backdoor-Roth note, when the phaseout has cut the deduction: what a
    /// direct Roth contribution allows at this MAGI, and the route past it.
    pub fn backdoor_note(&self) -> Option<String> {
        if !self.phased_out() || self.contribution_limit.is_zero() {
            return None;
        }
        let who = match self.owner {
            IraOwner::Taxpayer => "the taxpayer's",
            IraOwner::Spouse => "the spouse's",
        };
        let cut = if self.deduction_limit.is_zero() {
            "fully phased out".to_string()
        } else {
            format!("limited to {}", self.deduction_limit.money())
        };
        Some(if self.roth_limit >= self.contribution_limit {
            format!(
                "{who} traditional IRA deduction is {cut} at this MAGI, but a direct Roth \
                 contribution of up to {} is open — no backdoor needed",
                self.contribution_limit.money()
            )
        } else {
            format!(
                "{who} traditional IRA deduction is {cut} and a direct Roth contribution is \
                 limited to {} at this MAGI; the backdoor Roth — a nondeductible traditional \
                 contribution (Form 8606 basis) converted to Roth — reaches the full {}. The \
                 conversion is taxed pro rata against every pre-tax traditional, SEP and \
                 SIMPLE IRA balance at year end (Form 8606 line 6, \
                 `ira.{}.year_end_value`)",
                self.roth_limit.money(),
                self.contribution_limit.money(),
                self.owner.as_str()
            )
        })
    }
}

/// The IRA adjustment (Schedule 1 line 20): one entry per IRA on the return.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IraDeduction {
    /// § 219(g)(3)(A) modified AGI: AGI before this deduction and before the
    /// student-loan interest deduction. The year's taxable IRA conversions
    /// and distributions are in it.
    pub magi: Amount,
    /// The Roth limit's MAGI: `magi` less the Roth conversion income in it
    /// (§ 408A(c)(3)(B)(i); Pub 590-A Worksheet 2-1 line 2).
    pub roth_magi: Amount,
    pub holders: Vec<IraHolderDeduction>,
    pub total: Amount,
}

impl IraDeduction {
    /// The wire shape of this block — the one serializer, owned beside the
    /// fields so a new field lands in the DTO with them.
    pub fn json(&self) -> serde_json::Value {
        serde_json::json!({
            "magi": self.magi.money(),
            "roth_magi": self.roth_magi.money(),
            "holders": self.holders.iter().map(|h| serde_json::json!({
                "owner": h.owner.as_str(),
                "contributed": h.contributed.money(),
                "limit": h.limit.money(),
                "contribution_limit": h.contribution_limit.money(),
                "phaseout": h.phaseout.as_str(),
                "phaseout_start": h.band.map(|b| b.0.money()),
                "phaseout_end": h.band.map(|b| b.1.money()),
                "deduction_limit": h.deduction_limit.money(),
                "deductible": h.deductible.money(),
                "nondeductible": h.nondeductible.money(),
                "excess": h.excess.money(),
                "roth_limit": h.roth_limit.money(),
            })).collect::<Vec<_>>(),
            "total": self.total.money(),
        })
    }
}

/// A dollar limit after a § 219(g)(2) phaseout over `band`: reduced by
/// limit × (MAGI − start) ÷ width, the reduction rounded DOWN to the rounding
/// step (so the limit rounds up), and never below the minimum unless it
/// reaches zero (§ 219(g)(2)(B)-(C); § 408A(c)(3)(A) applies the same rules).
pub fn phased_limit(limit: Amount, magi: Amount, band: PhaseoutBand, p: &IraParams) -> Amount {
    if magi <= band.start {
        return limit;
    }
    if magi >= band.end {
        return Amount::ZERO;
    }
    let width = (band.end - band.start).cents().max(1) as i128;
    let raw = limit.cents() as i128 * (magi - band.start).cents() as i128 / width;
    let step = p.reduction_rounding.cents().max(1) as i128;
    let reduction = Amount::from_cents((raw / step * step) as i64);
    let reduced = (limit - reduction).clamp_low();
    if reduced.is_positive() && reduced < p.minimum_reduced_limit {
        p.minimum_reduced_limit
    } else {
        reduced
    }
}

/// One IRA on the return before any MAGI is known: its dollar limit, its
/// compensation-capped contribution limit, and the § 219(g) band that can
/// cut its deduction. [`ira_deduction`] applies the MAGI; Form 8606
/// (`estimate::form_8606`) reads the band to know whether the year's
/// contribution "may not be fully deductible" (Pub 590-B, Worksheet 1-1).
#[derive(Debug, Clone)]
pub struct IraOnReturn<'a> {
    pub owner: IraOwner,
    pub holder: &'a IraHolder,
    /// The § 219(b)(5) dollar limit: the base plus the age-50 catch-up.
    pub limit: Amount,
    /// `limit` capped by compensation (§ 219(b)(1)(B), § 219(c)).
    pub contribution_limit: Amount,
    pub phaseout: IraPhaseout,
    pub band: Option<PhaseoutBand>,
}

impl IraOnReturn<'_> {
    /// The year's contribution within the contribution limit — deductible
    /// or not; the excess is left out (it draws its own warning).
    pub fn within_limit(&self) -> Amount {
        self.holder.contributed.min(self.contribution_limit)
    }
}

/// Married for the phaseouts: a joint or separate return, unless the
/// separate filers lived apart all year (§ 219(g)(4)).
fn treated_married(ira: &IraFigures, status: FilingStatus) -> bool {
    let lived_apart = status == FilingStatus::Mfs && ira.lived_apart_all_year;
    matches!(status, FilingStatus::Mfj | FilingStatus::Mfs) && !lived_apart
}

/// The status whose bands apply: a separate-filing couple who lived apart
/// all year are unmarried for both phaseouts (§ 219(g)(4), § 408A(c)(3)(C)).
fn band_status(ira: &IraFigures, status: FilingStatus) -> FilingStatus {
    if status == FilingStatus::Mfs && ira.lived_apart_all_year {
        FilingStatus::Single
    } else {
        status
    }
}

/// The spouse an `ira` block leaves out: no IRA, no workplace plan.
static UNSTATED: IraHolder = IraHolder {
    contributed: Amount::ZERO,
    active_participant: false,
    age_50_plus: false,
    basis_carryforward: Amount::ZERO,
    contributed_after_year_end: Amount::ZERO,
    conversions: Vec::new(),
    distributions: Vec::new(),
    year_end_value: None,
    broker_match: Amount::ZERO,
    year_end_reading: None,
};

/// The IRAs on the return, in deduction order: the taxpayer's, then — on a
/// joint return whose `ira` block names one — the spouse's. A separate,
/// single or head-of-household return carries the taxpayer's alone.
/// `compensation` is the return's wages (§ 219(f)(1)).
pub fn iras_on_return<'a>(
    ira: &'a IraFigures,
    status: FilingStatus,
    compensation: Amount,
    p: &IraParams,
) -> Vec<IraOnReturn<'a>> {
    let married = treated_married(ira, status);
    let band_status = band_status(ira, status);
    let spouse = ira.spouse.as_ref().unwrap_or(&UNSTATED);
    let mut owners = vec![(IraOwner::Taxpayer, &ira.taxpayer, spouse)];
    if status == FilingStatus::Mfj {
        if let Some(spouse) = &ira.spouse {
            owners.push((IraOwner::Spouse, spouse, &ira.taxpayer));
        }
    }
    // § 219(c)(1)(B)(ii): on a joint return the second IRA's compensation is
    // the combined compensation less the first one's contribution.
    let mut compensation_left = compensation.clamp_low();
    owners
        .into_iter()
        .map(|(owner, holder, other)| {
            let limit = p.contribution_limit
                + if holder.age_50_plus {
                    p.catch_up_50
                } else {
                    Amount::ZERO
                };
            let contribution_limit = limit.min(compensation_left);
            compensation_left =
                (compensation_left - holder.contributed.min(contribution_limit)).clamp_low();
            let (phaseout, band) = if holder.active_participant {
                (
                    IraPhaseout::ActiveParticipant,
                    Some(*p.active_participant_phaseout.get(band_status)),
                )
            } else if married && other.active_participant {
                let band = if status == FilingStatus::Mfj {
                    p.spouse_covered_phaseout
                } else {
                    *p.active_participant_phaseout.get(FilingStatus::Mfs)
                };
                (IraPhaseout::SpouseCovered, Some(band))
            } else {
                (IraPhaseout::None, None)
            };
            IraOnReturn {
                owner,
                holder,
                limit,
                contribution_limit,
                phaseout,
                band,
            }
        })
        .collect()
}

/// The § 219 deduction for the figures' traditional IRAs, or `None` when the
/// scenario carries no `ira` block. `magi` is § 219(g)(3)(A) modified AGI,
/// with the year's taxable IRA conversions and distributions in it (as
/// Pub 590-B Worksheet 1-1 figures them); `conversion_income` is the part of
/// `magi` that is Roth conversion income (§ 408A(d)(3)), which the Roth
/// limit's MAGI leaves out (§ 408A(c)(3)(B)(i)); `compensation` is the
/// return's wages (§ 219(f)(1)).
pub(super) fn ira_deduction(
    figures: &HouseholdFigures,
    status: FilingStatus,
    magi: Amount,
    conversion_income: Amount,
    compensation: Amount,
    p: &IraParams,
    warn: &mut Warnings,
) -> Option<IraDeduction> {
    let ira = figures.ira.as_ref()?;
    let band_status = band_status(ira, status);
    let married = treated_married(ira, status);
    let spouse = ira.spouse.as_ref().unwrap_or(&UNSTATED);
    // § 408A(c)(3)(B)(i): AGI as under § 219(g)(3), less the conversion income.
    let roth_magi = magi - conversion_income;

    if married && ira.spouse.is_none() && !ira.taxpayer.active_participant {
        warn.push_joined(
            "ira_spouse_unstated",
            "the `ira` block names no spouse, so the spouse is taken to have no workplace \
             plan — if the spouse is covered, the taxpayer's deduction phases out over the \
             spouse-covered band (§ 219(g)(7)); add `ira.spouse`",
        );
    }
    if status != FilingStatus::Mfj {
        let mut ignored = Vec::new();
        if spouse.contributed.is_positive() {
            ignored.push(format!("contributed ({})", spouse.contributed.money()));
        }
        ignored.extend(
            spouse
                .form_8606_fields_set()
                .into_iter()
                .map(str::to_string),
        );
        if !ignored.is_empty() {
            warn.push_joined(
                "ira_spouse_not_on_this_return",
                format!(
                    "ira.spouse sets {} — the spouse's IRA is deducted, and its Form 8606 \
                     filed, only on a joint return, not on this {} return",
                    ignored.join(", "),
                    status.label()
                ),
            );
        }
    }

    let mut holders = Vec::new();
    for on in iras_on_return(ira, status, compensation, p) {
        let IraOnReturn {
            owner,
            holder,
            limit,
            contribution_limit,
            phaseout,
            band,
        } = on;
        let deduction_limit = band
            .map_or(limit, |b| phased_limit(limit, magi, b, p))
            .min(contribution_limit);
        let deductible = holder.contributed.min(deduction_limit);
        let within = holder.contributed.min(contribution_limit);
        let nondeductible = (within - deductible).clamp_low();
        let excess = (holder.contributed - contribution_limit).clamp_low();
        let roth_limit = phased_limit(limit, roth_magi, *p.roth_phaseout.get(band_status), p)
            .min(contribution_limit);

        let who = owner.as_str();
        if excess.is_positive() {
            warn.push_joined(
                "ira_excess_contribution",
                format!(
                    "the {who}'s IRA contribution of {} exceeds the {} limit (the dollar limit, \
                     capped by compensation) by {} — the excess draws the 6% § 4973 excise each \
                     year it stays, unless it and its earnings come out by the filing deadline",
                    holder.contributed.money(),
                    contribution_limit.money(),
                    excess.money()
                ),
            );
        }
        if nondeductible.is_positive() {
            warn.push_joined(
                "ira_deduction_limited",
                format!(
                    "the {who}'s IRA deduction is limited to {} at MAGI {} ({} phaseout), so {} \
                     of the contribution is nondeductible — report it on Form 8606 as basis",
                    deduction_limit.money(),
                    magi.money(),
                    phaseout.as_str().replace('_', "-"),
                    nondeductible.money()
                ),
            );
        }
        holders.push(IraHolderDeduction {
            owner,
            contributed: holder.contributed,
            limit,
            contribution_limit,
            phaseout,
            band: band.map(|b| (b.start, b.end)),
            deduction_limit,
            deductible,
            nondeductible,
            excess,
            roth_limit,
        });
    }
    let total = holders.iter().map(|h| h.deductible).sum();
    Some(IraDeduction {
        magi,
        roth_magi,
        holders,
        total,
    })
}

// ----------------------------------------------------------- headroom ----

/// A tax-advantaged account the headroom nudge tracks — a closed set, so it is a
/// sum type rather than a bare string (`as_str` is used only at the DTO boundary).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Account {
    Traditional401k,
    Hsa,
    /// A traditional IRA — the taxpayer's or the spouse's.
    Ira(IraOwner),
}

impl Account {
    /// The account's name in prose.
    pub fn label(self) -> &'static str {
        match self {
            Account::Traditional401k => "401(k)",
            Account::Hsa => "HSA",
            Account::Ira(IraOwner::Taxpayer) => "IRA",
            Account::Ira(IraOwner::Spouse) => "spouse's IRA",
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Account::Traditional401k => "401k",
            Account::Hsa => "hsa",
            Account::Ira(IraOwner::Taxpayer) => "ira",
            Account::Ira(IraOwner::Spouse) => "ira_spouse",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AccountHeadroom {
    pub account: Account,
    pub limit: Amount,
    pub contributed: Amount,
    /// Room left this year, floored at zero.
    pub remaining: Amount,
    /// The part of `remaining` that would be deductible (or pretax). Equal to
    /// `remaining` for the 401(k) and HSA; for an IRA past the § 219(g)
    /// phaseout it is smaller — the rest could only go in nondeductible (or Roth).
    pub deductible_remaining: Amount,
    /// Tax saved by using the deductible room — `deductible_remaining × marginal`.
    pub tax_saving_if_maxed: Amount,
    /// The backdoor-Roth note for an IRA whose deduction is phased out.
    pub note: Option<String>,
}

impl AccountHeadroom {
    /// Room only a nondeductible (or Roth) contribution can use: the IRA room
    /// past the § 219(g) deduction limit. Zero for the 401(k) and HSA.
    pub fn nondeductible_remaining(&self) -> Amount {
        (self.remaining - self.deductible_remaining).clamp_low()
    }

    /// The Roth route for the room past the deduction: that room and the
    /// prose naming the route. `Some` exactly when such room exists — the
    /// backdoor note covers every phased-out IRA, and should it ever be
    /// missing the room still surfaces under a plain statement of the limit.
    pub fn roth_route(&self) -> Option<(Amount, &str)> {
        let room = self.nondeductible_remaining();
        room.is_positive().then(|| {
            (
                room,
                self.note.as_deref().unwrap_or(
                    "this IRA room is past the § 219(g) deduction limit — it takes only a \
                     nondeductible or Roth contribution",
                ),
            )
        })
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RetirementHeadroom {
    /// Only the accounts the household participates in (`has_401k`, HSA
    /// coverage, an `ira` block).
    pub accounts: Vec<AccountHeadroom>,
    pub total_remaining: Amount,
    pub total_tax_saving: Amount,
}

impl RetirementHeadroom {
    /// The room whose contribution lowers this year's tax — `total_remaining`
    /// less the IRA room past the deduction phaseout. `total_tax_saving` is
    /// this room valued at the marginal rate.
    pub fn deductible_remaining(&self) -> Amount {
        self.accounts.iter().map(|a| a.deductible_remaining).sum()
    }

    /// The room past the IRA deduction phaseout — the rest of
    /// `total_remaining`, usable only nondeductibly or as Roth.
    pub fn nondeductible_remaining(&self) -> Amount {
        self.accounts
            .iter()
            .map(AccountHeadroom::nondeductible_remaining)
            .sum()
    }

    /// Which accounts `total_remaining` counts — stated here, where the
    /// headroom is computed, so a consumer quoting the room never carries a
    /// stale copy of the coverage.
    pub fn coverage_note(&self) -> String {
        let counted: Vec<&str> = self.accounts.iter().map(|a| a.account.label()).collect();
        let counted = match counted.as_slice() {
            [] => {
                "no account (the scenario marks no 401(k), HSA or IRA as participating)".to_string()
            }
            [one] => format!("the {one} the scenario marks as participating"),
            [init @ .., last] => format!(
                "the {} and {last} the scenario marks as participating",
                init.join(", ")
            ),
        };
        let ira = if self
            .accounts
            .iter()
            .any(|a| matches!(a.account, Account::Ira(_)))
        {
            ""
        } else {
            "; IRA room counts only when the scenario carries an `ira` block"
        };
        format!("contribution room counts {counted}{ira}")
    }
}

/// Contribution room left in the accounts the household participates in, and
/// the tax it would save to use the deductible part of it (room × the marginal
/// ordinary rate). Only participating accounts are emitted: a 401(k) when
/// `has_401k`, an HSA when `hsa_coverage` is not `None` (HSA eligibility
/// requires HDHP coverage), and each IRA on the return when the scenario
/// carries an `ira` block. `hsa` and `ira` are the engine's adjustments, so
/// the room is measured against the limits the deduction applied. v0 simplifications, named in the docs: the
/// 401(k) limit is applied ONCE (the primary earner's), and the saving uses
/// the current marginal rate.
pub fn analyze(
    figures: &HouseholdFigures,
    hsa: &HsaDeduction,
    ira: Option<&IraDeduction>,
    elective_deferral_401k: Amount,
    marginal: Rate,
) -> RetirementHeadroom {
    let pretax = |account, limit: Amount, contributed: Amount| {
        let remaining = (limit - contributed).clamp_low();
        AccountHeadroom {
            account,
            limit,
            contributed,
            remaining,
            deductible_remaining: remaining,
            tax_saving_if_maxed: marginal.apply(remaining),
            note: None,
        }
    };

    let mut accounts = Vec::new();
    if figures.has_401k {
        accounts.push(pretax(
            Account::Traditional401k,
            elective_deferral_401k,
            figures.retirement_401k_contributed,
        ));
    }
    if hsa.coverage != HsaCoverage::None {
        accounts.push(pretax(Account::Hsa, hsa.limit, hsa.contributed()));
    }
    if let Some(ira) = ira {
        for h in &ira.holders {
            let deductible_remaining = h.deductible_remaining();
            debug_assert!(
                deductible_remaining >= h.remaining() || h.backdoor_note().is_some(),
                "IRA room past the deduction limit always carries the backdoor note"
            );
            accounts.push(AccountHeadroom {
                account: Account::Ira(h.owner),
                limit: h.contribution_limit,
                contributed: h.contributed,
                remaining: h.remaining(),
                deductible_remaining,
                tax_saving_if_maxed: marginal.apply(deductible_remaining),
                note: h.backdoor_note(),
            });
        }
    }

    let total_remaining = accounts.iter().map(|a| a.remaining).sum();
    let total_tax_saving = accounts.iter().map(|a| a.tax_saving_if_maxed).sum();
    RetirementHeadroom {
        accounts,
        total_remaining,
        total_tax_saving,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::estimate::engine::{compute, Estimate};
    use crate::estimate::params::Params;
    use crate::estimate::scenario::Scenario;
    use serde_json::{json, Value};

    const AS_OF: &str = "2026-10-01";

    /// A scenario from a JSON object of figures (the schema line is added).
    fn scenario(mut v: Value) -> Scenario {
        v["schema"] = json!("estimate-scenario/v1");
        Scenario::from_value(&v, 2026, "test").unwrap()
    }

    fn estimate(v: Value) -> Estimate {
        compute(&Params::load(2026).unwrap(), &scenario(v), AS_OF)
    }

    fn headroom(v: Value, marginal: &str) -> RetirementHeadroom {
        let s = scenario(v);
        let p = Params::load(2026).unwrap();
        let e = compute(&p, &s, AS_OF);
        analyze(
            &s.effective_figures(),
            &e.adjustments.hsa,
            e.adjustments.ira.as_ref(),
            p.elective_deferral_401k.value,
            Rate::parse(marginal).unwrap(),
        )
    }

    fn account(h: &RetirementHeadroom, a: Account) -> Option<&AccountHeadroom> {
        h.accounts.iter().find(|x| x.account == a)
    }

    fn d(dollars: i64) -> Amount {
        Amount::from_dollars(dollars)
    }

    fn has_warning(e: &Estimate, code: &str) -> bool {
        e.warnings.iter().any(|w| w.code == code)
    }

    fn ira(e: &Estimate, owner: IraOwner) -> &IraHolderDeduction {
        e.adjustments
            .ira
            .as_ref()
            .expect("ira block")
            .holders
            .iter()
            .find(|h| h.owner == owner)
            .expect("holder")
    }

    // ------------------------------------------------------------ HSA ----

    #[test]
    fn a_direct_hsa_contribution_reduces_agi() {
        let e = estimate(json!({ "filing_status": "single", "wages": "90000",
            "hsa_coverage": "self_only", "hsa_contributed_direct": "3000" }));
        assert_eq!(e.adjustments.hsa.limit, d(4_400));
        assert_eq!(e.adjustments.hsa.deductible, d(3_000));
        assert_eq!(e.adjustments.total, d(3_000));
        assert_eq!(e.agi, d(87_000));
    }

    #[test]
    fn payroll_and_employer_hsa_money_is_never_deducted_but_uses_the_limit() {
        // $3,000 through payroll (box 12 code W, already out of box 1) leaves
        // $1,400 of the $4,400 self-only limit for the direct deposit.
        let e = estimate(json!({ "filing_status": "single", "wages": "90000",
            "hsa_coverage": "self_only", "hsa_contributed": "3000",
            "hsa_contributed_direct": "2000" }));
        let hsa = &e.adjustments.hsa;
        assert_eq!(hsa.deductible, d(1_400));
        assert_eq!(hsa.excess, d(600));
        assert_eq!(e.agi, d(88_600));
        assert!(has_warning(&e, "hsa_excess_contribution"));
    }

    #[test]
    fn a_scenario_with_only_the_payroll_hsa_figure_keeps_its_tax() {
        // Backward compatibility: the pre-existing `hsa_contributed` reads as
        // payroll, so an old file's AGI is unchanged.
        let e = estimate(json!({ "filing_status": "mfj", "wages": "150000",
            "hsa_coverage": "family", "hsa_contributed": "8750" }));
        assert_eq!(e.adjustments.hsa.deductible, Amount::ZERO);
        assert_eq!(e.adjustments.total, Amount::ZERO);
        assert_eq!(e.agi, d(150_000));
        assert!(!has_warning(&e, "hsa_excess_contribution"));
    }

    #[test]
    fn the_family_limit_applies_to_family_coverage() {
        let e = estimate(json!({ "filing_status": "mfj", "wages": "150000",
            "hsa_coverage": "family", "hsa_contributed": "1000",
            "hsa_contributed_direct": "9000" }));
        assert_eq!(e.adjustments.hsa.limit, d(8_750));
        assert_eq!(e.adjustments.hsa.deductible, d(7_750));
    }

    #[test]
    fn each_holder_aged_55_adds_the_catch_up() {
        let one = estimate(json!({ "filing_status": "single", "wages": "90000",
            "hsa_coverage": "self_only", "hsa_catch_up_holders": 1,
            "hsa_contributed_direct": "5400" }));
        assert_eq!(one.adjustments.hsa.limit, d(5_400));
        assert_eq!(one.adjustments.hsa.deductible, d(5_400));
        let two = estimate(json!({ "filing_status": "mfj", "wages": "150000",
            "hsa_coverage": "family", "hsa_catch_up_holders": 2 }));
        assert_eq!(two.adjustments.hsa.limit, d(10_750));
    }

    #[test]
    fn a_single_return_counts_one_catch_up() {
        let e = estimate(json!({ "filing_status": "single", "wages": "90000",
            "hsa_coverage": "self_only", "hsa_catch_up_holders": 2 }));
        assert_eq!(e.adjustments.hsa.limit, d(5_400));
        assert!(has_warning(&e, "hsa_catch_up_capped"));
    }

    #[test]
    fn a_separate_return_with_family_coverage_names_the_shared_limit() {
        let e = estimate(json!({ "filing_status": "mfs", "wages": "60000",
            "hsa_coverage": "family", "hsa_contributed_direct": "1000" }));
        assert_eq!(e.adjustments.hsa.deductible, d(1_000));
        let w = e
            .warnings
            .iter()
            .find(|w| w.code == "hsa_family_limit_shared")
            .expect("warning");
        assert!(w.message.contains("§ 223(b)(5)"), "{}", w.message);
    }

    #[test]
    fn hsa_figures_without_coverage_are_refused() {
        for field in ["hsa_contributed_direct", "hsa_catch_up_holders"] {
            let value = if field == "hsa_catch_up_holders" {
                json!(1)
            } else {
                json!("100")
            };
            let mut v = json!({ "schema": "estimate-scenario/v1", "filing_status": "single" });
            v[field] = value;
            let err = Scenario::from_value(&v, 2026, "t").unwrap_err().to_string();
            assert!(err.contains("hsa_coverage"), "{field}: {err}");
        }
        let v = json!({ "schema": "estimate-scenario/v1", "filing_status": "mfj",
            "hsa_coverage": "family", "hsa_catch_up_holders": 3 });
        assert!(Scenario::from_value(&v, 2026, "t").is_err());
    }

    #[test]
    fn the_hsa_deduction_lowers_the_passive_allowance_magi() {
        // § 469(i)(3)(F) does not add the HSA deduction back.
        let e = estimate(json!({ "filing_status": "mfj", "wages": "120000",
            "schedule_e_net": "-10000",
            "hsa_coverage": "family", "hsa_contributed_direct": "8000" }));
        assert_eq!(e.passive.allowance_magi, d(112_000));
    }

    // ------------------------------------------------------------ IRA ----

    #[test]
    fn no_ira_block_means_no_ira_adjustment_and_no_room() {
        let e = estimate(json!({ "filing_status": "single", "wages": "90000" }));
        assert!(e.adjustments.ira.is_none());
        let h = headroom(
            json!({ "filing_status": "single", "wages": "90000" }),
            "0.22",
        );
        assert!(h.accounts.is_empty());
        assert!(h.coverage_note().contains("`ira` block"));
    }

    #[test]
    fn without_workplace_coverage_the_deduction_is_full_at_any_income() {
        let e = estimate(json!({ "filing_status": "single", "wages": "400000",
            "ira": { "taxpayer": { "contributed": "7500" } } }));
        let h = ira(&e, IraOwner::Taxpayer);
        assert_eq!(h.phaseout, IraPhaseout::None);
        assert_eq!(h.deductible, d(7_500));
        assert_eq!(e.agi, d(392_500));
    }

    #[test]
    fn single_active_participant_phaseout_edges() {
        let at = |wages: &str| {
            let e = estimate(json!({ "filing_status": "single", "wages": wages,
                "ira": { "taxpayer": { "contributed": "7500", "active_participant": true } } }));
            ira(&e, IraOwner::Taxpayer).deduction_limit
        };
        assert_eq!(at("81000"), d(7_500)); // the start: full
        assert_eq!(at("86000"), d(3_750)); // halfway
        assert_eq!(at("91000"), Amount::ZERO); // the end: none
        assert_eq!(at("95000"), Amount::ZERO);
        // § 219(g)(2)(C): reduction 3,092.25 rounds DOWN to 3,090 → 4,410.
        assert_eq!(at("85123"), d(4_410));
        // § 219(g)(2)(B): 7,500 − 7,490 = 10 is lifted to the $200 minimum.
        assert_eq!(at("90990"), d(200));
    }

    #[test]
    fn a_partly_phased_deduction_leaves_the_rest_nondeductible() {
        let e = estimate(json!({ "filing_status": "single", "wages": "86000",
            "ira": { "taxpayer": { "contributed": "7500", "active_participant": true } } }));
        let h = ira(&e, IraOwner::Taxpayer);
        assert_eq!(h.deductible, d(3_750));
        assert_eq!(h.nondeductible, d(3_750));
        assert!(has_warning(&e, "ira_deduction_limited"));
        assert_eq!(e.agi, d(82_250));
    }

    #[test]
    fn joint_active_participant_band_is_twenty_thousand_wide() {
        let at = |wages: &str| {
            let e = estimate(json!({ "filing_status": "mfj", "wages": wages,
                "ira": { "taxpayer": { "contributed": "7500", "active_participant": true },
                         "spouse": {} } }));
            ira(&e, IraOwner::Taxpayer).deduction_limit
        };
        assert_eq!(at("129000"), d(7_500));
        assert_eq!(at("139000"), d(3_750));
        assert_eq!(at("149000"), Amount::ZERO);
    }

    #[test]
    fn spousal_rule_a_non_covered_spouse_of_a_covered_spouse_uses_the_higher_band() {
        let run = |wages: &str| {
            estimate(json!({ "filing_status": "mfj", "wages": wages,
                "ira": { "taxpayer": { "contributed": "7500" },
                         "spouse": { "contributed": "7500", "active_participant": true } } }))
        };
        // Above the covered spouse's own band, below the spousal band: the
        // covered spouse gets nothing, the other spouse the full deduction.
        let e = run("200000");
        assert_eq!(
            ira(&e, IraOwner::Taxpayer).phaseout,
            IraPhaseout::SpouseCovered
        );
        assert_eq!(ira(&e, IraOwner::Taxpayer).deductible, d(7_500));
        assert_eq!(ira(&e, IraOwner::Spouse).deductible, Amount::ZERO);
        assert_eq!(e.adjustments.ira.as_ref().unwrap().total, d(7_500));
        // The § 219(g)(7) band is $10,000 wide even on a joint return.
        assert_eq!(
            ira(&run("242000"), IraOwner::Taxpayer).deduction_limit,
            d(7_500)
        );
        assert_eq!(
            ira(&run("247000"), IraOwner::Taxpayer).deduction_limit,
            d(3_750)
        );
        assert_eq!(
            ira(&run("252000"), IraOwner::Taxpayer).deduction_limit,
            Amount::ZERO
        );
    }

    #[test]
    fn a_married_return_without_a_spouse_entry_assumes_no_coverage_and_says_so() {
        let e = estimate(json!({ "filing_status": "mfj", "wages": "200000",
            "ira": { "taxpayer": { "contributed": "7500" } } }));
        assert_eq!(ira(&e, IraOwner::Taxpayer).deductible, d(7_500));
        assert!(has_warning(&e, "ira_spouse_unstated"));
        assert_eq!(e.adjustments.ira.as_ref().unwrap().holders.len(), 1);
    }

    #[test]
    fn a_spouse_ira_on_a_non_joint_return_is_named_and_not_deducted() {
        let e = estimate(json!({ "filing_status": "single", "wages": "60000",
            "ira": { "taxpayer": { "contributed": "1000" },
                     "spouse": { "contributed": "3000" } } }));
        assert_eq!(e.adjustments.ira.as_ref().unwrap().holders.len(), 1);
        assert_eq!(e.adjustments.ira.as_ref().unwrap().total, d(1_000));
        assert_eq!(e.agi, d(59_000));
        let w = e
            .warnings
            .iter()
            .find(|w| w.code == "ira_spouse_not_on_this_return")
            .expect("warning");
        assert!(w.message.contains("$3000.00"), "{}", w.message);
    }

    #[test]
    fn one_code_raised_for_both_iras_keeps_both_messages() {
        // Both IRAs over the limit: one `ira_excess_contribution` naming each.
        let e = estimate(json!({ "filing_status": "mfj", "wages": "200000",
            "ira": { "taxpayer": { "contributed": "8000" },
                     "spouse": { "contributed": "9000" } } }));
        let w = e
            .warnings
            .iter()
            .find(|w| w.code == "ira_excess_contribution")
            .expect("warning");
        assert!(w.message.contains("taxpayer's"), "{}", w.message);
        assert!(w.message.contains("spouse's"), "{}", w.message);
    }

    #[test]
    fn separate_filers_use_the_zero_to_ten_thousand_band_unless_they_lived_apart() {
        let run = |apart: bool| {
            estimate(json!({ "filing_status": "mfs", "wages": "5000",
                "ira": { "taxpayer": { "contributed": "5000" },
                         "spouse": { "active_participant": true },
                         "lived_apart_all_year": apart } }))
        };
        let together = run(false);
        let h = ira(&together, IraOwner::Taxpayer);
        assert_eq!(h.phaseout, IraPhaseout::SpouseCovered);
        assert_eq!(h.deduction_limit, d(3_750));
        // Lived apart: unmarried for § 219(g), and the taxpayer is not covered.
        let apart = run(true);
        assert_eq!(ira(&apart, IraOwner::Taxpayer).phaseout, IraPhaseout::None);
        assert_eq!(ira(&apart, IraOwner::Taxpayer).deductible, d(5_000));
    }

    #[test]
    fn the_age_50_catch_up_raises_the_limit_and_phases_with_it() {
        let e = estimate(json!({ "filing_status": "single", "wages": "86000",
            "ira": { "taxpayer": { "contributed": "8600", "active_participant": true,
                                   "age_50_plus": true } } }));
        let h = ira(&e, IraOwner::Taxpayer);
        assert_eq!(h.limit, d(8_600));
        assert_eq!(h.deduction_limit, d(4_300));
    }

    #[test]
    fn contributions_are_capped_by_compensation_and_the_spousal_ira_shares_it() {
        // $10,000 of joint wages: the first IRA takes $7,500, leaving $2,500
        // of compensation for the second (§ 219(c)).
        let e = estimate(json!({ "filing_status": "mfj", "wages": "10000",
            "ira": { "taxpayer": { "contributed": "7500" },
                     "spouse": { "contributed": "7500" } } }));
        let spouse = ira(&e, IraOwner::Spouse);
        assert_eq!(spouse.contribution_limit, d(2_500));
        assert_eq!(spouse.deductible, d(2_500));
        assert_eq!(spouse.excess, d(5_000));
        assert!(has_warning(&e, "ira_excess_contribution"));
    }

    #[test]
    fn the_ira_phaseout_keys_on_magi_after_the_hsa_and_before_student_loans() {
        // Wages 88,000 − HSA 2,000 = IRA MAGI 86,000 → $3,750 deductible.
        // Student-loan MAGI is then 82,250, under its $85,000 start: full $2,500.
        let e = estimate(json!({ "filing_status": "single", "wages": "88000",
            "hsa_coverage": "self_only", "hsa_contributed_direct": "2000",
            "student_loan_interest_paid": "2500",
            "ira": { "taxpayer": { "contributed": "7500", "active_participant": true } } }));
        assert_eq!(e.adjustments.ira.as_ref().unwrap().magi, d(86_000));
        assert_eq!(ira(&e, IraOwner::Taxpayer).deductible, d(3_750));
        assert_eq!(e.adjustments.student_loan_interest.magi, d(82_250));
        assert_eq!(e.adjustments.student_loan_interest.deductible, d(2_500));
        assert_eq!(e.adjustments.total, d(2_000 + 3_750 + 2_500));
        assert_eq!(e.agi, d(88_000 - 8_250));
    }

    #[test]
    fn a_split_combines_both_spouses_iras_and_refuses_a_contribution_in_the_wrong_block() {
        let s = scenario(json!({ "filing_status": "mfj", "filing_split": {
            "spouse_a": { "wages": "100000",
                "ira": { "taxpayer": { "contributed": "7500", "active_participant": true },
                         "spouse": { "active_participant": false } } },
            "spouse_b": { "wages": "30000",
                "ira": { "taxpayer": { "contributed": "3000" },
                         "spouse": { "active_participant": true } } } } }));
        let combined = s.effective_figures();
        let ira = combined.ira.as_ref().unwrap();
        assert_eq!(ira.taxpayer.contributed, d(7_500));
        assert_eq!(ira.spouse.as_ref().unwrap().contributed, d(3_000));

        let bad = json!({ "schema": "estimate-scenario/v1", "filing_status": "mfj",
            "filing_split": {
                "spouse_a": { "ira": { "spouse": { "contributed": "1000" } } },
                "spouse_b": {} } });
        let err = Scenario::from_value(&bad, 2026, "t")
            .unwrap_err()
            .to_string();
        assert!(err.contains("ira.spouse.contributed"), "{err}");
    }

    // ------------------------------------------------ Roth / backdoor ----

    #[test]
    fn past_both_phaseouts_the_note_names_the_backdoor() {
        let e = estimate(json!({ "filing_status": "single", "wages": "170000",
            "ira": { "taxpayer": { "active_participant": true } } }));
        let h = ira(&e, IraOwner::Taxpayer);
        assert_eq!(h.deduction_limit, Amount::ZERO);
        assert_eq!(h.roth_limit, Amount::ZERO);
        let note = h.backdoor_note().unwrap();
        assert!(note.contains("backdoor Roth"), "{note}");
        assert!(note.contains("pro rata"), "{note}");
    }

    #[test]
    fn a_phased_deduction_with_roth_room_needs_no_backdoor() {
        let e = estimate(json!({ "filing_status": "mfj", "wages": "160000",
            "ira": { "taxpayer": { "active_participant": true }, "spouse": {} } }));
        let note = ira(&e, IraOwner::Taxpayer).backdoor_note().unwrap();
        assert!(note.contains("no backdoor needed"), "{note}");
    }

    #[test]
    fn the_roth_band_is_fifteen_thousand_wide_for_single_filers() {
        let e = estimate(json!({ "filing_status": "single", "wages": "160500",
            "ira": { "taxpayer": {} } }));
        assert_eq!(ira(&e, IraOwner::Taxpayer).roth_limit, d(3_750));
        // Not covered: the deduction itself is full, so no note.
        assert!(ira(&e, IraOwner::Taxpayer).backdoor_note().is_none());
    }

    // ------------------------------------------------------- headroom ----

    #[test]
    fn a_scenario_that_never_mentions_retirement_gets_no_nudge() {
        let h = headroom(json!({ "filing_status": "mfj", "wages": "260000" }), "0.24");
        assert!(h.accounts.is_empty());
        assert_eq!(h.total_remaining, Amount::ZERO);
        assert_eq!(h.total_tax_saving, Amount::ZERO);
    }

    #[test]
    fn headroom_is_the_room_left_valued_at_the_marginal_rate() {
        // $10k into the $24.5k 401(k), $2k into the $8.75k family HSA; 24% marginal.
        let h = headroom(
            json!({ "filing_status": "mfj", "wages": "200000", "has_401k": true,
                "retirement_401k_contributed": "10000", "hsa_contributed": "2000",
                "hsa_coverage": "family" }),
            "0.24",
        );
        assert_eq!(
            account(&h, Account::Traditional401k).unwrap().remaining,
            d(14_500)
        );
        let hsa = account(&h, Account::Hsa).unwrap();
        assert_eq!(hsa.limit, d(8_750));
        assert_eq!(hsa.remaining, d(6_750));
        assert_eq!(h.total_remaining, d(21_250));
        assert_eq!(h.total_tax_saving, d(5_100));
    }

    #[test]
    fn hsa_headroom_counts_payroll_and_direct_money_and_the_catch_up() {
        let h = headroom(
            json!({ "filing_status": "single", "wages": "90000",
                "hsa_coverage": "self_only", "hsa_catch_up_holders": 1,
                "hsa_contributed": "2000", "hsa_contributed_direct": "1000" }),
            "0.22",
        );
        let hsa = account(&h, Account::Hsa).unwrap();
        assert_eq!(hsa.limit, d(5_400));
        assert_eq!(hsa.contributed, d(3_000));
        assert_eq!(hsa.remaining, d(2_400));
    }

    #[test]
    fn ira_headroom_values_only_the_deductible_room() {
        // Single, covered, MAGI 86,000: $3,750 deductible of the $7,500 room.
        let h = headroom(
            json!({ "filing_status": "single", "wages": "86000",
                "ira": { "taxpayer": { "active_participant": true } } }),
            "0.22",
        );
        let a = account(&h, Account::Ira(IraOwner::Taxpayer)).unwrap();
        assert_eq!(a.limit, d(7_500));
        assert_eq!(a.remaining, d(7_500));
        assert_eq!(a.deductible_remaining, d(3_750));
        assert_eq!(a.tax_saving_if_maxed, d(825));
        assert!(a.note.is_some());
        assert!(h.coverage_note().contains("the IRA the scenario marks"));
    }

    #[test]
    fn the_roth_route_exists_exactly_when_room_is_past_the_deduction() {
        let h = headroom(
            json!({ "filing_status": "single", "wages": "86000",
                "hsa_coverage": "self_only",
                "ira": { "taxpayer": { "active_participant": true } } }),
            "0.22",
        );
        assert_eq!(h.deductible_remaining(), d(4_400 + 3_750));
        assert_eq!(h.nondeductible_remaining(), d(3_750));
        assert!(account(&h, Account::Hsa).unwrap().roth_route().is_none());
        let ira = account(&h, Account::Ira(IraOwner::Taxpayer)).unwrap();
        let (room, route) = ira.roth_route().expect("room past the limit");
        assert_eq!(room, d(3_750));
        assert_eq!(Some(route), ira.note.as_deref());
        // Room past the limit never vanishes for want of a note.
        let bare = AccountHeadroom {
            note: None,
            ..ira.clone()
        };
        let (room, route) = bare.roth_route().expect("still surfaced");
        assert_eq!(room, d(3_750));
        assert!(route.contains("§ 219(g)"), "{route}");
    }

    #[test]
    fn a_joint_return_shows_both_iras() {
        let h = headroom(
            json!({ "filing_status": "mfj", "wages": "120000",
                "ira": { "taxpayer": { "contributed": "2000" }, "spouse": {} } }),
            "0.22",
        );
        assert_eq!(
            account(&h, Account::Ira(IraOwner::Taxpayer))
                .unwrap()
                .remaining,
            d(5_500)
        );
        assert_eq!(
            account(&h, Account::Ira(IraOwner::Spouse))
                .unwrap()
                .remaining,
            d(7_500)
        );
        assert_eq!(h.total_remaining, d(13_000));
    }

    #[test]
    fn over_contributing_clamps_room_to_zero_never_negative() {
        let h = headroom(
            json!({ "filing_status": "mfj", "wages": "200000", "has_401k": true,
                "retirement_401k_contributed": "30000" }),
            "0.24",
        );
        assert_eq!(
            account(&h, Account::Traditional401k).unwrap().remaining,
            Amount::ZERO
        );
    }

    #[test]
    fn the_coverage_note_names_the_accounts_counted() {
        let with = |accounts: Vec<Account>| RetirementHeadroom {
            accounts: accounts
                .into_iter()
                .map(|account| AccountHeadroom {
                    account,
                    limit: Amount::ZERO,
                    contributed: Amount::ZERO,
                    remaining: Amount::ZERO,
                    deductible_remaining: Amount::ZERO,
                    tax_saving_if_maxed: Amount::ZERO,
                    note: None,
                })
                .collect(),
            total_remaining: Amount::ZERO,
            total_tax_saving: Amount::ZERO,
        };
        let both = with(vec![Account::Traditional401k, Account::Hsa]).coverage_note();
        assert!(
            both.contains("the 401(k) and HSA the scenario marks"),
            "{both}"
        );
        assert!(
            both.contains("only when the scenario carries an `ira` block"),
            "{both}"
        );
        let all = with(vec![
            Account::Traditional401k,
            Account::Hsa,
            Account::Ira(IraOwner::Taxpayer),
        ])
        .coverage_note();
        assert!(
            all.contains("the 401(k), HSA and IRA the scenario"),
            "{all}"
        );
        assert!(!all.contains("`ira` block"), "{all}");
        let none = with(vec![]).coverage_note();
        assert!(none.contains("counts no account"), "{none}");
    }

    #[test]
    fn the_phased_limit_rounds_the_reduction_down_and_keeps_the_200_floor() {
        let p = Params::load(2026).unwrap();
        let p = &p.ira.value;
        let band = PhaseoutBand {
            start: d(81_000),
            end: d(91_000),
        };
        assert_eq!(phased_limit(d(7_500), d(81_000), band, p), d(7_500));
        assert_eq!(
            phased_limit(d(7_500), Amount::parse("81000.01").unwrap(), band, p),
            d(7_500)
        );
        assert_eq!(phased_limit(d(7_500), d(90_999), band, p), d(200));
        assert_eq!(phased_limit(d(7_500), d(91_000), band, p), Amount::ZERO);
    }

    #[test]
    fn the_2026_limits_are_the_notice_and_rev_proc_figures() {
        let p = Params::load(2026).unwrap();
        let hsa = &p.hsa_limits.value;
        assert_eq!(
            (hsa.self_only, hsa.family, hsa.catch_up_55),
            (d(4_400), d(8_750), d(1_000))
        );
        let ira = &p.ira.value;
        assert_eq!(ira.contribution_limit, d(7_500));
        assert_eq!(ira.catch_up_50, d(1_100));
        let band = |b: PhaseoutBand| (b.start, b.end);
        let ap = &ira.active_participant_phaseout;
        assert_eq!(band(ap.single), (d(81_000), d(91_000)));
        assert_eq!(band(ap.hoh), (d(81_000), d(91_000)));
        assert_eq!(band(ap.mfj), (d(129_000), d(149_000)));
        assert_eq!(band(ap.mfs), (d(0), d(10_000)));
        assert_eq!(band(ira.spouse_covered_phaseout), (d(242_000), d(252_000)));
        let roth = &ira.roth_phaseout;
        assert_eq!(band(roth.single), (d(153_000), d(168_000)));
        assert_eq!(band(roth.mfj), (d(242_000), d(252_000)));
        assert_eq!(band(roth.mfs), (d(0), d(10_000)));
        assert!(!p.ira.is_pending());
        assert!(!p.hsa_limits.is_pending());
    }
}
