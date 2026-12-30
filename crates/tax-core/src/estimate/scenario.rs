//! The estimate **scenario**: the personal side of the calculation.
//!
//! Schema `estimate-scenario/v1`, hand-maintained (for now — provider CLIs
//! will feed it later), living in the data root at
//! `estimates/<year>-scenario.json`. It is read through the [`Store`] backend
//! like every other piece of CLI state, so it works identically over a local
//! Drive mount and over the canonical Drive store.
//!
//! **This file never lives in the repo.** It holds real wages, withholding
//! and gains; AGENTS.md invariant #1 keeps it in the data root and lets the
//! repo carry only a synthetic example (docs/estimation.md).
//!
//! Unknown fields are rejected rather than ignored: in a tax calculation a
//! typo'd key that silently defaults to zero is a wrong answer that looks
//! right, which is the worst failure mode available to this command.

use std::borrow::Cow;
use std::collections::BTreeMap;

use crate::{dates, error::CliError};
use serde::{Deserialize, Serialize};

use super::amount::Amount;
use super::business::Business;
use super::FilingStatus;
use crate::store::Store;

pub const SCENARIO_SCHEMA: &str = "estimate-scenario/v1";

/// The data-root folder holding every year's scenario.
pub const ESTIMATES_DIR: &str = "estimates";

/// Data-root-relative path of a year's scenario file.
pub fn scenario_rel(year: u16) -> String {
    format!("{ESTIMATES_DIR}/{year}-scenario.json")
}

/// The year of an [`ESTIMATES_DIR`] entry that is a scenario file — the
/// inverse of [`scenario_rel`]; `None` for anything else (a backup, a nested
/// file, a note).
pub fn scenario_year_of(name: &str) -> Option<u16> {
    let year: u16 = name.strip_suffix("-scenario.json")?.parse().ok()?;
    (scenario_rel(year) == format!("{ESTIMATES_DIR}/{name}")).then_some(year)
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Scenario {
    pub schema: String,
    /// Optional guard: when present it must match the year being estimated,
    /// which catches last year's file copied forward without editing.
    #[serde(default)]
    pub tax_year: Option<u16>,
    pub filing_status: FilingStatus,

    /// The household's income and deduction figures. Flattened, so the wire
    /// format stays flat (`wages`, `interest`, … at the top level) while the
    /// field *vocabulary* has a single owner shared with each `filing_split`
    /// spouse. `deny_unknown_fields` still rejects a typo'd key through the
    /// flatten (verified in `a_typo_is_an_error_not_a_silent_zero`).
    #[serde(flatten)]
    pub figures: HouseholdFigures,

    /// Optional per-spouse allocation, used only by `tax estimate --split` to
    /// compare a real married-filing-jointly return against two real
    /// married-filing-separately returns. Absent for the ordinary estimate.
    #[serde(default)]
    pub filing_split: Option<FilingSplit>,

    /// Free-text note for the human maintaining the file; ignored by the
    /// engine but allowed so annotations don't trip the strict parser.
    #[serde(default)]
    pub note: Option<String>,

    /// Provenance stamped by `tax pull`: for each figure it pulled, which provider
    /// it came from and the date — so the UI can show how stale a pulled figure
    /// is. Keyed by scenario field. Engine-ignored (like `note`); a hand-
    /// maintained scenario simply omits it. Typed + `deny_unknown_fields` like its
    /// neighbours, so a malformed stamp is rejected on read rather than flowing
    /// opaquely into the estimate DTO.
    #[serde(default)]
    pub pulled: Option<BTreeMap<String, PulledStamp>>,

    /// The **figure-provenance ledger** for hand-entered figures — the hand
    /// counterpart of `pulled`: for each figure a person (or an agent) typed
    /// in, where it came from and why, so a later session can tell a
    /// documented figure from a guess. Keyed by figure PATH (see
    /// `crate::provenance`: `wages`, `schedule_e.0.depreciation`,
    /// `withholding_plan.per_check_extra`). Written only by `tax note figure`;
    /// engine-ignored like `pulled`; a scenario without it is still valid.
    /// Typed + `deny_unknown_fields` (the shape), and `validate` checks the
    /// content — a parsable path key, a money `value`, an ISO `recorded_on` —
    /// so a malformed entry is rejected on read rather than read back as a
    /// trail that covers nothing.
    #[serde(default)]
    pub sources: Option<BTreeMap<String, SourceEntry>>,

    /// The **decisions ledger** — the "why not" half of the trail beside
    /// `sources`: the choices made that are not figures (an election not
    /// taken, a path chosen over another), each with the alternatives
    /// rejected and why, its premises, and when to revisit it. Written only
    /// by `tax note decide`; engine-ignored; absent means none. Typed (the
    /// shape) and `validate` checks the content — unique slug ids, ISO
    /// dates, every linked figure path a figure path — so a malformed entry
    /// is rejected on read rather than read back as a decision nobody can
    /// find.
    #[serde(default)]
    pub decisions: Vec<Decision>,

    /// Massachusetts part-year residency (Form 1-NR/PY) — the state layer for a
    /// mid-year move between MA and a no-income-tax state. Absent = no MA filing
    /// modeled. Household-level (like `filing_split`), not per-spouse. See
    /// `estimate::state_ma` for exactly what v0 covers and warns about.
    #[serde(default)]
    pub ma: Option<MaPartYear>,

    /// Household cash reserves — the emergency-fund / idle-cash inputs the
    /// `tax next` digest reads (`estimate::savings`). Hand-maintained v0:
    /// spending ingestion will feed `monthly_essential_spend` later. Not a tax
    /// figure; the estimate itself never reads it.
    #[serde(default)]
    pub savings: Option<Savings>,
}

/// The cash picture, hand-entered: total liquid reserves, the slice earning
/// ~nothing (e.g. a checking account), what a month of essentials costs, and
/// the months-of-cover target. All magnitudes; the judgement lives in
/// `estimate::savings`.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Savings {
    /// Total liquid reserves (checking + savings + HYSA).
    #[serde(default)]
    pub cash_on_hand: Amount,
    /// The slice of `cash_on_hand` earning ~nothing (idle checking cash).
    #[serde(default)]
    pub idle_cash: Amount,
    /// The HYSA's APY as a decimal fraction (`0.04` = 4%), used to value moving
    /// the idle slice. Omit it and the idle-cash action simply doesn't price.
    /// Typed: a malformed rate is rejected at parse time like every `Amount`.
    #[serde(default)]
    pub hysa_apy: Option<crate::estimate::amount::Rate>,
    /// Months of essential spending the emergency fund should cover.
    #[serde(default = "default_emergency_months")]
    pub emergency_months_target: u8,
    /// One month of essential household spending (the burn rate).
    #[serde(default)]
    pub monthly_essential_spend: Amount,
    /// Dollars the owner has **earmarked** for the April tax payment — a
    /// designation, not necessarily cash: the canonical case is an investment
    /// account deliberately kept invested until the payment is due (the risk
    /// explicitly accepted). NOT a slice of `cash_on_hand`, so no cross-check
    /// against it. `tax next` nets it against the projected balance due (the
    /// tax-reserve rung) and treats a covered reserve as information, never a
    /// nag.
    #[serde(default)]
    pub tax_earmarked: Amount,
    /// The owner's ROLE for each captured account that is not plain
    /// emergency cash: the tax reserve, a goal fund, or an emergency account
    /// the cash rules would not count on their own. `tax pull` fills
    /// `cash_on_hand` from the emergency accounts (designated, plus every
    /// undesignated cash-type account) and `tax_earmarked` from the
    /// tax-reserve accounts, and leaves goal accounts out of both
    /// (`crate::cash`). Empty: every cash-type account is emergency cash and
    /// `tax_earmarked` stays a hand figure.
    #[serde(default)]
    pub accounts: Vec<AccountDesignation>,
}

/// One designated account: the position provider (`source_cli`), the
/// account as its `net-worth/v1` rows expose it — the `account_number`, or
/// the `type` when exactly one account of the provider has it (`tax
/// positions` lists both) — and its role. Exactly one captured account must
/// answer.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AccountDesignation {
    pub provider: String,
    pub account: String,
    pub role: AccountRole,
    /// The owner's name for it (`"house fund"`), shown beside the role.
    #[serde(default)]
    pub label: Option<String>,
    /// For a `tax_reserve` account that is spendable cash: whatever it
    /// holds beyond the projected April claim also backs the emergency
    /// reserve (`estimate::savings::emergency_overflow`). Off by default —
    /// the canonical earmark is an invested account, which is not
    /// emergency money at par, so only the owner can say it is. Every
    /// `tax_reserve` designation must agree.
    #[serde(default)]
    pub overflow_to_emergency: bool,
}

/// What a designated account's money is for.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AccountRole {
    /// The emergency reserve: counted in `cash_on_hand`.
    Emergency,
    /// Set aside for the April payment: counted in `tax_earmarked`.
    TaxReserve,
    /// Saved for a goal (a home purchase): in neither figure, and never
    /// deployable surplus.
    Goal,
}

impl AccountRole {
    pub fn as_str(self) -> &'static str {
        match self {
            AccountRole::Emergency => "emergency",
            AccountRole::TaxReserve => "tax_reserve",
            AccountRole::Goal => "goal",
        }
    }
}

fn default_emergency_months() -> u8 {
    6
}

impl Savings {
    /// Does the tax reserve's balance beyond the April claim back the
    /// emergency reserve (its designations say `overflow_to_emergency`)?
    pub fn earmark_overflows(&self) -> bool {
        self.accounts
            .iter()
            .any(|a| a.role == AccountRole::TaxReserve && a.overflow_to_emergency)
    }

    fn validate(&self, shown: &str) -> Result<(), CliError> {
        let bad = |msg: String| Err(CliError::Usage(format!("`{shown}`: {msg}")));
        for (field, value) in [
            ("savings.cash_on_hand", self.cash_on_hand),
            ("savings.idle_cash", self.idle_cash),
            (
                "savings.monthly_essential_spend",
                self.monthly_essential_spend,
            ),
            ("savings.tax_earmarked", self.tax_earmarked),
        ] {
            if value.is_negative() {
                return bad(format!(
                    "{field} must not be negative, got {}",
                    value.money()
                ));
            }
        }
        if self.idle_cash > self.cash_on_hand {
            return bad(format!(
                "savings.idle_cash ({}) exceeds savings.cash_on_hand ({}) — the idle \
                 slice is part of the total",
                self.idle_cash.money(),
                self.cash_on_hand.money()
            ));
        }
        if let Some(apy) = &self.hysa_apy {
            if *apy < crate::estimate::amount::Rate::from_millionths(0)
                || *apy > crate::estimate::amount::Rate::from_millionths(1_000_000)
            {
                return bad("savings.hysa_apy expects a decimal fraction in [0, 1] \
                     (0.04 = 4%)"
                    .into());
            }
        }
        for (i, a) in self.accounts.iter().enumerate() {
            if a.provider.trim().is_empty() || a.account.trim().is_empty() {
                return bad(format!(
                    "savings.accounts[{i}] needs both `provider` (the position provider's CLI, \
                     e.g. `wfr`) and `account` (its account number or type, as `tax positions` \
                     lists it)"
                ));
            }
            if self.accounts[..i]
                .iter()
                .any(|b| b.provider == a.provider && b.account == a.account)
            {
                return bad(format!(
                    "savings.accounts[{i}] designates `{}` `{}` a second time",
                    a.provider, a.account
                ));
            }
            if a.overflow_to_emergency && a.role != AccountRole::TaxReserve {
                return bad(format!(
                    "savings.accounts[{i}]: overflow_to_emergency applies to a `tax_reserve` \
                     account only (it is `{}`)",
                    a.role.as_str()
                ));
            }
        }
        let reserve_flags: Vec<bool> = self
            .accounts
            .iter()
            .filter(|a| a.role == AccountRole::TaxReserve)
            .map(|a| a.overflow_to_emergency)
            .collect();
        if reserve_flags.windows(2).any(|w| w[0] != w[1]) {
            return bad(
                "savings.accounts: every `tax_reserve` account must agree on \
                 overflow_to_emergency — the overflow is the reserve's total beyond the April \
                 claim, not one account's"
                    .into(),
            );
        }
        if self.emergency_months_target == 0 || self.emergency_months_target > 24 {
            return bad(format!(
                "savings.emergency_months_target must be 1..=24, got {}",
                self.emergency_months_target
            ));
        }
        Ok(())
    }
}

/// The rest of the year's payroll withholding, structured: how many paychecks
/// remain and what each will withhold, split between the federal income tax the
/// employer computes on its own (`per_check_regular`) and the deliberately
/// elected extra amount on top of it (`per_check_extra`, the W-4 step-4(c)
/// line — the household's safe-harbor lever). The engine projects
/// `remaining_checks × (regular + extra)` as the remaining withholding.
///
/// This block describes the **future only** — `federal_withholding_ytd` stays
/// the machine-pulled past. When both this plan and the unstructured
/// `planned_additional_withholding` lump are set, the plan **supersedes** the
/// lump (they are two statements of the same future, not additive) and the
/// engine warns `withholding_plan_overrides_lump` naming both figures.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WithholdingPlan {
    /// Paychecks left in the year. Zero is allowed (no more checks — the plan
    /// projects nothing); 60 bounds even a weekly payroll with room to spare.
    #[serde(default)]
    pub remaining_checks: u16,
    /// Federal income tax the employer withholds per check on its own (the
    /// paystub's regular federal-income-tax line).
    #[serde(default)]
    pub per_check_regular: Amount,
    /// The elected EXTRA federal withholding per check, on top of the regular.
    #[serde(default)]
    pub per_check_extra: Amount,
}

impl WithholdingPlan {
    fn times(amount: Amount, n: u16) -> Amount {
        Amount::from_cents(amount.cents() * i64::from(n))
    }

    /// `remaining_checks × per_check_regular` — the regular slice still to come.
    pub fn remaining_regular(&self) -> Amount {
        Self::times(self.per_check_regular, self.remaining_checks)
    }

    /// `remaining_checks × per_check_extra` — the elected extra still to come.
    pub fn remaining_extra(&self) -> Amount {
        Self::times(self.per_check_extra, self.remaining_checks)
    }

    /// The whole projected remaining withholding: regular + extra.
    pub fn remaining_total(&self) -> Amount {
        self.remaining_regular() + self.remaining_extra()
    }

    fn validate(&self, shown: &str) -> Result<(), CliError> {
        let bad = |msg: String| Err(CliError::Usage(format!("`{shown}`: {msg}")));
        for (field, value) in [
            ("withholding_plan.per_check_regular", self.per_check_regular),
            ("withholding_plan.per_check_extra", self.per_check_extra),
        ] {
            if value.is_negative() {
                return bad(format!("{field} cannot be negative (got {value})"));
            }
        }
        if self.remaining_checks > 60 {
            return bad(format!(
                "withholding_plan.remaining_checks must be at most 60 (got {}) — even a \
                 weekly payroll has ~52 checks a year",
                self.remaining_checks
            ));
        }
        Ok(())
    }
}

/// A structured rental disposition sale (with `rental_disposed: true`): the
/// § 1001 amount realized and the **dual basis** a converted residence carries
/// (Reg. § 1.165-9(b)(2) / § 1.168(i)-4(b)): the gain basis is adjusted cost,
/// the loss basis is the lower of cost or FMV at conversion — both less the
/// depreciation taken. The engine computes which zone the sale lands in
/// (gain / loss / neither), the § 1231 character, the unrecaptured § 1250
/// slice, the § 469(g) release, and the sale-year depreciation proration.
///
/// **Migration from the v0 shape** `{ sale_price, adjusted_basis,
/// accumulated_depreciation }`: `adjusted_basis` (cost − depreciation) is
/// still accepted as the legacy spelling — the engine reads it as
/// `cost_basis = adjusted_basis + accumulated_depreciation`, the exact inverse,
/// so a v0 file computes the identical gain. `sale_price` in v0 meant the price
/// net of selling expenses; with `selling_costs` set it is the gross price. A
/// file names ONE of `cost_basis` / `adjusted_basis`.
// `Default` is test-only: the all-defaults value has no basis, which
// `validate` rejects — production code never builds one by hand.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(test, derive(Default))]
#[serde(deny_unknown_fields)]
pub struct RentalSale {
    /// Gross contract price. (v0: price net of selling expenses — still true
    /// when `selling_costs` is left out.)
    pub sale_price: Amount,
    /// Selling expenses — commissions, closing costs, transfer taxes — which
    /// reduce the amount realized (§ 1001(b); Pub. 544).
    #[serde(default)]
    pub selling_costs: Amount,
    /// Closing date (ISO `YYYY-MM-DD`). Drives the sale-year depreciation
    /// proration (mid-month convention) and the close-year comparison. Absent
    /// → the worksheet's `depreciation` line is taken as-is and the engine says
    /// so.
    #[serde(default)]
    pub close_date: Option<String>,
    /// Cost basis before depreciation: purchase price + improvements (+ the
    /// purchase's own closing costs). The **gain** basis is this less
    /// `accumulated_depreciation`.
    #[serde(default)]
    pub cost_basis: Option<Amount>,
    /// **Legacy v0 field**: adjusted basis at sale (cost − depreciation).
    /// Read as `cost_basis + accumulated_depreciation` would be — see the type
    /// docs. Prefer `cost_basis`.
    #[serde(default)]
    pub adjusted_basis: Option<Amount>,
    /// Fair market value on the day the property was converted from a
    /// residence to a rental. The **loss** basis is `min(cost_basis, fmv)` less
    /// `accumulated_depreciation`. Absent → the loss basis uses cost (right for
    /// a property bought AS a rental; a converted residence should carry it —
    /// the engine warns).
    #[serde(default)]
    pub fmv_at_conversion: Option<Amount>,
    /// Total depreciation allowed or allowable through the close — INCLUDING
    /// the sale year's prorated amount (the engine prorates the worksheet's
    /// line for the Schedule E net but does not add it here). Bounds the
    /// unrecaptured § 1250 gain taxed at up to 25%.
    #[serde(default)]
    pub accumulated_depreciation: Amount,
    /// The buyer is a related party (§ 267(b) / § 707(b)(1)). A sale to a
    /// related party is NOT a fully-taxable disposition for § 469(g)(1)(B):
    /// the suspended losses stay suspended until the property leaves the
    /// family. A LOSS on the sale is disallowed outright (§ 267(a)(1)) —
    /// the buyer may use it later against their own gain (§ 267(d)). Default
    /// false (an arm's-length sale).
    #[serde(default)]
    pub related_party: bool,
    /// Mortgage payoff at close, so the comparison can report cash at close
    /// (`amount realized − loan_payoff`). Optional; absent → cash at close is
    /// the amount realized and the engine says the payoff is missing.
    #[serde(default)]
    pub loan_payoff: Option<Amount>,
    /// The settlement statement's prorations, when it is known. Each figure
    /// given replaces the one the rental projection computes from the
    /// ledgers (`estimate::closing`); a figure left out stays computed.
    #[serde(default)]
    pub closing_statement: Option<ClosingStatement>,
    /// What the rental projection computed for this sale's closing
    /// statement — the § 164(d) split of the year's property tax and the
    /// closing month's rent. Never read from the file: only
    /// `rental_projection::land` sets it, on the projected copy of the
    /// scenario it returns (`Landing::scenario`), and the engine
    /// passes it to `closing::settle` for the sale's cash and amount
    /// realized. `None` on a scenario the projection did not land.
    #[serde(skip)]
    pub computed_closing: Option<super::closing::Computed>,
}

/// A rental sale's settlement statement (the closing disclosure or ALTA
/// statement), as far as it moves the seller's tax or cash: the prorations
/// between seller and buyer. Every figure is optional; a figure given wins
/// over the one computed from the ledgers.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(deny_unknown_fields)]
pub struct ClosingStatement {
    /// The seller's share of a property tax not yet paid at the close,
    /// credited to the buyer, who pays the bill (a seller debit, buyer
    /// credit line).
    #[serde(default)]
    pub property_tax_credit_to_buyer: Option<Amount>,
    /// The buyer's share of a property tax the seller already paid, which
    /// the buyer reimburses at the close (a seller credit, buyer debit
    /// line).
    #[serde(default)]
    pub property_tax_credit_to_seller: Option<Amount>,
    /// Rent the seller collected for the days from the close on, credited
    /// to the buyer.
    #[serde(default)]
    pub rent_credit_to_buyer: Option<Amount>,
    /// Tenant security deposits handed to the buyer, who takes over the
    /// duty to return them.
    #[serde(default)]
    pub deposits_transferred: Option<Amount>,
}

impl ClosingStatement {
    /// Every figure with its scenario path.
    pub fn figures(&self) -> [(&'static str, Option<Amount>); 4] {
        [
            (
                "rental_sale.closing_statement.property_tax_credit_to_buyer",
                self.property_tax_credit_to_buyer,
            ),
            (
                "rental_sale.closing_statement.property_tax_credit_to_seller",
                self.property_tax_credit_to_seller,
            ),
            (
                "rental_sale.closing_statement.rent_credit_to_buyer",
                self.rent_credit_to_buyer,
            ),
            (
                "rental_sale.closing_statement.deposits_transferred",
                self.deposits_transferred,
            ),
        ]
    }
}

impl RentalSale {
    /// Cost basis before depreciation, from whichever spelling the file used.
    /// `None` when neither is present (a validation error — see `validate`).
    pub fn cost_basis_effective(&self) -> Option<Amount> {
        self.cost_basis_given(self.accumulated_depreciation)
    }

    /// [`Self::cost_basis_effective`] under a given accumulated depreciation
    /// — the engine's, which is computed from the worksheets' assets when the
    /// file leaves `accumulated_depreciation` out, so a legacy
    /// `adjusted_basis` is read back to cost with the same figure the bases
    /// then subtract.
    pub fn cost_basis_given(&self, accumulated: Amount) -> Option<Amount> {
        match (self.cost_basis, self.adjusted_basis) {
            (Some(cost), _) => Some(cost),
            (None, Some(adjusted)) => Some(adjusted + accumulated),
            (None, None) => None,
        }
    }

    /// The closing date parsed, when present and valid (validation already
    /// rejected an invalid one).
    pub fn close_civil(&self) -> Option<dates::Civil> {
        self.close_date
            .as_deref()
            .and_then(|d| dates::parse_iso(d).ok())
    }

    fn validate(&self, shown: &str) -> Result<(), CliError> {
        let bad = |msg: String| Err(CliError::Usage(format!("`{shown}`: {msg}")));
        for (field, value) in [
            ("rental_sale.sale_price", Some(self.sale_price)),
            ("rental_sale.selling_costs", Some(self.selling_costs)),
            ("rental_sale.cost_basis", self.cost_basis),
            ("rental_sale.adjusted_basis", self.adjusted_basis),
            ("rental_sale.fmv_at_conversion", self.fmv_at_conversion),
            (
                "rental_sale.accumulated_depreciation",
                Some(self.accumulated_depreciation),
            ),
            ("rental_sale.loan_payoff", self.loan_payoff),
        ]
        .into_iter()
        .chain(
            self.closing_statement
                .as_ref()
                .map(ClosingStatement::figures)
                .into_iter()
                .flatten(),
        ) {
            if let Some(value) = value {
                if value.is_negative() {
                    return bad(format!(
                        "{field} must not be negative, got {}",
                        value.money()
                    ));
                }
            }
        }
        match (self.cost_basis, self.adjusted_basis) {
            (None, None) => {
                return bad(
                    "rental_sale needs a basis: set cost_basis (cost + improvements, before \
                     depreciation) — or the legacy adjusted_basis (cost − depreciation)"
                        .into(),
                )
            }
            (Some(_), Some(_)) => {
                return bad(
                    "rental_sale sets BOTH cost_basis and adjusted_basis — they are two \
                     spellings of one figure (adjusted = cost − accumulated_depreciation); \
                     keep cost_basis"
                        .into(),
                )
            }
            _ => {}
        }
        if self.selling_costs > self.sale_price {
            return bad(format!(
                "rental_sale.selling_costs {} exceed the sale_price {}",
                self.selling_costs.money(),
                self.sale_price.money()
            ));
        }
        if let Some(close) = &self.close_date {
            dates::parse_iso(close).map_err(|_| {
                CliError::Usage(format!(
                    "`{shown}`: rental_sale.close_date `{close}` is not an ISO date (YYYY-MM-DD)"
                ))
            })?;
        }
        Ok(())
    }
}

/// The Massachusetts part-year inputs: how long the household was resident, and
/// the income **received during that period** by MA rate class. MA taxes what
/// was received while resident, not a day-prorated slice of the federal totals
/// (a February bonus counts in full if resident in February), so the engine
/// takes them as given rather than inventing a proration it can't defend.
/// `tax pull` derives every money figure from the dated captures inside the
/// residency window (`commands::ma_fill`, stamped `pulled["ma.<field>"]`);
/// `resident_days` and `dependents` are always the owner's.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MaPartYear {
    /// Days of MA residency in the year — prorates the exemptions (the 1-NR/PY
    /// ratio). 365 = a full-year resident.
    pub resident_days: u16,
    /// Wages received while MA resident (W-2 box 16 for the MA period).
    #[serde(default)]
    pub wages: Amount,
    /// Interest + dividends received while resident (Part A, the 5% rate).
    #[serde(default)]
    pub interest_dividends: Amount,
    /// Net short-term capital gain or loss realized while resident (the
    /// 8.5% rate). A net loss is negative: the layer applies it the way MA
    /// Schedule B does (lines 20 and 22) and carries the rest forward
    /// (`state_ma::net_capital`).
    #[serde(default)]
    pub short_term_gains: Amount,
    /// Net long-term capital gain or loss realized while resident (Part C,
    /// the 5% rate), with the long-term capital-gain distributions received
    /// while resident once `tax pull` has read both the trades and the
    /// income captures (MA Schedule D lines 6 and 9). A net loss is
    /// negative, applied as MA Schedule B lines 25 and 32 apply it.
    #[serde(default)]
    pub long_term_gains: Amount,
    /// The MA short-term capital loss the prior year's MA return carried
    /// forward (its Schedule B line 40; this year's Schedule B line 18).
    /// Hand-entered: `tax pull` never writes it.
    #[serde(default)]
    pub short_term_loss_carryforward: Amount,
    /// The MA long-term capital loss the prior year's MA return carried
    /// forward (its Schedule D line 23; this year's Schedule D line 8).
    /// Hand-entered, as above.
    #[serde(default)]
    pub long_term_loss_carryforward: Amount,
    /// Schedule E rental net attributable to the residency period. May be
    /// negative — but MA generally disallows a Schedule E loss against other
    /// income, so the engine excludes a loss and warns rather than deducting it.
    #[serde(default)]
    pub schedule_e_net: Amount,
    /// MA income tax withheld on the year's Forms W-2 (box 17): Form 1-NR/PY
    /// line 42a (the 2025 form, the TY2026 proxy). `tax pull` fills it from
    /// the paystubs' state line.
    #[serde(default)]
    pub withholding: Amount,
    /// MA income tax withheld on the year's Forms 1099 (1099-DIV box 16,
    /// 1099-INT box 17, 1099-R box 14 when the form's state is MA): Form
    /// 1-NR/PY line 42b, from Schedule 62-WH Part 1 (the 2025 form, the
    /// TY2026 proxy). Credited whenever it was withheld (M.G.L. c. 62B
    /// §§ 2 and 9). `tax pull` fills it from the brokerage feeds' state-tax
    /// rows whose wording names MA; a filed 1099 recorded with `tax note
    /// figure` owns it from then on.
    #[serde(default)]
    pub withholding_1099: Amount,
    /// Dependents claimed for the per-dependent exemption.
    #[serde(default)]
    pub dependents: u8,
    /// The MA-taxable part of the IRA distributions and Roth conversions
    /// received while resident (the 5% class) — the result of MA's own
    /// worksheet, which recovers the contributions MA already taxed first.
    /// Hand-entered: the layer cannot see MA's basis, so it never derives
    /// this, and `tax pull` never writes it.
    #[serde(default)]
    pub ira_distributions: Amount,
}

impl MaPartYear {
    /// Field-level sanity: the same exit-2 contract as the figure checks — every
    /// violation names the field because the fix is an edit to the scenario file.
    fn validate(&self, shown: &str) -> Result<(), CliError> {
        let bad = |msg: String| Err(CliError::Usage(format!("`{shown}`: {msg}")));
        if self.resident_days == 0 || self.resident_days > 366 {
            return bad(format!(
                "ma.resident_days must be 1..=366, got {} (omit the `ma` block \
                 entirely for a year with no MA residency)",
                self.resident_days
            ));
        }
        // A net capital loss is a signed class figure; a carryforward is a
        // loss amount, entered positive like the federal ones.
        for (field, value) in [
            ("ma.wages", self.wages),
            ("ma.interest_dividends", self.interest_dividends),
            ("ma.withholding", self.withholding),
            ("ma.withholding_1099", self.withholding_1099),
            ("ma.ira_distributions", self.ira_distributions),
            (
                "ma.short_term_loss_carryforward",
                self.short_term_loss_carryforward,
            ),
            (
                "ma.long_term_loss_carryforward",
                self.long_term_loss_carryforward,
            ),
        ] {
            if value.is_negative() {
                return bad(format!(
                    "{field} must not be negative, got {} (a net capital loss goes in \
                     ma.short_term_gains or ma.long_term_gains as a negative figure; a \
                     carryforward is entered as a positive amount)",
                    value.money()
                ));
            }
        }
        Ok(())
    }
}

/// The [`PulledStamp::provider`] of a figure the trades fill derives from the
/// whole trades capture store (possibly several brokerages): a stamp names
/// ONE source, so it names the *store*, not a delimiter-encoded provider
/// list no consumer could parse back apart.
pub const TRADES_FILL_SOURCE: &str = "trades";
/// The [`PulledStamp::provider`] of a figure the income fills derive from
/// the joined income-capture store, like [`TRADES_FILL_SOURCE`].
pub const INCOME_FILL_SOURCE: &str = "income";
/// The [`PulledStamp::provider`] of a figure the positions fills derive from
/// the position captures: a `savings` figure from every provider's newest,
/// an IRA's `year_end_value` from each provider's year-end (or latest)
/// capture.
pub const POSITIONS_FILL_SOURCE: &str = "positions";
/// The stamp providers that name a capture store, not one provider.
pub const AGGREGATE_FILL_SOURCES: &[&str] = &[
    TRADES_FILL_SOURCE,
    INCOME_FILL_SOURCE,
    POSITIONS_FILL_SOURCE,
];

/// One figure's pull provenance: the provider it came from and the ISO date.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct PulledStamp {
    pub provider: String,
    pub as_of: String,
    /// Per-line stamps, for a stamp that covers a NESTED figure — the rental
    /// worksheet (`schedule_e`): the string-decimal value the fill last
    /// wrote to each machine line, which is how the next pull tells its own
    /// figure from an owner edit (`commands::schedule_e_fill`). Absent on
    /// every flat figure's stamp; carried verbatim, never read by the engine.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lines: Option<BTreeMap<String, String>>,
    /// For a keyed worksheet's stamp (`pulled["schedule_e.<i>"]`), the
    /// property key of the worksheet it was written for — so a worksheet
    /// moved to another index never reads another property's stamps.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub key: Option<String>,
    /// For a figure derived from several providers' captures (the trades
    /// fill), each provider's capture `as_of`. `as_of` is then the oldest of
    /// them. Absent on a one-provider stamp.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub captures: Option<BTreeMap<String, String>>,
    /// For a figure the MA fill sums from two capture stores
    /// (`pulled["ma.long_term_gains"]` while it carries the residency
    /// window's long-term capital-gain distributions), each part's value as
    /// the last pull that read its store found it: `realized` (the window's
    /// long-term net from the trades, signed) and `capital_gain_distributions`
    /// (box 2a from the income captures). A pull that reads one store reuses the
    /// other's part, so the distribution is neither dropped nor counted twice
    /// (`commands::ma_fill`). Absent on every other stamp; never read by the
    /// engine.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parts: Option<BTreeMap<String, StampPart>>,
    /// The residency window a `parts` figure was derived for. A one-store
    /// pull reuses a part only for the same window; after the window
    /// changes (`ma.resident_days`, the move fact) the fill unfolds it until a
    /// pull reads both stores. Present exactly when `parts` is.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub window: Option<StampWindow>,
}

/// The ISO first and last days of the window a [`PulledStamp::parts`]
/// figure covers.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct StampWindow {
    pub start: String,
    pub end: String,
}

/// One part of a [`PulledStamp::parts`] figure: its string-decimal value and
/// the date of the first pull that read it at that value.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct StampPart {
    pub value: String,
    pub as_of: String,
}

/// One hand-entered figure's ledger entry: the value as recorded (string-
/// decimal, so the ledger reads the same however the scenario spells the
/// figure), where it came from, the one-line reasoning, and when. `history`
/// keeps every entry this one superseded, oldest first — `tax note figure`
/// pushes the outgoing entry onto it before replacing, so no rationale is
/// ever dropped; the prose history is the year's `notes.md`, appended on
/// every change. `decisions` links the figure to the entries of the
/// decisions ledger (`Decision::id`) that explain the choice behind it.
///
/// `recurring: false` marks the figure as one-off income or expense (a
/// bonus, a one-time 1099-MISC): a following year modeled by repeating this
/// one drops it (`tax estimate --sale-compare`). Absent means recurring, so
/// every file written before the marker existed reads as before.
///
/// On the wire a legacy `previous` (the first ledger's one-step history) is
/// still accepted and folded into `history` on read, so a file written
/// before `history` existed loads unchanged and migrates on its next write.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(from = "SourceEntryWire")]
pub struct SourceEntry {
    pub value: String,
    pub source: SourceRef,
    pub rationale: String,
    /// ISO date the entry was written.
    pub recorded_on: String,
    /// Optional label of the session that recorded it (an agent session id,
    /// a chat title, a person) — whatever helps find the longer reasoning.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session: Option<String>,
    /// Ids of the decisions (`decisions[].id`) this figure follows from.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub decisions: Vec<String>,
    /// Every entry this one superseded, oldest first.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub history: Vec<HistoryEntry>,
    /// False for a one-off figure; written only when false.
    #[serde(default = "recurring_default", skip_serializing_if = "is_recurring")]
    pub recurring: bool,
}

fn recurring_default() -> bool {
    true
}

fn is_recurring(recurring: &bool) -> bool {
    *recurring
}

/// The wire shape of a [`SourceEntry`]: the typed fields plus the legacy
/// one-step `previous`, which becomes the oldest `history` entry. Strict
/// like every scenario struct — a typo'd key is an error.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct SourceEntryWire {
    value: String,
    source: SourceRef,
    rationale: String,
    recorded_on: String,
    #[serde(default)]
    session: Option<String>,
    #[serde(default)]
    decisions: Vec<String>,
    #[serde(default)]
    history: Vec<HistoryEntry>,
    #[serde(default)]
    previous: Option<HistoryEntry>,
    #[serde(default = "recurring_default")]
    recurring: bool,
}

impl From<SourceEntryWire> for SourceEntry {
    fn from(w: SourceEntryWire) -> Self {
        let mut history = w.history;
        if let Some(previous) = w.previous {
            history.insert(0, previous);
        }
        SourceEntry {
            value: w.value,
            source: w.source,
            rationale: w.rationale,
            recorded_on: w.recorded_on,
            session: w.session,
            decisions: w.decisions,
            history,
            recurring: w.recurring,
        }
    }
}

impl SourceEntry {
    /// The entry as it will read from `history` once superseded.
    pub fn to_history(&self) -> HistoryEntry {
        HistoryEntry {
            value: self.value.clone(),
            source: self.source.clone(),
            rationale: self.rationale.clone(),
            recorded_on: self.recorded_on.clone(),
            session: self.session.clone(),
            recurring: self.recurring,
        }
    }
}

/// Where a hand figure came from: a document in the data root, a provider
/// CLI read, the owner's own statement, or arithmetic over other figures —
/// and the reference that makes it findable (a data-root path, a CLI
/// invocation, "owner, 2026-02-17", "building_basis / 27.5").
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct SourceRef {
    pub kind: SourceKind,
    #[serde(rename = "ref")]
    pub reference: String,
}

impl SourceRef {
    /// A figure taken from `year`'s engine run by `tax rollover`: `held` when
    /// the rollover set the rental sale aside (`--hold-rental`), `label` the
    /// estimate field it read. The ref format is persisted in every rolled
    /// scenario, and [`Self::is_engine_run`] reads it back.
    pub fn engine_run(year: u16, held: bool, label: &str) -> SourceRef {
        SourceRef {
            kind: SourceKind::Computed,
            reference: format!("{}{label}", engine_run_prefix(year, held)),
        }
    }

    /// Was this figure written from `year`'s engine run on that basis?
    pub fn is_engine_run(&self, year: u16, held: bool) -> bool {
        self.kind == SourceKind::Computed
            && self.reference.starts_with(&engine_run_prefix(year, held))
    }
}

fn engine_run_prefix(year: u16, held: bool) -> String {
    format!(
        "tax estimate --year {year}{}: ",
        if held {
            " (rental held, sale set aside)"
        } else {
            ""
        }
    )
}

/// `Fact` marks a figure implied by an entry of the household facts store
/// (`crate::facts`, `tax facts`): its reference is the fact's id, which is
/// how a figure links back to the life event behind it. The fact carries
/// the outside evidence; a fact's own source is never `fact:`.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum SourceKind {
    Document,
    Cli,
    Owner,
    Computed,
    Fact,
}

impl SourceKind {
    pub const ALL: [SourceKind; 5] = [
        SourceKind::Document,
        SourceKind::Cli,
        SourceKind::Owner,
        SourceKind::Computed,
        SourceKind::Fact,
    ];

    pub fn as_str(self) -> &'static str {
        match self {
            SourceKind::Document => "document",
            SourceKind::Cli => "cli",
            SourceKind::Owner => "owner",
            SourceKind::Computed => "computed",
            SourceKind::Fact => "fact",
        }
    }

    pub fn parse(raw: &str) -> Option<SourceKind> {
        SourceKind::ALL.into_iter().find(|k| k.as_str() == raw)
    }
}

/// An entry a [`SourceEntry`] replaced: its value, source, rationale, date
/// and session — enough to answer "what did we think before, and on what
/// basis".
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct HistoryEntry {
    pub value: String,
    pub source: SourceRef,
    pub rationale: String,
    pub recorded_on: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session: Option<String>,
    #[serde(default = "recurring_default", skip_serializing_if = "is_recurring")]
    pub recurring: bool,
}

/// One entry of the **decisions ledger** — the "why not" half of the trail:
/// a choice made on the owner's behalf that is not itself a figure (an
/// election not taken, a path chosen over another, a headroom kept), with
/// the alternatives rejected and why, the premises it rests on, and what
/// would make it worth revisiting. `figures` links it to the figure paths
/// it governs; `sources` to the documents/reads it drew on. Written only by
/// `tax note decide`; engine-ignored like `sources`. Re-deciding the same
/// `id` pushes the outgoing version onto `history` (oldest first).
/// `deny_unknown_fields` sits here, on the outer struct, so a typo'd key
/// is rejected through the flatten (the same arrangement as `Scenario` /
/// `HouseholdFigures`).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct Decision {
    /// Unique slug (`[a-z0-9-]`), the handle `--decision` and `decisions
    /// show` use.
    pub id: String,
    #[serde(flatten)]
    pub body: DecisionBody,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub history: Vec<DecisionBody>,
}

/// Everything about a decision except its identity — the unit that is
/// versioned: the live version is flattened into the [`Decision`], each
/// superseded one is an element of its `history`.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct DecisionBody {
    /// ISO date this version was decided.
    pub decided_on: String,
    pub topic: String,
    pub chosen: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub rejected: Vec<Rejected>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub premises: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub revisit_when: Vec<String>,
    /// Figure paths this decision governs (`crate::figure_path`).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub figures: Vec<String>,
    /// Free-form references — data-root paths, CLI reads, citations.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub sources: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session: Option<String>,
}

/// An alternative a decision turned down, and why.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct Rejected {
    pub option: String,
    pub because: String,
}

/// Is `id` a decision slug: non-empty, `[a-z0-9-]`, no leading/trailing or
/// doubled `-`. The one spelling rule, shared by the schema's validation
/// and `tax note decide`'s argument check.
pub fn is_decision_id(id: &str) -> bool {
    !id.is_empty()
        && id
            .chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-')
        && !id.starts_with('-')
        && !id.ends_with('-')
        && !id.contains("--")
}

/// The household's income and deductions split between the two spouses, so a
/// real MFJ-vs-(MFS+MFS) comparison can be run. Each side is a full figure set;
/// MFJ is computed from their sum, each MFS return from one side alone.
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FilingSplit {
    pub spouse_a: HouseholdFigures,
    pub spouse_b: HouseholdFigures,
}

/// HDHP/HSA coverage tier — which § 223 HSA limit applies, and whether the HSA
/// headroom nudge shows at all. Ordered so a `filing_split` combine can take the
/// broader of two spouses' coverage (`Family` > `SelfOnly` > `None`).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum HsaCoverage {
    #[default]
    None,
    SelfOnly,
    Family,
}

/// Spouse B's business id on the joint return: as recorded unless spouse A
/// uses it, else the first of `{id}-spouse_b`, `{id}-spouse_b2`, … that
/// neither spouse uses.
fn joint_business_id(id: &str, a: &[Business], b: &[Business]) -> String {
    let taken = |c: &str| a.iter().chain(b).any(|x| x.id.as_deref() == Some(c));
    if !a.iter().any(|x| x.id.as_deref() == Some(id)) {
        return id.to_string();
    }
    (1..)
        .map(|n| match n {
            1 => format!("{id}-spouse_b"),
            n => format!("{id}-spouse_b{n}"),
        })
        .find(|c| !taken(c))
        .expect("an unused suffix exists")
}

/// The income and deduction figures for one filer — the **single owner** of the
/// figure vocabulary. A top-level [`Scenario`] embeds one via `#[serde(flatten)]`;
/// each `filing_split` spouse is one directly. Adding a figure means editing this
/// struct, the field-wise sum in [`FilingSplit::combined`], the non-negativity
/// check in [`Self::validate`] (for a figure with a sign contract), and — for a
/// hand-entered `unlinked_*` figure — the fold in `engine::with_additional`. Every
/// field defaults to zero/empty so a filer with, say, only wages fills only
/// `wages`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct HouseholdFigures {
    #[serde(default)]
    pub wages: Amount,
    /// Federal *income* tax withheld year to date (W-2 box 2 / 1099 boxes) —
    /// not Social Security or Medicare withholding.
    #[serde(default)]
    pub federal_withholding_ytd: Amount,
    /// Extra federal income tax withholding planned for the rest of the year,
    /// as one unstructured lump. Withholding is deemed paid evenly across the
    /// year regardless of when it actually happens, which is what makes
    /// late-year extra withholding such an effective safe-harbor tool. The
    /// structured [`withholding_plan`](Self::withholding_plan) supersedes this
    /// lump when both are present.
    #[serde(default)]
    pub planned_additional_withholding: Amount,
    /// Structured plan for the rest of the year's withholding —
    /// `remaining_checks × (per_check_regular + per_check_extra)`. Future only
    /// (the YTD figure stays machine-pulled); supersedes the
    /// `planned_additional_withholding` lump. See [`WithholdingPlan`].
    #[serde(default)]
    pub withholding_plan: Option<WithholdingPlan>,
    /// Additional Medicare Tax already withheld by an employer (W-2 box 6
    /// above the regular 1.45%). Optional: employers must withhold the 0.9%
    /// once they pay an individual over $200,000, and that withholding is
    /// credited on Form 8959. Left at zero the estimate reports the liability
    /// without the offsetting credit and says so in `warnings[]`. `tax pull`
    /// fills it year to date from the linked payroll provider's paystub; a
    /// second employer's share goes in `unlinked_additional_medicare_withheld`.
    #[serde(default)]
    pub additional_medicare_withheld: Amount,
    #[serde(default)]
    pub short_term_gains: Amount,
    #[serde(default)]
    pub long_term_gains: Amount,
    /// Total ordinary dividends (1099-DIV box 1a), a fund's short-term
    /// capital-gain distributions included.
    #[serde(default)]
    pub ordinary_dividends: Amount,
    /// The qualified subset of `ordinary_dividends` (1099-DIV box 1b) — taxed
    /// at preferential rates, and NOT added to income again.
    #[serde(default)]
    pub qualified_dividends: Amount,
    #[serde(default)]
    pub interest: Amount,
    /// Long-term capital-gain distributions (1099-DIV box 2a): long-term
    /// capital gain (Schedule D line 13), netted in the long-term class, so
    /// taxed at the capital-gain rates and counted in net investment income.
    /// Not a dividend. `tax pull` fills it from the brokerage feeds'
    /// distribution rows; a filed 1099-DIV's box 2a recorded with `tax note
    /// figure` owns it from then on.
    #[serde(default)]
    pub capital_gain_distributions: Amount,
    /// Tax-exempt interest (1040 line 2a: 1099-INT box 8, 1099-DIV box 12).
    /// Reported, never taxed federally, and not net investment income.
    #[serde(default)]
    pub tax_exempt_interest: Amount,
    /// Specified private activity bond interest (1099-DIV box 13, 1099-INT
    /// box 9): the part of `tax_exempt_interest` that is an AMT preference
    /// (§ 57(a)(5); Form 6251 line 2g), added to AMTI and to nothing else.
    /// `tax pull` fills it from each fund's published share in the fund
    /// catalog; a filed form's box 13 recorded with `tax note figure` owns it
    /// from then on.
    #[serde(default)]
    pub private_activity_bond_interest: Amount,
    /// Foreign tax paid at source (1099-DIV box 7, 1099-INT box 6): the
    /// foreign tax credit, Schedule 3 line 1, taken without Form 1116 under
    /// the § 904(j) election when it is $300 or less ($600 joint), and not
    /// taken above that (Form 1116 is not built). `tax pull` fills it from
    /// the brokerage feeds' tax rows.
    #[serde(default)]
    pub foreign_tax_paid: Amount,
    /// Federal income tax withheld from dividends and interest (1099-DIV and
    /// 1099-INT box 4, backup withholding under § 3406): a payment, 1040 line
    /// 25b, treated as paid evenly through the year like wage withholding
    /// (§ 6654(g)). `tax pull` fills it from the brokerage feeds' tax rows.
    #[serde(default)]
    pub backup_withholding: Amount,
    /// Federal income tax withheld from IRA and retirement-plan
    /// distributions (Form 1099-R box 4; withholding under § 3405, treated
    /// as wage withholding by § 3405(f)(1)): a payment, 1040 line 25b,
    /// credited under § 31(a) and paid evenly through the year (§ 6654(g)).
    /// `tax pull` fills it from the brokerage feeds' federal withholding
    /// rows inside retirement accounts; a filed 1099-R's box 4 recorded with
    /// `tax note figure` owns it from then on.
    #[serde(default)]
    pub retirement_withholding: Amount,

    /// Hand-entered income from accounts that CANNOT be linked — the canonical
    /// case: a spouse's separately-held brokerage the owner cannot legally
    /// connect (MFJ still taxes it jointly). Each `unlinked_*` figure is
    /// SUMMED with its machine-fed base field by the engine (which then zeroes
    /// the addend — one reading), and no pull/fill ever writes these — machine
    /// and hand compose instead of colliding. Named `unlinked` (not
    /// `additional`) deliberately: `additional_medicare_withheld` and
    /// `planned_additional_withholding` are unrelated IRS concepts. Inside a
    /// `filing_split` spouse block, `unlinked_*` belongs to THAT spouse and
    /// folds into their separate return — which is exactly right when the
    /// unreachable account is theirs.
    #[serde(default)]
    pub unlinked_wages: Amount,
    /// Federal income tax withheld on the additional earner's side (their W-2
    /// box 2 YTD) — credited exactly like the base withholding.
    #[serde(default)]
    pub unlinked_federal_withholding_ytd: Amount,
    /// Additional Medicare Tax withheld by an employer the payroll pull does
    /// not read (a spouse's) — credited exactly like the base figure. The
    /// 0.9% is withheld per employer per individual, so each employer's
    /// share stands alone.
    #[serde(default)]
    pub unlinked_additional_medicare_withheld: Amount,
    /// Net short-term realized gains from unreachable accounts (may be negative).
    #[serde(default)]
    pub unlinked_short_term_gains: Amount,
    /// Net long-term realized gains from unreachable accounts (may be negative).
    #[serde(default)]
    pub unlinked_long_term_gains: Amount,
    /// Ordinary dividends (1099-DIV box 1a) from unreachable accounts.
    #[serde(default)]
    pub unlinked_ordinary_dividends: Amount,
    /// The qualified subset (box 1b) of `unlinked_ordinary_dividends`.
    #[serde(default)]
    pub unlinked_qualified_dividends: Amount,
    /// Taxable interest from unreachable accounts.
    #[serde(default)]
    pub unlinked_interest: Amount,
    /// Net rental/passthrough income from Schedule E (may be negative). A hand-
    /// entered catch-all; the per-property `schedule_e` worksheet below ADDS to
    /// it. The engine reads [`schedule_e_net_effective`](Self::schedule_e_net_effective),
    /// so a structured rental and a bare net produce identical downstream math.
    #[serde(default)]
    pub schedule_e_net: Amount,
    /// Per-property Schedule E worksheets — rental income and its deductible
    /// expenses (mortgage interest, property tax, insurance, management, repairs,
    /// maintenance, HOA dues, depreciation) — so a rental is *modeled* rather than
    /// reduced to one net number. Each property's net (income − expenses) sums into
    /// `schedule_e_net_effective()`, alongside any bare `schedule_e_net`.
    #[serde(default)]
    pub schedule_e: Vec<ScheduleEProperty>,
    /// Sole-proprietor businesses, one Schedule C each: income and a ledger
    /// of dated, categorized costs the engine treats (an expense, a § 195
    /// start-up cost, equipment). See `estimate::business` and
    /// `estimate::schedule_c`.
    #[serde(default)]
    pub businesses: Vec<Business>,
    /// Social Security wages and tips (W-2 boxes 3 and 7, summed over every
    /// W-2) of the filer, the taxpayer on a joint return. Schedule SE line
    /// 8a: they use up the Social Security wage base before self-employment
    /// income does. Absent: box-1 `wages` stands in on a return with one
    /// earner, and zero on a joint return (the most tax). Box 3 usually
    /// exceeds box 1 by pre-tax 401(k) deferrals.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub social_security_wages: Option<Amount>,
    /// The spouse's, on a top-level joint scenario. A `filing_split` block
    /// records each spouse's own as `social_security_wages`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub spouse_social_security_wages: Option<Amount>,
    /// **Short-term** capital loss carried forward from the prior year, as a
    /// positive number (Schedule D line 6 / the Capital Loss Carryover Worksheet).
    /// Nets within short-term; the long-term carryover is `long_term_loss_carryforward`.
    /// Accepts the legacy key `capital_loss_carryforward` (which v0 always treated
    /// as short-term) so scenario files written before the split keep loading with
    /// identical results.
    #[serde(default, alias = "capital_loss_carryforward")]
    pub short_term_loss_carryforward: Amount,
    /// **Long-term** capital loss carried forward from the prior year, as a
    /// positive number (Schedule D line 14). Nets within long-term, so a long-term
    /// carryover keeps its character instead of being lumped as short-term.
    #[serde(default)]
    pub long_term_loss_carryforward: Amount,
    /// Suspended passive activity loss (§ 469) carried forward from prior years,
    /// as a positive number — accumulated rental losses disallowed because MAGI
    /// exceeded the special-allowance phaseout. It releases against passive income
    /// or (fully) when the activity is disposed of; the engine nets it against the
    /// current rental result before applying this year's allowance.
    #[serde(default)]
    pub passive_loss_carryforward: Amount,
    /// Real-estate-professional status (§ 469(c)(7)): when true, the rental is
    /// NON-passive, so its loss is fully deductible this year (no § 469 limit).
    /// Requires material participation + the 750-hour / more-than-half tests —
    /// a facts determination the filer asserts here.
    #[serde(default)]
    pub real_estate_professional: bool,
    /// The rental was **disposed of** this year in a fully-taxable sale of the
    /// entire interest (§ 469(g)): all suspended passive losses — this year's plus
    /// `passive_loss_carryforward` — release in full against all income. Enter the
    /// sale itself in `rental_sale` to have the gain computed; without it the
    /// gain is entered by hand via `long_term_gains` and the engine warns.
    #[serde(default)]
    pub rental_disposed: bool,
    /// The disposition sale itself, structured ([`RentalSale`]): the engine
    /// computes the amount realized, the dual (gain / loss) basis, the zone
    /// the sale lands in — a § 1231 gain folded into the long-term class with
    /// its unrecaptured § 1250 slice, a § 1231 ORDINARY loss deducted against
    /// all income, or neither — plus the § 469(g) release and the sale-year
    /// depreciation proration. Requires `rental_disposed: true` (the release
    /// and the sale travel together).
    #[serde(default)]
    pub rental_sale: Option<RentalSale>,
    /// The year's OTHER § 1231 results, netted (signed): gains and losses on
    /// business or rental property held over a year, other than the
    /// structured `rental_sale` — a K-1's § 1231 line, another property's
    /// Form 4797. The engine nets it with the sale's own result on Form 4797
    /// Part I: a net gain is long-term capital (after the § 1231(c) lookback
    /// below), a net loss is ordinary. Carries no unrecaptured § 1250 slice of
    /// its own.
    #[serde(default)]
    pub section_1231_other: Amount,
    /// Nonrecaptured net § 1231 losses of prior years (§ 1231(c); Form 4797
    /// line 8), one entry per loss year keyed `ty<YYYY>`, each the part of
    /// that year's net § 1231 loss not yet recaptured, as a positive number.
    /// A net § 1231 gain this year is ORDINARY up to the entries from the
    /// five preceding years, oldest first; older entries have aged out and
    /// are ignored (the engine says so). `tax rollover` writes the closing
    /// ledger into the next year.
    #[serde(default)]
    pub section_1231_losses: BTreeMap<String, Amount>,
    /// Student-loan interest *paid* this year (Form 1098-E box 1), before the
    /// $2,500 cap and the MAGI phaseout the engine applies. An above-the-line
    /// adjustment — it reduces AGI. (Married-filing-separately cannot claim it.)
    #[serde(default)]
    pub student_loan_interest_paid: Amount,
    /// Does the household participate in a 401(k)? The contribution-headroom nudge
    /// only shows 401(k) room when this is true — so a scenario that never mentions
    /// retirement (all defaults) is not told it has $24,500 of phantom room.
    #[serde(default)]
    pub has_401k: bool,
    /// 401(k) elective deferrals contributed year-to-date — drives only the
    /// informational contribution-headroom nudge (room left vs the § 402(g) limit
    /// when `has_401k`), not the tax computation (box-1 wages already reflect it).
    #[serde(default)]
    pub retirement_401k_contributed: Amount,
    /// HDHP/HSA coverage: `none` (default — no HSA nudge), `self_only`, or `family`
    /// — which § 223 limit the HSA headroom uses. HSA eligibility requires HDHP
    /// coverage (§ 223(c)), so `none` correctly suppresses the nudge.
    #[serde(default)]
    pub hsa_coverage: HsaCoverage,
    /// HSA contributions made through payroll — the employee's pre-tax
    /// (cafeteria-plan) deferrals plus the employer's contributions, the W-2
    /// box 12 code W total. Box-1 wages already exclude them, so they are
    /// never deducted again; they count toward the § 223 limit, which bounds
    /// the [`hsa_contributed_direct`](Self::hsa_contributed_direct) deduction
    /// and the headroom nudge. (A scenario written before the direct field
    /// existed reads its single HSA figure as payroll: no deduction, same tax.)
    #[serde(default)]
    pub hsa_contributed: Amount,
    /// HSA contributions made OUTSIDE payroll — deposited directly with the
    /// custodian from after-tax money (Form 8889 line 2). Deductible above the
    /// line (Form 8889 line 13, Schedule 1 line 13) up to the limit left after
    /// `hsa_contributed`. Requires `hsa_coverage`.
    #[serde(default)]
    pub hsa_contributed_direct: Amount,
    /// How many HSA account holders are 55 or older by the end of the year
    /// (0, 1, or 2 on a joint return): each adds the § 223(b)(3) $1,000
    /// catch-up to the limit. Each holder's catch-up goes into that holder's
    /// own HSA. Requires `hsa_coverage`.
    #[serde(default)]
    pub hsa_catch_up_holders: u32,
    /// Traditional IRA contributions and the facts that decide their
    /// deductibility (§ 219): who is an active participant in a workplace
    /// plan, who is 50 or older. Absent → the household reports no IRA, and
    /// the headroom nudge shows no IRA room. See [`IraFigures`].
    #[serde(default)]
    pub ira: Option<IraFigures>,
    #[serde(default)]
    pub itemized: Itemized,
    /// The inputs of the child and dependent care credit (Form 2441, with
    /// the dependent care benefits of W-2 box 10) and the education credits
    /// (Form 8863). See [`CreditExpenses`].
    #[serde(default)]
    pub credits: CreditExpenses,
    /// Number of qualifying children for the Child Tax Credit. On a `filing_split`
    /// spouse, which spouse claims each qualifying child (a child is claimed by
    /// exactly one spouse); the combined MFJ return sums the two sides.
    #[serde(default)]
    pub dependents_ctc: u32,
    #[serde(default)]
    pub prior_year: Option<PriorYear>,
    #[serde(default)]
    pub estimated_payments: Vec<EstimatedPayment>,
    /// Income by Form 2210 Schedule AI period — the dated half of the
    /// annualized-installment method (`estimate::annualized`). `tax pull`
    /// writes it from the paystub and the trades captures; a figure with no
    /// series here is spread evenly across the year, and the estimate names
    /// it. Absent means every figure is spread evenly.
    #[serde(default)]
    pub period_income: Option<PeriodIncome>,
}

/// The dated income streams Schedule AI annualizes, one optional series per
/// figure. Only the figures a data pipe can date are here: `wages` (payroll)
/// and the two realized-gain classes (the trades captures). Every other
/// income figure is spread evenly across the year.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PeriodIncome {
    #[serde(default)]
    pub wages: Option<PeriodSeries>,
    #[serde(default)]
    pub short_term_gains: Option<PeriodSeries>,
    #[serde(default)]
    pub long_term_gains: Option<PeriodSeries>,
}

/// A figure Schedule AI can date — the closed set behind [`PeriodIncome`].
/// Every consumer iterates [`DatedField::ALL`] and matches exhaustively, so a
/// new dated stream is a compile error wherever it must be handled.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DatedField {
    Wages,
    ShortTermGains,
    LongTermGains,
}

impl DatedField {
    pub const ALL: [DatedField; 3] = [
        DatedField::Wages,
        DatedField::ShortTermGains,
        DatedField::LongTermGains,
    ];

    /// The scenario key of the figure, and of its `period_income` series.
    pub fn key(self) -> &'static str {
        match self {
            DatedField::Wages => "wages",
            DatedField::ShortTermGains => "short_term_gains",
            DatedField::LongTermGains => "long_term_gains",
        }
    }

    /// The figure the series dates.
    pub fn slot_mut(self, f: &mut HouseholdFigures) -> &mut Amount {
        match self {
            DatedField::Wages => &mut f.wages,
            DatedField::ShortTermGains => &mut f.short_term_gains,
            DatedField::LongTermGains => &mut f.long_term_gains,
        }
    }

    pub fn series(self, p: &PeriodIncome) -> Option<&PeriodSeries> {
        match self {
            DatedField::Wages => p.wages.as_ref(),
            DatedField::ShortTermGains => p.short_term_gains.as_ref(),
            DatedField::LongTermGains => p.long_term_gains.as_ref(),
        }
    }

    pub fn series_mut(self, p: &mut PeriodIncome) -> &mut Option<PeriodSeries> {
        match self {
            DatedField::Wages => &mut p.wages,
            DatedField::ShortTermGains => &mut p.short_term_gains,
            DatedField::LongTermGains => &mut p.long_term_gains,
        }
    }

    /// Wages are never negative; a realized-gain class can be.
    pub fn floors_at_zero(self) -> bool {
        match self {
            DatedField::Wages => true,
            DatedField::ShortTermGains | DatedField::LongTermGains => false,
        }
    }
}

impl PeriodIncome {
    /// Two spouses' streams on the joint return: a series both sides date
    /// sums column by column (dated through the earlier of the two); a
    /// series only one side dates stays that side's, and the other side's
    /// figure is undated and spreads evenly.
    fn combined(a: &Option<PeriodIncome>, b: &Option<PeriodIncome>) -> Option<PeriodIncome> {
        let (a, b) = match (a, b) {
            (None, None) => return None,
            (Some(x), None) | (None, Some(x)) => return Some(x.clone()),
            (Some(a), Some(b)) => (a, b),
        };
        let mut out = PeriodIncome::default();
        for field in DatedField::ALL {
            *field.series_mut(&mut out) = match (field.series(a), field.series(b)) {
                (Some(x), Some(y)) => Some(PeriodSeries {
                    source: if x.source == y.source {
                        x.source.clone()
                    } else {
                        format!("{}+{}", x.source, y.source)
                    },
                    through: x.through.clone().min(y.through.clone()),
                    cumulative: std::array::from_fn(|i| x.cumulative[i] + y.cumulative[i]),
                }),
                (x, y) => x.or(y).cloned(),
            };
        }
        Some(out)
    }
}

/// One figure's income through each Schedule AI period end — cumulative
/// from January 1 through 3/31, 5/31, 8/31 and 12/31. The last column is the
/// stream's own full-year figure; when the scenario's figure differs (a hand
/// W-2 box 1, an unreachable account's gains), the difference is undated and
/// the engine spreads it evenly.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PeriodSeries {
    /// What dated the stream: `paystub`, `trades`, or `hand`.
    pub source: String,
    /// The date the dated data runs through (ISO). A period ending after it
    /// is the stream's projection, not an observation.
    pub through: String,
    /// Income from January 1 through each period end.
    pub cumulative: [Amount; 4],
}

/// The household's traditional IRAs. `taxpayer` is the filer (on a
/// `filing_split` spouse block, that spouse); `spouse` is the other spouse.
/// On a joint return both IRAs are deducted on the one return; on a separate
/// return only `taxpayer`'s is, and `spouse` matters only through its
/// `active_participant` flag (§ 219(g)(1) reduces the limit when either
/// spouse is covered). Form 8606 is per person too: each IRA on the return
/// gets its own, from its holder's basis, conversions, distributions and
/// December 31 value. In a `filing_split` block, enter each spouse's own
/// contribution and Form 8606 figures in their own block's `taxpayer`; the
/// block's `spouse` carries only the other spouse's coverage.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct IraFigures {
    #[serde(default)]
    pub taxpayer: IraHolder,
    /// The other spouse, when married. Absent on a married return: the
    /// spouse is taken to have no IRA and no workplace plan (and the engine
    /// says so).
    #[serde(default)]
    pub spouse: Option<IraHolder>,
    /// Married filing separately, and the spouses lived apart for the whole
    /// year: each is treated as unmarried for the phaseouts (§ 219(g)(4),
    /// § 408A(c)(3)(C)) and uses the single bands.
    #[serde(default)]
    pub lived_apart_all_year: bool,
    /// Whose traditional, SEP or SIMPLE IRA each captured account is: the
    /// owner's word for the accounts `tax pull` sums into each person's
    /// `year_end_value` (`crate::ira_positions`). A designation also counts
    /// an account whose type its provider's feed does not name as an IRA.
    /// Empty: the IRAs are read by type and attributed by the provider's
    /// entity owner, else by the defaults that docs/estimation.md "The
    /// December 31 value from positions" lists. Top level only.
    #[serde(default)]
    pub accounts: Vec<IraAccountDesignation>,
}

/// One captured account designated a person's traditional, SEP or SIMPLE
/// IRA: the position provider (`source_cli`), the account as its rows name
/// it — the account number (m1f: its account id), else its name (m1f: the
/// owner's nickname, matched exactly, then ignoring case), else the type
/// when exactly one of the provider's accounts has it — and whose it is.
/// An IRA belongs to one person, so an account is designated once.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct IraAccountDesignation {
    pub provider: String,
    pub account: String,
    pub owner: super::retirement::IraOwner,
    /// The owner's name for it, shown beside the account.
    #[serde(default)]
    pub label: Option<String>,
}

/// Where a `year_end_value` the positions fill wrote was read: the oldest
/// contributing capture's date (the figure's `pulled` stamp `as_of`) and
/// each provider's own. Set from the stamp when the scenario loads
/// ([`Scenario::from_value`]), never read from the wire.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct YearEndReading {
    pub as_of: String,
    pub captures: BTreeMap<String, String>,
}

/// How many days after December 31 a capture still reads as the year-end
/// balance. A later one holds the market's movement and the year's
/// contributions, conversions and rollovers since.
pub const YEAR_END_WINDOW_DAYS: i64 = 7;

/// Whether `date` is from December 31 of `year` through
/// [`YEAR_END_WINDOW_DAYS`] after it (`false` for a date that is not ISO).
pub fn in_year_end_window(date: &str, year: u16) -> bool {
    let after = crate::core::time::iso_days(date)
        .zip(crate::core::time::iso_days(&format!("{year}-12-31")))
        .map(|(d, end)| d - end);
    matches!(after, Some(0..=YEAR_END_WINDOW_DAYS))
}

impl YearEndReading {
    /// Every capture read is dated from December 31 of `year` through
    /// [`YEAR_END_WINDOW_DAYS`] after it: the year-end reading, not a
    /// projection.
    pub fn at_year_end(&self, year: u16) -> bool {
        in_year_end_window(&self.as_of, year)
            && self.captures.values().all(|d| in_year_end_window(d, year))
    }

    /// Each provider read and its capture date (`rhd 2027-01-04, wfr
    /// 2027-01-05`), or the date alone when the stamp names no provider.
    pub fn describe(&self) -> String {
        if self.captures.is_empty() {
            return self.as_of.clone();
        }
        self.captures
            .iter()
            .map(|(p, d)| format!("{p} {d}"))
            .collect::<Vec<_>>()
            .join(", ")
    }
}

/// One person's traditional IRA for the year: the § 219 contribution facts
/// and the Form 8606 inputs (`estimate::form_8606`). "Traditional" here
/// covers SEP and SIMPLE IRAs too, as on Form 8606.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct IraHolder {
    /// Traditional IRA contributions FOR this tax year (including ones made
    /// by the filing deadline), before the deduction limit. Roth
    /// contributions are not entered here, and neither is a broker's
    /// promotional match (`broker_match`). The nondeductible part the
    /// § 219(g) phaseout leaves is Form 8606 line 1.
    #[serde(default)]
    pub contributed: Amount,
    /// Covered by a workplace retirement plan for any part of the year — the
    /// W-2 box 13 "Retirement plan" check (§ 219(g)(5)).
    #[serde(default)]
    pub active_participant: bool,
    /// 50 or older by the end of the year: adds the § 219(b)(5)(B) catch-up.
    #[serde(default)]
    pub age_50_plus: bool,
    /// The basis in this person's traditional IRAs carried in from earlier
    /// years: the prior year's Form 8606 line 14, entered on this year's
    /// line 2. `tax rollover` writes it from the prior year's engine run.
    #[serde(default)]
    pub basis_carryforward: Amount,
    /// The part of `contributed` made from January 1 of the next year
    /// through the filing deadline (Form 8606 line 4). It is basis, but it
    /// is not in the December 31 value, so it stays out of this year's
    /// pro-rata ratio.
    #[serde(default)]
    pub contributed_after_year_end: Amount,
    /// Conversions from traditional IRAs to a Roth IRA in the year, each
    /// with its date (Form 1099-R box 1; Form 8606 line 8 is their total).
    #[serde(default)]
    pub conversions: Vec<IraDistribution>,
    /// Traditional IRA distributions in the year that were neither converted
    /// nor rolled over (Form 8606 line 7).
    #[serde(default)]
    pub distributions: Vec<IraDistribution>,
    /// The value of ALL this person's traditional, SEP and SIMPLE IRAs on
    /// December 31, plus any outstanding rollover (Form 8606 line 6; each
    /// account's Form 5498 box 5). Absent with a conversion or distribution
    /// against basis: the engine assumes a value and says what it assumed.
    #[serde(default)]
    pub year_end_value: Option<Amount>,
    /// A broker's promotional match or bonus credited inside this
    /// traditional IRA in the year. Earnings with no basis: not a
    /// contribution, outside the § 219 limits, taxable when converted or
    /// distributed. Already inside `year_end_value` or a conversion — the
    /// engine adds it to neither; it reads it for the assumed year-end value
    /// and names it in the pro-rata note.
    #[serde(default)]
    pub broker_match: Amount,
    /// Where `year_end_value` was read when `tax pull`'s positions fill wrote
    /// it (its `pulled` stamp); `None` for a hand figure or none. Not a wire
    /// field: [`Scenario::from_value`] sets it from the stamp.
    #[serde(skip)]
    pub year_end_reading: Option<YearEndReading>,
}

/// One dated amount out of a traditional IRA: a conversion or a
/// distribution.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct IraDistribution {
    /// ISO `YYYY-MM-DD`: when it left the traditional IRA.
    pub date: String,
    pub amount: Amount,
}

impl IraHolder {
    /// The Form 8606 fields set on this holder — everything but the
    /// coverage facts (`active_participant`, `age_50_plus`) and
    /// `contributed`. Names the fields a return that does not carry this
    /// IRA would silently ignore.
    pub fn form_8606_fields_set(&self) -> Vec<&'static str> {
        [
            ("basis_carryforward", self.basis_carryforward.is_positive()),
            (
                "contributed_after_year_end",
                self.contributed_after_year_end.is_positive(),
            ),
            ("conversions", !self.conversions.is_empty()),
            ("distributions", !self.distributions.is_empty()),
            ("year_end_value", self.year_end_value.is_some()),
            ("broker_match", self.broker_match.is_positive()),
        ]
        .into_iter()
        .filter_map(|(field, set)| set.then_some(field))
        .collect()
    }

    /// Set `year_end_value` as a stated figure — a what-if run's December 31
    /// balance — with no capture reading left attached to it.
    pub fn state_year_end(&mut self, value: Amount) {
        self.year_end_value = Some(value);
        self.year_end_reading = None;
    }

    /// The year's conversions, totaled (Form 8606 line 8).
    pub fn converted(&self) -> Amount {
        self.conversions.iter().map(|c| c.amount).sum()
    }

    /// The year's other distributions, totaled (Form 8606 line 7).
    pub fn distributed(&self) -> Amount {
        self.distributions.iter().map(|d| d.amount).sum()
    }

    fn validate(&self, who: &str, label: &str) -> Result<(), CliError> {
        let bad = |msg: String| Err(CliError::Usage(format!("`{label}`: {msg}")));
        for (field, value) in [
            ("contributed", self.contributed),
            ("basis_carryforward", self.basis_carryforward),
            (
                "contributed_after_year_end",
                self.contributed_after_year_end,
            ),
            ("broker_match", self.broker_match),
            (
                "year_end_value",
                self.year_end_value.unwrap_or(Amount::ZERO),
            ),
        ] {
            if value.is_negative() {
                return bad(format!(
                    "ira.{who}.{field} cannot be negative (got {value})"
                ));
            }
        }
        if self.contributed_after_year_end > self.contributed {
            return bad(format!(
                "ira.{who}.contributed_after_year_end ({}) is more than ira.{who}.contributed \
                 ({}) — it is the part of the year's contribution made after December 31",
                self.contributed_after_year_end, self.contributed
            ));
        }
        for (list, rows) in [
            ("conversions", &self.conversions),
            ("distributions", &self.distributions),
        ] {
            for (i, row) in rows.iter().enumerate() {
                dates::parse_iso(&row.date).map_err(|_| {
                    CliError::Usage(format!(
                        "`{label}`: ira.{who}.{list}[{i}].date `{}` is not an ISO date \
                         (YYYY-MM-DD)",
                        row.date
                    ))
                })?;
                if !row.amount.is_positive() {
                    return bad(format!(
                        "ira.{who}.{list}[{i}].amount must be positive (got {})",
                        row.amount
                    ));
                }
            }
        }
        Ok(())
    }

    fn canonicalize_dates(&mut self) {
        for row in self.conversions.iter_mut().chain(&mut self.distributions) {
            if let Ok(civil) = dates::parse_iso(&row.date) {
                row.date = dates::fmt_iso(civil);
            }
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Itemized {
    /// Unreimbursed medical expenses paid, before the 7.5%-of-AGI floor.
    #[serde(default)]
    pub medical_paid: Amount,
    /// State and local taxes paid, before the cap.
    #[serde(default)]
    pub salt_paid: Amount,
    /// Deductible home mortgage interest (already limited to the acquisition
    /// debt ceiling — v0 does not apply the $750,000 limit itself).
    #[serde(default)]
    pub mortgage_interest: Amount,
    /// Charitable contributions, before the new 0.5%-of-AGI floor.
    #[serde(default)]
    pub charitable: Amount,
}

/// The inputs of two credit computations, before any limit: Form 2441 (the
/// child and dependent care credit, § 21, and the dependent care benefits
/// exclusion, § 129) and Form 8863 (the education credits, § 25A). The
/// engine applies every limit (`estimate::credits`); `tax deductions`
/// proposes the two `*_paid` totals from captured transactions and filed
/// documents.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CreditExpenses {
    /// Work-related care expenses paid for a qualifying person (Form 2441
    /// line 2 and Part III line 16): a child under 13, from the day the
    /// child qualifies. Before the § 21(c) dollar limit and any dependent
    /// care benefits.
    #[serde(default)]
    pub dependent_care_paid: Amount,
    /// How many qualifying persons the care was for (Form 2441 line 2's
    /// rows): one sets the § 21(c) limit at $3,000, two or more at $6,000.
    /// `tax facts` derives it from the recorded births. Zero with care
    /// expenses or benefits recorded is read as one, and the estimate says
    /// so.
    #[serde(default)]
    pub dependent_care_qualifying_persons: u32,
    /// Dependent care benefits received (Form 2441 Part III line 12): W-2
    /// box 10 — a dependent care FSA's salary reductions and any other
    /// employer-provided care — less any part of box 10 the employer already
    /// counted in box-1 wages (box 10 above the plan's limit). Excluded up to
    /// the § 129 limit, the qualified expenses and the lower earned income;
    /// the rest is taxable wages (1040 line 1e).
    #[serde(default)]
    pub dependent_care_fsa: Amount,
    /// Benefits carried from the prior year and used during this year's
    /// grace period (Part III line 13).
    #[serde(default)]
    pub dependent_care_fsa_grace_used: Amount,
    /// Benefits forfeited, or carried forward to next year's grace period
    /// (Part III line 14).
    #[serde(default)]
    pub dependent_care_fsa_forfeited: Amount,
    /// Married filing jointly: the spouse's earned income (Form 2441 line 5
    /// and Part III line 19) — the other spouse's is the household's wages
    /// less this. Both the credit and the exclusion are limited by the LOWER
    /// of the two (§ 21(d)(1)(B), § 129(b)(1)(B)). Absent, that limit is not
    /// applied and the estimate says so. A `filing_split` derives it from
    /// the two blocks' wages, so a split block never carries it.
    #[serde(default)]
    pub spouse_earned_income: Option<Amount>,
    /// Qualified tuition and related expenses paid (Form 8863; a 1098-T's
    /// box 1 is the school's report of them), the return's total. Without
    /// `students` it is read as one Lifetime Learning student — the credit
    /// with no per-student eligibility test — and the estimate says so.
    #[serde(default)]
    pub education_expenses_paid: Amount,
    /// One entry per eligible student (Form 8863 Part III), each claiming
    /// the American Opportunity or the Lifetime Learning credit. When
    /// present, the students' figures are the education credits' input.
    #[serde(default)]
    pub students: Vec<Student>,
}

/// Which education credit a student's expenses are claimed under (Form 8863
/// Part III): a student takes one or the other in a year, never both
/// (§ 25A(c)(2)(A)).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EducationCredit {
    /// The American Opportunity credit (§ 25A(b)): the first four years of
    /// postsecondary education, at least half-time in a degree program, for
    /// at most four tax years. The scenario asserts the student qualifies.
    Aotc,
    /// The Lifetime Learning credit (§ 25A(c)). The default: it has no
    /// per-student eligibility test.
    #[default]
    Llc,
}

impl EducationCredit {
    pub fn as_str(self) -> &'static str {
        match self {
            EducationCredit::Aotc => "aotc",
            EducationCredit::Llc => "llc",
        }
    }
}

/// One student on Form 8863 Part III.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Student {
    /// A label the household chooses, shown beside the student's line.
    #[serde(default)]
    pub label: Option<String>,
    #[serde(default)]
    pub credit: EducationCredit,
    /// Qualified tuition and related expenses paid for the student in the
    /// year (plus required course materials for the American Opportunity
    /// credit).
    #[serde(default)]
    pub qualified_expenses: Amount,
    /// Tax-free educational assistance allocable to those expenses —
    /// scholarships and grants (a 1098-T's box 5), employer-provided
    /// assistance, veterans' benefits — which reduces them (§ 25A(g)(2)).
    #[serde(default)]
    pub tax_free_assistance: Amount,
}

/// One rental/passthrough property's Schedule E worksheet: the income it earns
/// and its deductible expenses. `net()` is income − expenses (may be negative —
/// a rental loss); the § 469 passive-activity-loss limits are applied by the
/// engine (`passive_loss`). Depreciation is computed from the worksheet's
/// [`assets`](Self::assets) (basis + placed-in-service month, Pub 946 Table
/// A-6) when they are recorded; a nonzero hand `depreciation` line overrides
/// the computed figure (see `estimate::depreciation`).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ScheduleEProperty {
    /// A human label for the property (e.g. "Rental A"). Not used in the math.
    #[serde(default)]
    pub property: String,
    /// The property key (the registry's `entities[].property`) this
    /// worksheet belongs to — how the rental fill finds a property's
    /// worksheet among several. Written by the fill when the registry keys
    /// its rental entities; empty (and absent on disk) for a single-property
    /// household. Not used in the math.
    #[serde(default)]
    pub key: String,
    #[serde(default)]
    pub rents: Amount,
    /// Mortgage interest on the property — a rental's interest is a Schedule E
    /// expense (NOT Schedule A itemized). Fed from the mortgage servicer (`pmac`).
    #[serde(default)]
    pub mortgage_interest: Amount,
    /// Property tax on the rental — a Schedule E expense (NOT SALT/Schedule A).
    #[serde(default)]
    pub property_tax: Amount,
    /// Hazard/homeowners insurance on the property. Fed from the servicer's
    /// escrow when the premium is escrowed; an owner-paid policy rides in
    /// `owner_paid.insurance`.
    #[serde(default)]
    pub insurance: Amount,
    /// Mortgage insurance (PMI/MI) — deductible for a rental as an operating
    /// expense (Pub 527), but lender protection, not property insurance, so
    /// it never pools with `insurance`. Fed from the servicer's escrow.
    #[serde(default)]
    pub mortgage_insurance: Amount,
    #[serde(default)]
    pub management: Amount,
    #[serde(default)]
    pub repairs: Amount,
    /// Cleaning and maintenance (Schedule E line 7) — recurring upkeep such as
    /// pest-control service, distinct from `repairs` (fixing something broken).
    /// Hand-entered: no connected pipe carries these vendor bills yet (they are
    /// direct-billed to the owner, not through the property manager's ledger).
    #[serde(default)]
    pub maintenance: Amount,
    /// HOA/association dues on the rental — deductible operating expenses
    /// (Schedule E line 19 territory, given their own line so they are never
    /// lost in `other`). Hand-entered today; the association portals (payment
    /// history) are machine-readable, so this is a candidate machine line.
    #[serde(default)]
    pub hoa: Amount,
    /// Depreciation for the year. With [`assets`](Self::assets) recorded the
    /// engine COMPUTES it and this line stays zero; a nonzero value here is a
    /// hand OVERRIDE of the computed figure (the engine warns when the two
    /// differ by more than $1). Without assets it is the hand-entered figure,
    /// as before.
    #[serde(default)]
    pub depreciation: Amount,
    /// Any other deductible expense not broken out above.
    #[serde(default)]
    pub other: Amount,
    /// Expenses the owner paid **outside every connected ledger** (by card,
    /// Zelle, own bank) — per-line adders that SUM into the matching line
    /// above when the property nets. They exist so a machine-fed line
    /// (`repairs`, fed from the property manager) can refresh on every pull
    /// while the owner's own out-of-ledger repairs persist beside it, instead
    /// of riding in a hand line under the wrong name.
    #[serde(default)]
    pub owner_paid: OwnerPaid,
    /// The property's depreciable assets — the building, and each capital
    /// improvement placed in service on its own date (a new roof is its own
    /// 27.5-year asset, not an addition to the building's basis). When any
    /// are recorded the engine computes `depreciation` from them
    /// (`estimate::depreciation`) and the sale model reads the accumulated
    /// depreciation from the same computation. Absent → the hand line.
    #[serde(default)]
    pub assets: Vec<DepreciableAsset>,
}

/// The MACRS recovery class of a depreciable asset. One class today:
/// residential rental property, 27.5-year straight line, mid-month
/// convention (§ 168(c), (d)(2); Pub 946 Table A-6). A closed set so a
/// second class (39-year nonresidential, Table A-7a) is a compiler-checked
/// addition.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum RecoveryClass {
    #[default]
    #[serde(rename = "residential_27_5")]
    Residential27_5,
}

impl RecoveryClass {
    /// The scenario spelling, for the DTO.
    pub fn as_str(self) -> &'static str {
        match self {
            RecoveryClass::Residential27_5 => "residential_27_5",
        }
    }
}

/// One depreciable asset of a rental: the facts the year's depreciation is
/// computed from. `basis` and `land` are figures (ledger-trailed through
/// `tax note figure schedule_e.<i>.assets.<j>.basis`); `placed_in_service`
/// and `recovery` are facts.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DepreciableAsset {
    /// A human label ("building", "roof"). Not used in the math.
    #[serde(default)]
    pub label: String,
    /// The basis for depreciation: cost (for a converted residence, the
    /// lesser of FMV and adjusted basis on the conversion date — Reg.
    /// § 1.168(i)-4(b)), INCLUDING land when `land` is given.
    #[serde(default)]
    pub basis: Amount,
    /// The land's share of `basis`, which is never depreciable (Pub 527).
    /// Zero when `basis` is already the building alone.
    #[serde(default)]
    pub land: Amount,
    /// The month the asset was placed in service — available for rent, not
    /// the purchase date — as `YYYY-MM` (a full `YYYY-MM-DD` is accepted;
    /// only the month counts under the mid-month convention).
    #[serde(default)]
    pub placed_in_service: String,
    #[serde(default)]
    pub recovery: RecoveryClass,
}

impl DepreciableAsset {
    /// The fields that are facts, not money — carried verbatim by `tax
    /// rollover` (the money fields carry as figures with their trail). Kept
    /// beside the struct; `the_asset_fields_are_facts_or_figures` destructures
    /// it exhaustively so a new field must be placed.
    pub const FACT_FIELDS: [&'static str; 3] = ["label", "placed_in_service", "recovery"];
    /// The money fields — figures in the ledger.
    pub const FIGURE_FIELDS: [&'static str; 2] = ["basis", "land"];

    /// `basis − land`: what is actually recovered over the class life.
    pub fn depreciable_basis(&self) -> Amount {
        (self.basis - self.land).clamp_low()
    }

    /// The placed-in-service `(year, month)`, when the field parses.
    pub fn placed_in_service_month(&self) -> Option<(i64, u32)> {
        parse_year_month(&self.placed_in_service)
    }
}

/// `YYYY-MM` or `YYYY-MM-DD` → `(year, month)`.
fn parse_year_month(raw: &str) -> Option<(i64, u32)> {
    let full = if raw.len() == 7 {
        format!("{raw}-01")
    } else {
        raw.to_string()
    };
    dates::parse_iso(&full).ok().map(|(y, m, _)| (y, m))
}

/// The owner-paid adders of one Schedule E worksheet: every expense line the
/// owner could plausibly pay from their own pocket. No `rents` (income, not
/// paid) and no `depreciation` (basis-driven, never a payment). Each is
/// optional and defaults to zero; the engine adds each to its line.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct OwnerPaid {
    #[serde(default)]
    pub mortgage_interest: Amount,
    #[serde(default)]
    pub property_tax: Amount,
    #[serde(default)]
    pub insurance: Amount,
    #[serde(default)]
    pub management: Amount,
    #[serde(default)]
    pub repairs: Amount,
    #[serde(default)]
    pub maintenance: Amount,
    #[serde(default)]
    pub hoa: Amount,
    #[serde(default)]
    pub other: Amount,
}

impl OwnerPaid {
    /// Every adder with its line name — the one list the net, the sign
    /// validation, and the DTO all iterate, so a new adder is one edit here.
    pub fn lines(&self) -> [(&'static str, Amount); 8] {
        [
            ("mortgage_interest", self.mortgage_interest),
            ("property_tax", self.property_tax),
            ("insurance", self.insurance),
            ("management", self.management),
            ("repairs", self.repairs),
            ("maintenance", self.maintenance),
            ("hoa", self.hoa),
            ("other", self.other),
        ]
    }

    /// The sum of every adder.
    pub fn total(&self) -> Amount {
        self.lines().iter().map(|(_, v)| *v).sum()
    }

    /// True when no adder is set — the DTO/render omit the split then.
    pub fn is_empty(&self) -> bool {
        self.total().is_zero()
    }
}

impl ScheduleEProperty {
    /// Every money line of the worksheet with its ledger-fed (or hand-
    /// entered) value — the base figures BEFORE the owner-paid adders.
    pub fn lines(&self) -> [(&'static str, Amount); 11] {
        [
            ("rents", self.rents),
            ("mortgage_interest", self.mortgage_interest),
            ("property_tax", self.property_tax),
            ("insurance", self.insurance),
            ("mortgage_insurance", self.mortgage_insurance),
            ("management", self.management),
            ("repairs", self.repairs),
            ("maintenance", self.maintenance),
            ("hoa", self.hoa),
            ("depreciation", self.depreciation),
            ("other", self.other),
        ]
    }

    /// The money line named `line` (a [`Self::lines`] name), to adjust in
    /// place — the rental projection adds the rest of the year to it.
    pub fn line_mut(&mut self, line: &str) -> Option<&mut Amount> {
        Some(match line {
            "rents" => &mut self.rents,
            "mortgage_interest" => &mut self.mortgage_interest,
            "property_tax" => &mut self.property_tax,
            "insurance" => &mut self.insurance,
            "mortgage_insurance" => &mut self.mortgage_insurance,
            "management" => &mut self.management,
            "repairs" => &mut self.repairs,
            "maintenance" => &mut self.maintenance,
            "hoa" => &mut self.hoa,
            "depreciation" => &mut self.depreciation,
            "other" => &mut self.other,
            _ => return None,
        })
    }

    /// The value of the money line named `line`; zero for a name that is
    /// not one.
    pub fn line(&self, line: &str) -> Amount {
        self.lines()
            .iter()
            .find(|(k, _)| *k == line)
            .map_or(Amount::ZERO, |(_, v)| *v)
    }

    /// The one income line; every other entry of [`Self::lines`] is an expense.
    pub const INCOME_LINE: &'static str = "rents";

    /// Total deductible expenses: every line but [`Self::INCOME_LINE`], PLUS
    /// the owner-paid adders (real Schedule E expenses paid out of ledger).
    /// Derived from [`Self::lines`], so a line added there is an expense here
    /// by construction — that one list drives the sign check, the fill's
    /// refresh, the DTO, and this sum alike.
    pub fn expenses(&self) -> Amount {
        self.lines()
            .iter()
            .filter(|(line, _)| *line != Self::INCOME_LINE)
            .map(|(_, value)| *value)
            .sum::<Amount>()
            + self.owner_paid.total()
    }

    /// Income minus every expense line (owner-paid adders included). May be
    /// negative (a rental loss).
    pub fn net(&self) -> Amount {
        self.rents - self.expenses()
    }
}

/// The prior year's safe-harbor figures. `tax rollover` and `tax init` seed
/// them from the filed return when it is ingested (`crate::returns::seeds`,
/// ledger kind `document`), else from the prior year's estimate.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PriorYear {
    /// Prior-year total tax (Form 1040 line 24 less refundable credits such
    /// as the ACTC on line 28 — Form 2210 line 8) — the base of the
    /// 100%/110% safe harbor.
    pub total_tax: Amount,
    /// Prior-year AGI (Form 1040 line 11) — decides 100% vs 110%. May be
    /// negative (a loss year).
    pub agi: Amount,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct EstimatedPayment {
    /// ISO `YYYY-MM-DD` — estimated payments are credited when PAID.
    pub date: String,
    pub amount: Amount,
}

impl HouseholdFigures {
    /// No figure supplied — every field at its zero/empty default. Used to tell
    /// "the top-level figures were omitted" (a `filing_split`-only scenario) from
    /// "the top-level figures were filled in", without needing serde to
    /// distinguish an absent key from an explicit zero.
    pub fn is_empty(&self) -> bool {
        *self == HouseholdFigures::default()
    }

    /// Reject figures the engine cannot mean anything sensible by — the
    /// figure-level half of scenario validation (a [`Scenario`] adds its own
    /// schema/tax-year guards). Every check is a usage error (exit 2) naming the
    /// field; `label` names the source (the file path, or which spouse).
    pub(crate) fn validate(&self, label: &str) -> Result<(), CliError> {
        let bad = |msg: String| Err(CliError::Usage(format!("`{label}`: {msg}")));

        for (field, value) in [
            ("wages", self.wages),
            ("federal_withholding_ytd", self.federal_withholding_ytd),
            (
                "planned_additional_withholding",
                self.planned_additional_withholding,
            ),
            (
                "additional_medicare_withheld",
                self.additional_medicare_withheld,
            ),
            ("ordinary_dividends", self.ordinary_dividends),
            ("qualified_dividends", self.qualified_dividends),
            ("interest", self.interest),
            (
                "capital_gain_distributions",
                self.capital_gain_distributions,
            ),
            ("tax_exempt_interest", self.tax_exempt_interest),
            (
                "private_activity_bond_interest",
                self.private_activity_bond_interest,
            ),
            ("foreign_tax_paid", self.foreign_tax_paid),
            ("backup_withholding", self.backup_withholding),
            ("retirement_withholding", self.retirement_withholding),
            ("unlinked_wages", self.unlinked_wages),
            (
                "unlinked_federal_withholding_ytd",
                self.unlinked_federal_withholding_ytd,
            ),
            (
                "unlinked_additional_medicare_withheld",
                self.unlinked_additional_medicare_withheld,
            ),
            (
                "unlinked_ordinary_dividends",
                self.unlinked_ordinary_dividends,
            ),
            (
                "unlinked_qualified_dividends",
                self.unlinked_qualified_dividends,
            ),
            ("unlinked_interest", self.unlinked_interest),
            (
                "retirement_401k_contributed",
                self.retirement_401k_contributed,
            ),
            ("hsa_contributed", self.hsa_contributed),
            ("hsa_contributed_direct", self.hsa_contributed_direct),
            (
                "short_term_loss_carryforward",
                self.short_term_loss_carryforward,
            ),
            (
                "long_term_loss_carryforward",
                self.long_term_loss_carryforward,
            ),
            ("passive_loss_carryforward", self.passive_loss_carryforward),
            ("itemized.medical_paid", self.itemized.medical_paid),
            ("itemized.salt_paid", self.itemized.salt_paid),
            (
                "itemized.mortgage_interest",
                self.itemized.mortgage_interest,
            ),
            ("itemized.charitable", self.itemized.charitable),
            (
                "credits.dependent_care_paid",
                self.credits.dependent_care_paid,
            ),
            (
                "credits.education_expenses_paid",
                self.credits.education_expenses_paid,
            ),
            (
                "credits.dependent_care_fsa",
                self.credits.dependent_care_fsa,
            ),
            (
                "credits.dependent_care_fsa_grace_used",
                self.credits.dependent_care_fsa_grace_used,
            ),
            (
                "credits.dependent_care_fsa_forfeited",
                self.credits.dependent_care_fsa_forfeited,
            ),
            (
                "credits.spouse_earned_income",
                self.credits.spouse_earned_income.unwrap_or_default(),
            ),
        ] {
            if value.is_negative() {
                return bad(format!("{field} cannot be negative (got {value})"));
            }
        }
        // Each Schedule E worksheet line is a magnitude with a sign contract:
        // rents and every expense are non-negative. The property's *net* may be
        // negative (a rental loss is legitimate), but a negative input line would
        // flip into income (a negative expense), the worst failure mode — and
        // these lines will soon be machine-filled from `pmac`/`rpmfl`, where a
        // provider's sign convention (expenses as negatives) is a realistic path.
        for (i, p) in self.schedule_e.iter().enumerate() {
            for (field, value) in p.lines() {
                if value.is_negative() {
                    return bad(format!(
                        "schedule_e[{i}].{field} cannot be negative (got {value})"
                    ));
                }
            }
            // The owner-paid adders are payments too — same sign contract.
            for (field, value) in p.owner_paid.lines() {
                if value.is_negative() {
                    return bad(format!(
                        "schedule_e[{i}].owner_paid.{field} cannot be negative (got {value})"
                    ));
                }
            }
            for (j, a) in p.assets.iter().enumerate() {
                let at = format!("schedule_e[{i}].assets[{j}]");
                if a.placed_in_service_month().is_none() {
                    return bad(format!(
                        "{at}.placed_in_service `{}` is not a month (YYYY-MM)",
                        a.placed_in_service
                    ));
                }
                if a.basis.is_negative() || a.land.is_negative() {
                    return bad(format!(
                        "{at}: basis and land cannot be negative (got {} / {})",
                        a.basis, a.land
                    ));
                }
                if a.land > a.basis {
                    return bad(format!(
                        "{at}.land ({}) exceeds its basis ({}) — `basis` includes the land \
                         when `land` is given",
                        a.land, a.basis
                    ));
                }
            }
        }
        super::business::validate_all(&self.businesses, label)?;
        for (i, student) in self.credits.students.iter().enumerate() {
            for (field, value) in [
                ("qualified_expenses", student.qualified_expenses),
                ("tax_free_assistance", student.tax_free_assistance),
            ] {
                if value.is_negative() {
                    return bad(format!(
                        "credits.students[{i}].{field} cannot be negative (got {value})"
                    ));
                }
            }
        }
        let c = &self.credits;
        if c.dependent_care_fsa_forfeited > c.dependent_care_fsa + c.dependent_care_fsa_grace_used {
            return bad(format!(
                "credits.dependent_care_fsa_forfeited ({}) exceeds the benefits it comes out of \
                 (dependent_care_fsa {} + dependent_care_fsa_grace_used {})",
                c.dependent_care_fsa_forfeited,
                c.dependent_care_fsa,
                c.dependent_care_fsa_grace_used
            ));
        }
        if self.qualified_dividends > self.ordinary_dividends {
            return bad(format!(
                "qualified_dividends ({}) exceeds ordinary_dividends ({}) — \
                 1099-DIV box 1b is a subset of box 1a",
                self.qualified_dividends, self.ordinary_dividends
            ));
        }
        if self.unlinked_qualified_dividends > self.unlinked_ordinary_dividends {
            return bad(format!(
                "unlinked_qualified_dividends ({}) exceeds \
                 unlinked_ordinary_dividends ({}) — box 1b is a subset of box 1a",
                self.unlinked_qualified_dividends, self.unlinked_ordinary_dividends
            ));
        }
        // A contribution without the matching participation flag would be silently
        // dropped by the headroom gate — reject it so the fix is an obvious edit.
        if self.retirement_401k_contributed.is_positive() && !self.has_401k {
            return bad(
                "retirement_401k_contributed is set but has_401k is false — \
                 set has_401k: true to count the contribution"
                    .into(),
            );
        }
        for (field, set) in [
            ("hsa_contributed", self.hsa_contributed.is_positive()),
            (
                "hsa_contributed_direct",
                self.hsa_contributed_direct.is_positive(),
            ),
            ("hsa_catch_up_holders", self.hsa_catch_up_holders > 0),
        ] {
            if set && self.hsa_coverage == HsaCoverage::None {
                return bad(format!(
                    "{field} is set but hsa_coverage is none — \
                     set hsa_coverage to self_only or family"
                ));
            }
        }
        if self.hsa_catch_up_holders > 2 {
            return bad(format!(
                "hsa_catch_up_holders is {} — a return has at most two HSA account holders",
                self.hsa_catch_up_holders
            ));
        }
        if let Some(ira) = &self.ira {
            for (who, holder) in std::iter::once(("taxpayer", &ira.taxpayer))
                .chain(ira.spouse.iter().map(|h| ("spouse", h)))
            {
                holder.validate(who, label)?;
            }
            for (i, a) in ira.accounts.iter().enumerate() {
                if a.provider.trim().is_empty() || a.account.trim().is_empty() {
                    return bad(format!(
                        "ira.accounts[{i}] needs both `provider` (the position provider's CLI, \
                         e.g. `rhd`) and `account` (its account number or type, as `tax \
                         positions` lists it)"
                    ));
                }
                if let Some(first) = ira.accounts[..i]
                    .iter()
                    .find(|b| b.provider == a.provider && b.account == a.account)
                {
                    return bad(format!(
                        "ira.accounts[{i}] designates `{}` `{}` again (first as the {}'s) — an \
                         IRA belongs to one person",
                        a.provider,
                        a.account,
                        first.owner.as_str()
                    ));
                }
            }
        }
        if let Some(plan) = &self.withholding_plan {
            plan.validate(label)?;
        }
        // Only total tax has a floor: Form 1040 line 24 cannot go below zero,
        // but line 11 AGI is negative in a loss year (and the safe harbor
        // reads a negative AGI as simply "not over" the 110% line).
        if let Some(prior) = &self.prior_year {
            if prior.total_tax.is_negative() {
                return bad("prior_year.total_tax cannot be negative".into());
            }
        }
        for (key, amount) in &self.section_1231_losses {
            if section_1231_loss_year(key).is_none() {
                return bad(format!(
                    "section_1231_losses key `{key}` is not a loss year — name each entry \
                     `ty<YYYY>` (the tax year the net § 1231 loss arose)"
                ));
            }
            if amount.is_negative() {
                return bad(format!(
                    "section_1231_losses.{key} cannot be negative (got {amount}) — enter the \
                     nonrecaptured loss as a positive number"
                ));
            }
        }
        if let Some(sale) = &self.rental_sale {
            sale.validate(label)?;
            // The § 469(g) release and the sale are one event — a sale without
            // the disposition flag would compute a gain while still suspending
            // the losses the sale releases.
            if !self.rental_disposed {
                return bad(
                    "rental_sale is set but rental_disposed is false — a structured \
                     sale requires rental_disposed: true (the § 469(g) release and \
                     the sale travel together)"
                        .into(),
                );
            }
        }
        for (i, payment) in self.estimated_payments.iter().enumerate() {
            dates::parse_iso(&payment.date).map_err(|_| {
                CliError::Usage(format!(
                    "`{label}`: estimated_payments[{i}].date `{}` is not an ISO date (YYYY-MM-DD)",
                    payment.date
                ))
            })?;
            if payment.amount.is_negative() {
                return bad(format!("estimated_payments[{i}].amount cannot be negative"));
            }
        }
        if let Some(periods) = &self.period_income {
            for field in DatedField::ALL {
                let Some(series) = field.series(periods) else {
                    continue;
                };
                let key = field.key();
                dates::parse_iso(&series.through).map_err(|_| {
                    CliError::Usage(format!(
                        "`{label}`: period_income.{key}.through `{}` is not an ISO date \
                         (YYYY-MM-DD)",
                        series.through
                    ))
                })?;
                if field.floors_at_zero() && series.cumulative.iter().any(|a| a.is_negative()) {
                    return bad(format!("period_income.{key}.cumulative cannot be negative"));
                }
            }
        }
        Ok(())
    }

    /// Rewrite payment dates into zero-padded ISO form. `parse_iso` accepts
    /// `2026-4-15`, and every engine date comparison is a *string* comparison —
    /// `"2026-4-15" > "2026-09-15"` lexicographically, which would silently drop
    /// an April payment out of every quarter. Canonicalizing makes the ordering
    /// match the calendar.
    pub(crate) fn canonicalize_dates(&mut self) {
        for payment in &mut self.estimated_payments {
            if let Ok(civil) = dates::parse_iso(&payment.date) {
                payment.date = dates::fmt_iso(civil);
            }
        }
        if let Some(close) = self
            .rental_sale
            .as_mut()
            .and_then(|sale| sale.close_date.as_mut())
        {
            if let Ok(civil) = dates::parse_iso(close) {
                *close = dates::fmt_iso(civil);
            }
        }
        if let Some(periods) = self.period_income.as_mut() {
            for field in DatedField::ALL {
                if let Some(series) = field.series_mut(periods) {
                    if let Ok(civil) = dates::parse_iso(&series.through) {
                        series.through = dates::fmt_iso(civil);
                    }
                }
            }
        }
        for business in &mut self.businesses {
            business.canonicalize_dates();
        }
        if let Some(ira) = self.ira.as_mut() {
            ira.taxpayer.canonicalize_dates();
            if let Some(spouse) = ira.spouse.as_mut() {
                spouse.canonicalize_dates();
            }
        }
    }

    /// A validated, date-canonicalized copy — the same pass a top-level scenario
    /// gets on load, applied to a figure set that is user input in its own right
    /// (a `filing_split` spouse). `label` names the side for any error.
    pub(crate) fn validated(&self, label: &str) -> Result<HouseholdFigures, CliError> {
        self.validate(label)?;
        let mut figures = self.clone();
        figures.canonicalize_dates();
        Ok(figures)
    }

    /// Extra federal income tax withholding still to come this year: the
    /// structured `withholding_plan` projection when one exists (it supersedes
    /// the lump — two statements of the same future are never added), else the
    /// `planned_additional_withholding` lump.
    pub fn planned_future_withholding(&self) -> Amount {
        match &self.withholding_plan {
            Some(plan) => plan.remaining_total(),
            None => self.planned_additional_withholding,
        }
    }

    /// Total federal income tax withholding for the year: already withheld plus
    /// the projected remainder.
    pub fn withholding_total(&self) -> Amount {
        self.federal_withholding_ytd + self.planned_future_withholding()
    }

    /// The `section_1231_losses` ledger as `(loss year, amount)`, oldest
    /// first. Keys validation rejected are skipped.
    pub fn section_1231_loss_years(&self) -> Vec<(u16, Amount)> {
        let mut years: Vec<(u16, Amount)> = self
            .section_1231_losses
            .iter()
            .filter_map(|(k, a)| section_1231_loss_year(k).map(|y| (y, *a)))
            .collect();
        years.sort_by_key(|(y, _)| *y);
        years
    }

    /// Effective Schedule E net income: the bare `schedule_e_net` catch-all plus
    /// every per-property worksheet's net (income − expenses). The engine reads
    /// this everywhere it needs Schedule E, so a filer can hand-enter a single net
    /// or itemize a property (or both) and get identical downstream math.
    pub fn schedule_e_net_effective(&self) -> Amount {
        self.schedule_e_net
            + self
                .schedule_e
                .iter()
                .map(ScheduleEProperty::net)
                .sum::<Amount>()
    }

    pub fn estimated_payments_total(&self) -> Amount {
        self.estimated_payments.iter().map(|p| p.amount).sum()
    }

    /// Estimated payments credited on or before a date (ISO strings compare
    /// lexicographically, which is why the format is validated on load).
    pub fn estimated_paid_by(&self, date: &str) -> Amount {
        self.estimated_payments
            .iter()
            .filter(|p| p.date.as_str() <= date)
            .map(|p| p.amount)
            .sum()
    }
}

/// The tax year a `section_1231_losses` key names (`ty2024` → 2024).
pub fn section_1231_loss_year(key: &str) -> Option<u16> {
    let digits = key.strip_prefix("ty")?;
    if digits.len() != 4 || !digits.chars().all(|c| c.is_ascii_digit()) {
        return None;
    }
    digits.parse().ok()
}

/// The `section_1231_losses` key for a tax year.
pub fn section_1231_loss_key(year: u16) -> String {
    format!("ty{year}")
}

impl FilingSplit {
    /// The two spouses summed into one figure set — the basis for the joint
    /// return. `qualified_dividends` stays a subset of `ordinary_dividends`
    /// because each side's does.
    pub(crate) fn combined(&self) -> HouseholdFigures {
        let (a, b) = (&self.spouse_a, &self.spouse_b);
        HouseholdFigures {
            wages: a.wages + b.wages,
            federal_withholding_ytd: a.federal_withholding_ytd + b.federal_withholding_ytd,
            // Each side's FUTURE withholding, projected: a spouse's structured
            // plan supersedes that spouse's own lump before the two sides sum.
            // Check counts cannot sum, so the combined set carries no structured
            // plan of its own — the projection (a deterministic product) is
            // folded into the lump instead, and each separate return keeps its
            // own plan.
            planned_additional_withholding: a.planned_future_withholding()
                + b.planned_future_withholding(),
            withholding_plan: None,
            additional_medicare_withheld: a.additional_medicare_withheld
                + b.additional_medicare_withheld,
            short_term_gains: a.short_term_gains + b.short_term_gains,
            long_term_gains: a.long_term_gains + b.long_term_gains,
            ordinary_dividends: a.ordinary_dividends + b.ordinary_dividends,
            qualified_dividends: a.qualified_dividends + b.qualified_dividends,
            interest: a.interest + b.interest,
            capital_gain_distributions: a.capital_gain_distributions + b.capital_gain_distributions,
            tax_exempt_interest: a.tax_exempt_interest + b.tax_exempt_interest,
            private_activity_bond_interest: a.private_activity_bond_interest
                + b.private_activity_bond_interest,
            foreign_tax_paid: a.foreign_tax_paid + b.foreign_tax_paid,
            backup_withholding: a.backup_withholding + b.backup_withholding,
            retirement_withholding: a.retirement_withholding + b.retirement_withholding,
            unlinked_wages: a.unlinked_wages + b.unlinked_wages,
            unlinked_federal_withholding_ytd: a.unlinked_federal_withholding_ytd
                + b.unlinked_federal_withholding_ytd,
            unlinked_additional_medicare_withheld: a.unlinked_additional_medicare_withheld
                + b.unlinked_additional_medicare_withheld,
            unlinked_short_term_gains: a.unlinked_short_term_gains + b.unlinked_short_term_gains,
            unlinked_long_term_gains: a.unlinked_long_term_gains + b.unlinked_long_term_gains,
            unlinked_ordinary_dividends: a.unlinked_ordinary_dividends
                + b.unlinked_ordinary_dividends,
            unlinked_qualified_dividends: a.unlinked_qualified_dividends
                + b.unlinked_qualified_dividends,
            unlinked_interest: a.unlinked_interest + b.unlinked_interest,
            schedule_e_net: a.schedule_e_net + b.schedule_e_net,
            schedule_e: a.schedule_e.iter().chain(&b.schedule_e).cloned().collect(),
            // Spouse B's own businesses are the joint return's spouse's (and
            // a B-side `spouse` business is spouse A's).
            businesses: a
                .businesses
                .iter()
                .cloned()
                .chain(b.businesses.iter().cloned().map(|mut biz| {
                    biz.owner = biz.owner.swapped();
                    // Ids are unique per spouse block; one spouse B shares
                    // with A takes the first free `-spouse_b` suffix.
                    if let Some(id) = &mut biz.id {
                        *id = joint_business_id(id, &a.businesses, &b.businesses);
                    }
                    biz
                }))
                .collect(),
            // Each spouse's own: recorded, or that spouse's box-1 wages.
            social_security_wages: Some(a.social_security_wages.unwrap_or(a.wages)),
            spouse_social_security_wages: Some(b.social_security_wages.unwrap_or(b.wages)),
            short_term_loss_carryforward: a.short_term_loss_carryforward
                + b.short_term_loss_carryforward,
            long_term_loss_carryforward: a.long_term_loss_carryforward
                + b.long_term_loss_carryforward,
            passive_loss_carryforward: a.passive_loss_carryforward + b.passive_loss_carryforward,
            // A real-estate-professional election by either spouse makes the
            // jointly-held rental non-passive on the combined return.
            real_estate_professional: a.real_estate_professional || b.real_estate_professional,
            // Disposing of the jointly-held rental disposes it on either side.
            rental_disposed: a.rental_disposed || b.rental_disposed,
            // The jointly-held rental's sale is ONE event, not a summable figure.
            // `reject_unmergeable` — enforced at scenario load
            // (`Scenario::validate`) AND in `returns()` — guarantees at most one
            // side is present by the time this merge runs.
            rental_sale: a.rental_sale.clone().or_else(|| b.rental_sale.clone()),
            section_1231_other: a.section_1231_other + b.section_1231_other,
            // Each spouse's loss years, summed per year: the joint return's
            // lookback is both sides' nonrecaptured losses.
            section_1231_losses: {
                let mut merged = a.section_1231_losses.clone();
                for (year, amount) in &b.section_1231_losses {
                    *merged.entry(year.clone()).or_default() += *amount;
                }
                merged
            },
            student_loan_interest_paid: a.student_loan_interest_paid + b.student_loan_interest_paid,
            has_401k: a.has_401k || b.has_401k,
            retirement_401k_contributed: a.retirement_401k_contributed
                + b.retirement_401k_contributed,
            // HDHP coverage is a household attribute — take the broader of the two.
            hsa_coverage: a.hsa_coverage.max(b.hsa_coverage),
            hsa_contributed: a.hsa_contributed + b.hsa_contributed,
            hsa_contributed_direct: a.hsa_contributed_direct + b.hsa_contributed_direct,
            hsa_catch_up_holders: a.hsa_catch_up_holders + b.hsa_catch_up_holders,
            ira: combine_ira(&a.ira, &b.ira),
            itemized: Itemized {
                medical_paid: a.itemized.medical_paid + b.itemized.medical_paid,
                salt_paid: a.itemized.salt_paid + b.itemized.salt_paid,
                mortgage_interest: a.itemized.mortgage_interest + b.itemized.mortgage_interest,
                charitable: a.itemized.charitable + b.itemized.charitable,
            },
            credits: CreditExpenses {
                dependent_care_paid: a.credits.dependent_care_paid + b.credits.dependent_care_paid,
                // Each qualifying person is entered on one side, like a
                // CTC child.
                dependent_care_qualifying_persons: a.credits.dependent_care_qualifying_persons
                    + b.credits.dependent_care_qualifying_persons,
                dependent_care_fsa: a.credits.dependent_care_fsa + b.credits.dependent_care_fsa,
                dependent_care_fsa_grace_used: a.credits.dependent_care_fsa_grace_used
                    + b.credits.dependent_care_fsa_grace_used,
                dependent_care_fsa_forfeited: a.credits.dependent_care_fsa_forfeited
                    + b.credits.dependent_care_fsa_forfeited,
                // Form 2441 line 5 on the joint return: spouse B's own
                // earned income (line 4 is then spouse A's).
                spouse_earned_income: Some(b.wages + b.unlinked_wages),
                education_expenses_paid: a.credits.education_expenses_paid
                    + b.credits.education_expenses_paid,
                students: a
                    .credits
                    .students
                    .iter()
                    .chain(&b.credits.students)
                    .cloned()
                    .collect(),
            },
            dependents_ctc: a.dependents_ctc + b.dependents_ctc,
            prior_year: combine_prior(&a.prior_year, &b.prior_year),
            estimated_payments: a
                .estimated_payments
                .iter()
                .chain(&b.estimated_payments)
                .cloned()
                .collect(),
            period_income: PeriodIncome::combined(&a.period_income, &b.period_income),
        }
    }

    /// The three returns to compare, as validated + date-canonicalized figure
    /// sets paired with the status each is computed under:
    /// `(MFJ combined, MFS spouse A, MFS spouse B)`. A bad figure on either side
    /// is a usage error naming the side. No synthetic [`Scenario`] is minted —
    /// the engine computes a figure set directly.
    /// A rental sale is ONE event; two structured entries can't be summed like
    /// the money fields, and silently preferring one side would swallow the
    /// other's numbers — so both-sides-set is a usage error, not a merge. Called
    /// from BOTH gates a split passes through: [`Scenario::validate`] (the plain
    /// `tax estimate` over a split-only file reaches `combined()` via
    /// `effective_figures` without ever touching `returns()`) and [`Self::returns`].
    ///
    /// The same gates hold the IRA rule: a spouse block's `ira.spouse` carries
    /// only the other spouse's coverage — a contribution there would be
    /// counted on neither separate return, so it is a usage error.
    fn reject_unmergeable(&self) -> Result<(), CliError> {
        if self.spouse_a.rental_sale.is_some() && self.spouse_b.rental_sale.is_some() {
            return Err(CliError::Usage(
                "`filing_split`: both spouses carry a rental_sale — the jointly-held \
                 rental's sale is one event; enter it on exactly one spouse"
                    .into(),
            ));
        }
        for (side, figures) in [("spouse_a", &self.spouse_a), ("spouse_b", &self.spouse_b)] {
            if figures.credits.spouse_earned_income.is_some() {
                return Err(CliError::Usage(format!(
                    "`filing_split.{side}`: credits.spouse_earned_income is set — a split \
                     derives each spouse's earned income from the two blocks' wages; \
                     remove it"
                )));
            }
            if figures.ira.as_ref().is_some_and(|i| !i.accounts.is_empty()) {
                return Err(CliError::Usage(format!(
                    "`filing_split.{side}`: ira.accounts is set — the account designations \
                     feed `tax pull`'s fill of the top-level ira block; put them in the \
                     top-level `ira.accounts`"
                )));
            }
            let other = figures.ira.as_ref().and_then(|i| i.spouse.as_ref());
            let contributed = other.map_or(Amount::ZERO, |h| h.contributed);
            if contributed.is_positive() {
                return Err(CliError::Usage(format!(
                    "`filing_split.{side}`: ira.spouse.contributed is {contributed} — in a split \
                     block, enter each spouse's IRA contribution in their own block's \
                     ira.taxpayer; ira.spouse carries only the other spouse's coverage"
                )));
            }
            let set = other
                .map(IraHolder::form_8606_fields_set)
                .unwrap_or_default();
            if !set.is_empty() {
                return Err(CliError::Usage(format!(
                    "`filing_split.{side}`: ira.spouse sets {} — in a split block, enter each \
                     spouse's Form 8606 figures (basis, conversions, distributions, the \
                     December 31 value, a broker match) in their own block's ira.taxpayer; \
                     ira.spouse carries only the other spouse's coverage",
                    set.join(", ")
                )));
            }
        }
        Ok(())
    }

    pub fn returns(&self) -> Result<[(HouseholdFigures, FilingStatus); 3], CliError> {
        self.reject_unmergeable()?;
        // A separate return's Form 2441 Part III line 19 is the OTHER
        // spouse's earned income (a married filer not living apart).
        let separate = |own: &HouseholdFigures, other: &HouseholdFigures| {
            let mut f = own.clone();
            f.credits.spouse_earned_income = Some(other.wages + other.unlinked_wages);
            f
        };
        Ok([
            (
                self.combined().validated("filing_split (combined)")?,
                FilingStatus::Mfj,
            ),
            (
                separate(&self.spouse_a, &self.spouse_b).validated("filing_split.spouse_a")?,
                FilingStatus::Mfs,
            ),
            (
                separate(&self.spouse_b, &self.spouse_a).validated("filing_split.spouse_b")?,
                FilingStatus::Mfs,
            ),
        ])
    }
}

/// Combine two prior-year records: both → summed (as a joint prior year would
/// roughly be), one → that one, neither → none.
fn combine_prior(a: &Option<PriorYear>, b: &Option<PriorYear>) -> Option<PriorYear> {
    match (a, b) {
        (Some(a), Some(b)) => Some(PriorYear {
            total_tax: a.total_tax + b.total_tax,
            agi: a.agi + b.agi,
        }),
        (Some(x), None) | (None, Some(x)) => Some(x.clone()),
        (None, None) => None,
    }
}

/// Combine two spouse blocks' IRAs for the joint return: each block's own
/// `taxpayer` IRA becomes one of the two on the joint return. A block's
/// `spouse` (the other spouse's coverage only) is used when the other block
/// carries no IRA of its own.
fn combine_ira(a: &Option<IraFigures>, b: &Option<IraFigures>) -> Option<IraFigures> {
    match (a, b) {
        (Some(a), Some(b)) => Some(IraFigures {
            taxpayer: a.taxpayer.clone(),
            spouse: Some(b.taxpayer.clone()),
            lived_apart_all_year: a.lived_apart_all_year || b.lived_apart_all_year,
            // A spouse block carries no designations (`reject_unmergeable`).
            accounts: Vec::new(),
        }),
        (Some(x), None) | (None, Some(x)) => Some(x.clone()),
        (None, None) => None,
    }
}

impl Scenario {
    /// Read the year's scenario through the store backend. A missing file is
    /// `NotFound` (exit 4) naming the exact path to create.
    pub fn load(store: &Store, year: u16) -> Result<Scenario, CliError> {
        Self::load_with_raw(store, year).map(|(scenario, _, _)| scenario)
    }

    /// [`Scenario::load`] that also hands back the raw JSON it was parsed
    /// from and the display path — ONE read, so a command that needs both
    /// the engine's view and the raw provenance maps (`tax estimate`) sees
    /// one consistent file, not two reads that could straddle a write.
    pub fn load_with_raw(
        store: &Store,
        year: u16,
    ) -> Result<(Scenario, serde_json::Value, String), CliError> {
        let (text, shown) = read_text(store, year)?;
        let raw = value_of(&text, &shown)?;
        let scenario = match Self::from_value(&raw, year, &shown) {
            Ok(scenario) => scenario,
            // A shape error from a `Value` carries no position; the person
            // editing the file wants `line 14 column 9`, so the error path
            // (only) re-parses the text to say where.
            Err(e) => {
                if let Err(positioned) = serde_json::from_str::<Scenario>(&text) {
                    return Err(CliError::Usage(format!(
                        "`{shown}` is not a valid {SCENARIO_SCHEMA}: {positioned}"
                    )));
                }
                return Err(e);
            }
        };
        Ok((scenario, raw, shown))
    }

    /// [`Scenario::load`] for a scenario already in hand as raw JSON — the
    /// check a command that REWRITES the scenario runs before writing, so a
    /// figure that would leave the file unloadable (a string where a count
    /// belongs, a negative where none is allowed) is refused and not written.
    /// Deserializes from the borrowed value (no clone).
    pub fn from_value(
        value: &serde_json::Value,
        year: u16,
        shown: &str,
    ) -> Result<Scenario, CliError> {
        let mut scenario = Scenario::deserialize(value).map_err(|e| {
            CliError::Usage(format!("`{shown}` is not a valid {SCENARIO_SCHEMA}: {e}"))
        })?;
        scenario.validate(year, shown)?;
        scenario.canonicalize_dates();
        scenario.attach_year_end_readings();
        Ok(scenario)
    }

    /// Set each top-level IRA holder's [`IraHolder::year_end_reading`] from
    /// the `pulled` stamp `tax pull`'s positions fill leaves on its
    /// `year_end_value`, so Form 8606 can say whether line 6 is the year-end
    /// reading or a provisional one. A `sources` entry describing the live
    /// value wins over the stamp (`provenance::trail`'s precedence): the
    /// figure is then a hand figure.
    fn attach_year_end_readings(&mut self) {
        let Some(ira) = self.figures.ira.as_mut() else {
            return;
        };
        for (who, holder) in [
            ("taxpayer", Some(&mut ira.taxpayer)),
            ("spouse", ira.spouse.as_mut()),
        ] {
            let Some(h) = holder else {
                continue;
            };
            let Some(live) = h.year_end_value else {
                continue;
            };
            let path = format!("ira.{who}.year_end_value");
            let hand = self
                .sources
                .as_ref()
                .and_then(|m| m.get(&path))
                .is_some_and(|e| crate::provenance::describes_live(e, Some(live)));
            if hand {
                continue;
            }
            h.year_end_reading = self
                .pulled
                .as_ref()
                .and_then(|m| m.get(&path))
                .filter(|s| s.provider == POSITIONS_FILL_SOURCE)
                .map(|s| YearEndReading {
                    as_of: s.as_of.clone(),
                    captures: s.captures.clone().unwrap_or_default(),
                });
        }
    }

    /// Read the year's scenario as **raw JSON** — for the command-layer paths
    /// that rewrite it (`tax pull`, `tax note figure`) or read beside the
    /// engine's view (`estimate --why`, `doctor`): the human's key order,
    /// `note`, and every field they don't touch survive a rewrite this way.
    /// Checks only that it is an object declaring the right schema —
    /// validating the figures for the engine is [`Scenario::load`]'s job.
    /// Returns the value and its display path; a missing file is the same
    /// exit-4 as `load`.
    pub fn load_value(store: &Store, year: u16) -> Result<(serde_json::Value, String), CliError> {
        let (text, shown) = read_text(store, year)?;
        Ok((value_of(&text, &shown)?, shown))
    }

    /// The figures the plain (`tax estimate`, no `--split`) computation should
    /// use. When a `filing_split` is present it is the household's single source
    /// of truth: if the top-level figures were left empty, the estimate is over
    /// the two spouses **combined** (so a split-only scenario reports the real
    /// household, not $0). If the top-level figures were also filled in, they win
    /// here and `--split` will flag any disagreement. Returns a borrow in the
    /// common case, an owned sum only when deriving from the split.
    pub fn effective_figures(&self) -> Cow<'_, HouseholdFigures> {
        match &self.filing_split {
            Some(split) if self.figures.is_empty() => Cow::Owned(split.combined()),
            _ => Cow::Borrowed(&self.figures),
        }
    }

    /// Rewrite payment dates into zero-padded ISO form (delegates to the
    /// figures — see [`HouseholdFigures::canonicalize_dates`]).
    pub(crate) fn canonicalize_dates(&mut self) {
        self.figures.canonicalize_dates();
        // The ledger's dates too (validated ISO; zero-padded here so the
        // file's own spelling never sorts wrong).
        let canon = |date: &mut String| {
            if let Ok(civil) = dates::parse_iso(date) {
                *date = dates::fmt_iso(civil);
            }
        };
        if let Some(sources) = &mut self.sources {
            for entry in sources.values_mut() {
                canon(&mut entry.recorded_on);
                for prev in &mut entry.history {
                    canon(&mut prev.recorded_on);
                }
            }
        }
        for decision in &mut self.decisions {
            canon(&mut decision.body.decided_on);
            for prev in &mut decision.history {
                canon(&mut prev.decided_on);
            }
        }
    }

    /// Reject what the engine cannot mean anything sensible by: the scenario's
    /// own schema/tax-year guards, then the figure-level checks. Every check is a
    /// usage error (exit 2) naming the field, because the fix is always an edit
    /// to the scenario file.
    fn validate(&self, year: u16, shown: &str) -> Result<(), CliError> {
        if self.schema != SCENARIO_SCHEMA {
            return Err(CliError::Usage(format!(
                "`{shown}`: declares schema `{}`, expected `{SCENARIO_SCHEMA}`",
                self.schema
            )));
        }
        if let Some(declared) = self.tax_year {
            if declared != year {
                return Err(CliError::Usage(format!(
                    "`{shown}`: declares tax_year {declared} but the estimate is for {year} \
                     (copied forward from a prior year?)"
                )));
            }
        }
        if let Some(split) = &self.filing_split {
            split.reject_unmergeable()?;
        }
        if let Some(savings) = &self.savings {
            savings.validate(shown)?;
        }
        if let Some(ma) = &self.ma {
            ma.validate(shown)?;
            // A cheap consistency guard: MA-period wages can't exceed the
            // household's year. Only checked when the top-level figures carry
            // wages (a split-only file leaves them empty).
            let household_wages = self.figures.wages + self.figures.unlinked_wages;
            if household_wages.is_positive() && ma.wages > household_wages {
                return Err(CliError::Usage(format!(
                    "`{shown}`: ma.wages ({}) exceeds household wages ({})",
                    ma.wages.money(),
                    household_wages.money()
                )));
            }
        }
        if let Some(sources) = &self.sources {
            validate_sources(sources, shown)?;
        }
        validate_decisions(&self.decisions, shown)?;
        self.figures.validate(shown)
    }
}

/// The ledger's content checks (its shape is serde's): every key is a
/// figure path (parsable, and one a figure can live at), every `value` is
/// money, every `recorded_on` is an ISO date — on the entry and on every
/// `history` element, every linked decision id a slug, every `fact:` source
/// a fact id. A mistyped key would
/// otherwise read back as a trail that covers nothing.
fn validate_sources(sources: &BTreeMap<String, SourceEntry>, shown: &str) -> Result<(), CliError> {
    let bad =
        |key: &str, msg: String| Err(CliError::Usage(format!("`{shown}`: sources.{key}: {msg}")));
    for (key, entry) in sources {
        if let Err(e) = figure_path_error(key) {
            return bad(key, format!("the key is not a figure path ({e})"));
        }
        let check = |label: &str, value: &str, recorded_on: &str| -> Result<(), CliError> {
            if let Err(e) = Amount::parse(value) {
                return bad(key, format!("{label}value {e}"));
            }
            if dates::parse_iso(recorded_on).is_err() {
                return bad(
                    key,
                    format!("{label}recorded_on `{recorded_on}` is not an ISO date (YYYY-MM-DD)"),
                );
            }
            Ok(())
        };
        check("", &entry.value, &entry.recorded_on)?;
        for (i, prev) in entry.history.iter().enumerate() {
            check(&format!("history.{i}."), &prev.value, &prev.recorded_on)?;
        }
        // A `fact:` source names a fact id; any other spelling could never
        // be found in the facts store.
        let sources = std::iter::once((String::new(), &entry.source)).chain(
            entry
                .history
                .iter()
                .enumerate()
                .map(|(i, h)| (format!("history.{i}."), &h.source)),
        );
        for (label, source) in sources {
            if source.kind == SourceKind::Fact && !crate::facts::is_fact_id(&source.reference) {
                return bad(
                    key,
                    format!(
                        "{label}source `fact:{}` does not name a fact id (slug)",
                        source.reference
                    ),
                );
            }
        }
        if let Some(id) = entry.decisions.iter().find(|id| !is_decision_id(id)) {
            return bad(
                key,
                format!("decisions: `{id}` is not a decision id (slug)"),
            );
        }
    }
    Ok(())
}

/// Is `path` a figure path in both senses — the grammar
/// (`figure_path::segments`) and the meaning (`figure_path::is_figure_path`:
/// not the envelope, a ledger, or a non-money leaf)?
fn figure_path_error(path: &str) -> Result<(), String> {
    crate::figure_path::segments(path)?;
    if !crate::figure_path::is_figure_path(path) {
        return Err(format!("`{path}` is not a path a figure can live at"));
    }
    Ok(())
}

/// The decisions ledger's content checks: unique slug ids, ISO
/// `decided_on` dates (on the live version and every history element),
/// and every linked `figures` path a figure path. Each error names the
/// offending decision. Whether a linked figure EXISTS is the doctor's
/// question (`decision-links`), not a load failure — a decision may be
/// recorded before the figure it governs is.
fn validate_decisions(decisions: &[Decision], shown: &str) -> Result<(), CliError> {
    let bad = |id: &str, msg: String| {
        Err(CliError::Usage(format!(
            "`{shown}`: decisions `{id}`: {msg}"
        )))
    };
    let mut seen = std::collections::BTreeSet::new();
    for d in decisions {
        if !is_decision_id(&d.id) {
            return bad(
                &d.id,
                "the id is not a slug (lowercase letters, digits and single `-`)".into(),
            );
        }
        if !seen.insert(d.id.as_str()) {
            return bad(&d.id, "the id is used twice".into());
        }
        let check = |label: &str, body: &DecisionBody| -> Result<(), CliError> {
            if dates::parse_iso(&body.decided_on).is_err() {
                return bad(
                    &d.id,
                    format!(
                        "{label}decided_on `{}` is not an ISO date (YYYY-MM-DD)",
                        body.decided_on
                    ),
                );
            }
            if let Some(e) = body.figures.iter().find_map(|p| figure_path_error(p).err()) {
                return bad(&d.id, format!("{label}figures: {e}"));
            }
            Ok(())
        };
        check("", &d.body)?;
        for (i, prev) in d.history.iter().enumerate() {
            check(&format!("history.{i}."), prev)?;
        }
    }
    Ok(())
}

/// The exit-4 error for a year with no scenario file, naming the exact path
/// to create — shared by every reader so the hint never drifts.
fn missing(year: u16, shown: &str) -> CliError {
    CliError::NotFound(format!(
        "no estimate scenario for tax year {year} — create `{shown}` \
         (schema `{SCENARIO_SCHEMA}`)"
    ))
}

/// The ONE read of the year's scenario file: its text and display path.
fn read_text(store: &Store, year: u16) -> Result<(String, String), CliError> {
    let rel = scenario_rel(year);
    let shown = store.backend().display_path(&rel);
    match store.backend().read_file(&rel)? {
        Some(text) => Ok((text, shown)),
        None => Err(missing(year, &shown)),
    }
}

/// The text as raw JSON, checked to be an object declaring the right
/// schema (a syntax error keeps serde's line/column).
fn value_of(text: &str, shown: &str) -> Result<serde_json::Value, CliError> {
    let scenario: serde_json::Value = serde_json::from_str(text)
        .map_err(|e| CliError::Usage(format!("`{shown}` is not valid JSON: {e}")))?;
    if !scenario.is_object() {
        return Err(CliError::Usage(format!(
            "`{shown}` is not a JSON object (schema `{SCENARIO_SCHEMA}`)"
        )));
    }
    if let Some(declared) = scenario.get("schema").and_then(serde_json::Value::as_str) {
        if declared != SCENARIO_SCHEMA {
            return Err(CliError::Usage(format!(
                "`{shown}`: declares schema `{declared}`, expected `{SCENARIO_SCHEMA}`"
            )));
        }
    }
    Ok(scenario)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_sources_ledger_round_trips_and_its_absence_is_still_valid() {
        // Without `sources`: unchanged behaviour.
        let bare = parse(SAMPLE).unwrap();
        assert!(bare.sources.is_none());

        // With one: typed, keyed by figure path, every field carried.
        let s = parse(
            r#"{
              "schema": "estimate-scenario/v1",
              "filing_status": "mfj",
              "wages": "100000",
              "schedule_e": [{ "property": "unit A", "rents": "2000", "depreciation": "1234.56" }],
              "pulled": { "wages": { "provider": "insp", "as_of": "2026-08-01" } },
              "sources": {
                "schedule_e.0.depreciation": {
                  "value": "1234.56",
                  "source": { "kind": "computed", "ref": "building_basis / 27.5" },
                  "rationale": "27.5-yr straight line on the building basis",
                  "recorded_on": "2026-02-17",
                  "session": "filing-2025",
                  "previous": {
                    "value": "1000.00",
                    "source": { "kind": "owner", "ref": "owner, 2026-01-05" },
                    "rationale": "placeholder",
                    "recorded_on": "2026-01-05"
                  }
                }
              }
            }"#,
        )
        .unwrap();
        let ledger = s.sources.as_ref().unwrap();
        let entry = &ledger["schedule_e.0.depreciation"];
        assert_eq!(entry.value, "1234.56");
        assert_eq!(entry.source.kind, SourceKind::Computed);
        assert_eq!(entry.source.reference, "building_basis / 27.5");
        assert_eq!(entry.recorded_on, "2026-02-17");
        assert_eq!(entry.session.as_deref(), Some("filing-2025"));
        // The legacy one-step `previous` reads as the oldest history entry.
        assert_eq!(entry.history.len(), 1);
        assert_eq!(entry.history[0].value, "1000.00");
        assert_eq!(entry.history[0].session, None);
        // The engine never reads it: the figures are exactly what they were.
        assert_eq!(
            s.figures.schedule_e[0].depreciation,
            Amount::from_dollars(1234) + Amount::from_cents(56)
        );
        // Round trip: serializing an entry re-reads identically, `ref` spelled
        // as on the wire and the optional fields omitted when absent.
        let minimal = SourceEntry {
            value: "5.00".into(),
            source: SourceRef {
                kind: SourceKind::Owner,
                reference: "owner".into(),
            },
            rationale: "why".into(),
            recorded_on: "2026-09-20".into(),
            session: None,
            decisions: Vec::new(),
            history: Vec::new(),
            recurring: true,
        };
        let wire = serde_json::to_value(&minimal).unwrap();
        assert_eq!(wire["source"]["ref"], "owner");
        assert!(wire.get("session").is_none() && wire.get("history").is_none());
        assert!(wire.get("decisions").is_none() && wire.get("previous").is_none());
        // Recurring is the default: absent on the wire, and absent reads back
        // as recurring (a file written before the marker loads unchanged).
        assert!(wire.get("recurring").is_none());
        let one_off = SourceEntry {
            recurring: false,
            ..minimal.clone()
        };
        let wire_one_off = serde_json::to_value(&one_off).unwrap();
        assert_eq!(wire_one_off["recurring"], false);
        assert_eq!(
            serde_json::from_value::<SourceEntry>(wire_one_off).unwrap(),
            one_off
        );
        assert_eq!(
            serde_json::from_value::<SourceEntry>(wire).unwrap(),
            minimal
        );
        // With history and decision links: every element carried, and a
        // `previous` beside a `history` lands oldest of all (it predates
        // the history field).
        let full: SourceEntry = serde_json::from_value(serde_json::json!({
            "value": "7.00",
            "source": { "kind": "owner", "ref": "owner" },
            "rationale": "third",
            "recorded_on": "2026-09-20",
            "decisions": ["keep-headroom-2026-09-20"],
            "history": [{
                "value": "6.00", "source": { "kind": "owner", "ref": "owner" },
                "rationale": "second", "recorded_on": "2026-09-10", "session": "s2"
            }],
            "previous": {
                "value": "5.00", "source": { "kind": "owner", "ref": "owner" },
                "rationale": "first", "recorded_on": "2026-09-01"
            }
        }))
        .unwrap();
        assert_eq!(full.decisions, vec!["keep-headroom-2026-09-20"]);
        let rationales: Vec<&str> = full.history.iter().map(|h| h.rationale.as_str()).collect();
        assert_eq!(rationales, vec!["first", "second"]);
        assert_eq!(full.history[1].session.as_deref(), Some("s2"));
        let wire = serde_json::to_value(&full).unwrap();
        assert!(wire.get("previous").is_none(), "migrated on write");
        assert_eq!(wire["history"].as_array().unwrap().len(), 2);
        assert_eq!(serde_json::from_value::<SourceEntry>(wire).unwrap(), full);
        // The superseded form of an entry is exactly its history element.
        assert_eq!(full.to_history().rationale, "third");
    }

    #[test]
    fn a_decisions_ledger_round_trips_and_is_validated_on_read() {
        let s = parse(
            r#"{
              "schema": "estimate-scenario/v1",
              "filing_status": "mfj",
              "withholding_plan": { "remaining_checks": 8, "per_check_regular": "1000", "per_check_extra": "200" },
              "decisions": [{
                "id": "extra-withholding-headroom-2026-09-20",
                "decided_on": "2026-9-20",
                "topic": "extra withholding",
                "chosen": "keep per-check extra at 200",
                "rejected": [{ "option": "drop to 90", "because": "no headroom for a Q4 bonus" }],
                "premises": ["bonus timing unknown"],
                "revisit_when": ["bonus date is known"],
                "figures": ["withholding_plan.per_check_extra"],
                "sources": ["cli:insp paystubs"],
                "session": "s1",
                "history": [{
                  "decided_on": "2026-08-01",
                  "topic": "extra withholding",
                  "chosen": "drop to 90"
                }]
              }]
            }"#,
        )
        .unwrap();
        assert_eq!(s.decisions.len(), 1);
        let d = &s.decisions[0];
        assert_eq!(d.id, "extra-withholding-headroom-2026-09-20");
        assert_eq!(d.body.rejected[0].because, "no headroom for a Q4 bonus");
        assert_eq!(d.body.figures, vec!["withholding_plan.per_check_extra"]);
        assert_eq!(d.history[0].chosen, "drop to 90");
        assert!(d.history[0].rejected.is_empty());
        // Validate, then canonicalize: the date is zero-padded.
        let mut s = s;
        s.validate(2026, "f").unwrap();
        s.canonicalize_dates();
        assert_eq!(s.decisions[0].body.decided_on, "2026-09-20");
        // Round trip: the flattened body reads back identically; empty
        // lists and an absent session are omitted on the wire.
        let wire = serde_json::to_value(&s.decisions[0]).unwrap();
        assert_eq!(wire["topic"], "extra withholding");
        assert!(wire["history"][0].get("rejected").is_none());
        assert_eq!(
            serde_json::from_value::<Decision>(wire).unwrap(),
            s.decisions[0]
        );
        // The engine never reads it: the figures are exactly what they were.
        assert_eq!(
            s.figures
                .withholding_plan
                .as_ref()
                .unwrap()
                .remaining_checks,
            8
        );

        // Shape: an unknown key inside a decision is an error (through the
        // flatten), not a silently-dropped field.
        let typo = r#"{ "schema": "estimate-scenario/v1", "filing_status": "mfj",
          "decisions": [{ "id": "a", "decided_on": "2026-01-01", "topic": "t", "chosen": "c",
            "premise": ["typo"] }] }"#;
        assert!(parse(typo).unwrap_err().to_string().contains("premise"));

        // Content: each check names the offending id.
        let one = |id: &str, date: &str, figure: &str| {
            format!(
                r#"{{ "schema": "estimate-scenario/v1", "filing_status": "mfj",
                  "decisions": [
                    {{ "id": "ok-one", "decided_on": "2026-01-01", "topic": "t", "chosen": "c" }},
                    {{ "id": "{id}", "decided_on": "{date}", "topic": "t", "chosen": "c",
                       "figures": ["{figure}"] }}
                  ] }}"#
            )
        };
        let err = |raw: String| {
            parse(&raw)
                .unwrap()
                .validate(2026, "f")
                .unwrap_err()
                .to_string()
        };
        assert!(
            err(one("ok-one", "2026-01-02", "wages")).contains("`ok-one`: the id is used twice")
        );
        assert!(
            err(one("Bad Id", "2026-01-02", "wages")).contains("`Bad Id`: the id is not a slug")
        );
        assert!(err(one("late", "Jan 2", "wages")).contains("`late`: decided_on `Jan 2`"));
        assert!(err(one("nf", "2026-01-02", "savings.hysa_apy"))
            .contains("`nf`: figures: `savings.hysa_apy` is not a path a figure can live at"));
        assert!(err(one("syntax", "2026-01-02", "a..b")).contains("`syntax`: figures:"));
        assert!(parse(&one("fine", "2026-01-02", "wages"))
            .unwrap()
            .validate(2026, "f")
            .is_ok());
        assert!(is_decision_id("a-b-1") && !is_decision_id("a--b") && !is_decision_id("-a"));
        assert!(!is_decision_id("") && !is_decision_id("A") && !is_decision_id("a_b"));
    }

    #[test]
    fn a_malformed_ledger_entry_is_rejected_on_read() {
        // An unknown key inside an entry, and an unknown source kind: both
        // are errors, not silently-ignored provenance.
        let unknown_key = r#"{
          "schema": "estimate-scenario/v1", "filing_status": "mfj",
          "sources": { "wages": { "value": "1", "source": { "kind": "owner", "ref": "x" },
            "rationale": "r", "recorded_on": "2026-01-01", "sesion": "typo" } }
        }"#;
        assert!(parse(unknown_key).is_err());
        let bad_kind = r#"{
          "schema": "estimate-scenario/v1", "filing_status": "mfj",
          "sources": { "wages": { "value": "1", "source": { "kind": "guess", "ref": "x" },
            "rationale": "r", "recorded_on": "2026-01-01" } }
        }"#;
        assert!(parse(bad_kind).is_err());
        assert_eq!(SourceKind::parse("document"), Some(SourceKind::Document));
        assert_eq!(SourceKind::parse("guess"), None);

        // Content checks run in validate: a key that is not a figure path, a
        // value that is not money, a date that is not ISO — each named.
        let entry = |key: &str, value: &str, date: &str| {
            format!(
                r#"{{ "schema": "estimate-scenario/v1", "filing_status": "mfj", "wages": "1",
                  "sources": {{ "{key}": {{ "value": "{value}",
                    "source": {{ "kind": "owner", "ref": "x" }}, "rationale": "r",
                    "recorded_on": "{date}" }} }} }}"#
            )
        };
        let err = |raw: String| {
            parse(&raw)
                .unwrap()
                .validate(2026, "f")
                .unwrap_err()
                .to_string()
        };
        assert!(err(entry("Wages", "1", "2026-01-01")).contains("sources.Wages"));
        assert!(err(entry("wages", "lots", "2026-01-01")).contains("value"));
        assert!(err(entry("wages", "1", "Jan 1")).contains("recorded_on"));
        let mut ok = parse(&entry("wages", "1", "2026-1-5")).unwrap();
        assert!(ok.validate(2026, "f").is_ok());
        ok.canonicalize_dates();
        assert_eq!(ok.sources.unwrap()["wages"].recorded_on, "2026-01-05");

        // A `fact:` source must name a fact id (a slug).
        let fact_source = |reference: &str| {
            format!(
                r#"{{ "schema": "estimate-scenario/v1", "filing_status": "mfj", "dependents_ctc": 1,
                  "sources": {{ "dependents_ctc": {{ "value": "1",
                    "source": {{ "kind": "fact", "ref": "{reference}" }}, "rationale": "r",
                    "recorded_on": "2026-01-01" }} }} }}"#
            )
        };
        assert_eq!(SourceKind::parse("fact"), Some(SourceKind::Fact));
        assert!(parse(&fact_source("birth-2026-01-01"))
            .unwrap()
            .validate(2026, "f")
            .is_ok());
        assert!(err(fact_source("Birth Nov")).contains("does not name a fact id"));
    }

    /// Fully synthetic — no figure here resembles a real return.
    const SAMPLE: &str = r#"{
      "schema": "estimate-scenario/v1",
      "filing_status": "mfj",
      "wages": "100000",
      "federal_withholding_ytd": 5000,
      "ordinary_dividends": "1000.50",
      "qualified_dividends": "800",
      "estimated_payments": [{ "date": "2026-04-15", "amount": "250" }]
    }"#;

    fn parse(raw: &str) -> Result<Scenario, serde_json::Error> {
        serde_json::from_str(raw)
    }

    #[test]
    fn schedule_e_worksheet_sums_into_the_effective_net_with_the_flat_field() {
        let s = parse(
            r#"{
              "schema": "estimate-scenario/v1",
              "filing_status": "mfj",
              "schedule_e_net": "1000",
              "schedule_e": [
                { "property": "Rental A", "rents": "24000", "mortgage_interest": "18000",
                  "property_tax": "4000", "management": "2400", "depreciation": "9000",
                  "maintenance": "350", "hoa": "850" }
              ]
            }"#,
        )
        .expect("parses");
        // net = 24000 − (18000 + 4000 + 2400 + 9000 + 350 + 850) = −10600 (a loss)…
        assert_eq!(s.figures.schedule_e[0].net(), Amount::from_dollars(-10600));
        // …plus the bare catch-all: −10600 + 1000 = −9600.
        assert_eq!(
            s.figures.schedule_e_net_effective(),
            Amount::from_dollars(-9600)
        );
        // No worksheet → just the flat field.
        let flat = parse(
            r#"{ "schema": "estimate-scenario/v1", "filing_status": "mfj", "schedule_e_net": "500" }"#,
        )
        .unwrap();
        assert_eq!(
            flat.figures.schedule_e_net_effective(),
            Amount::from_dollars(500)
        );
        // An unknown worksheet key is rejected (deny_unknown_fields), like the
        // rest of the strict scenario.
        assert!(parse(
            r#"{ "schema": "estimate-scenario/v1", "filing_status": "mfj",
                 "schedule_e": [{ "property": "x", "rentz": "1" }] }"#,
        )
        .is_err());
    }

    /// The owner-paid adders SUM into their lines when the property nets:
    /// a machine-fed `repairs` beside the owner's own out-of-ledger repairs
    /// counts both, and every adder shares the non-negative sign contract.
    #[test]
    fn owner_paid_adders_sum_into_the_property_net() {
        let s = parse(
            r#"{
              "schema": "estimate-scenario/v1",
              "filing_status": "mfj",
              "schedule_e": [
                { "property": "Rental A", "rents": "24000", "repairs": "820.20",
                  "maintenance": "350",
                  "owner_paid": { "repairs": "600", "hoa": "850.50" } }
              ]
            }"#,
        )
        .expect("parses");
        let w = &s.figures.schedule_e[0];
        assert_eq!(w.owner_paid.repairs, Amount::from_dollars(600));
        assert_eq!(w.owner_paid.total(), Amount::from_cents(145_050));
        assert!(!w.owner_paid.is_empty());
        // The base lines are untouched by the adders…
        assert_eq!(w.repairs, Amount::from_cents(82_020));
        assert_eq!(w.hoa, Amount::ZERO);
        // …while expenses and the net carry both: 820.20 + 350 + 600 + 850.50.
        assert_eq!(w.expenses(), Amount::from_cents(262_070));
        assert_eq!(w.net(), Amount::from_cents(2_400_000 - 262_070));
        assert_eq!(s.figures.schedule_e_net_effective(), w.net());

        // An absent block is the zero default, and the net is the plain sum.
        let plain = parse(
            r#"{ "schema": "estimate-scenario/v1", "filing_status": "mfj",
                 "schedule_e": [{ "property": "x", "rents": "100", "repairs": "40" }] }"#,
        )
        .unwrap();
        assert!(plain.figures.schedule_e[0].owner_paid.is_empty());
        assert_eq!(plain.figures.schedule_e[0].net(), Amount::from_dollars(60));

        // Unknown adder keys are rejected (a typo must not silently vanish),
        // and so is a negative adder (it would flip into income).
        assert!(parse(
            r#"{ "schema": "estimate-scenario/v1", "filing_status": "mfj",
                 "schedule_e": [{ "property": "x", "owner_paid": { "rents": "1" } }] }"#,
        )
        .is_err());
        let negative = parse(
            r#"{ "schema": "estimate-scenario/v1", "filing_status": "mfj",
                 "schedule_e": [{ "property": "x", "owner_paid": { "repairs": "-1" } }] }"#,
        )
        .unwrap();
        let err = negative
            .figures
            .validate("x")
            .expect_err("a negative adder must be rejected")
            .to_string();
        assert!(
            err.contains("owner_paid.repairs cannot be negative"),
            "{err}"
        );
    }

    #[test]
    fn a_negative_schedule_e_expense_line_is_rejected_but_a_loss_is_allowed() {
        // A negative expense would flip into income (the worst failure mode);
        // validate rejects it, naming the property index and field.
        let bad = parse(
            r#"{ "schema": "estimate-scenario/v1", "filing_status": "mfj",
                 "schedule_e": [{ "property": "R", "rents": "24000", "repairs": "-50000" }] }"#,
        )
        .unwrap();
        let err = bad
            .figures
            .validate("x")
            .expect_err("a negative expense line must be rejected");
        assert!(err.to_string().contains("schedule_e[0].repairs"), "{err}");
        // The newer hand lines are under the same sign contract.
        let bad_hoa = parse(
            r#"{ "schema": "estimate-scenario/v1", "filing_status": "mfj",
                 "schedule_e": [{ "property": "R", "rents": "24000", "hoa": "-850" }] }"#,
        )
        .unwrap();
        let err = bad_hoa
            .figures
            .validate("x")
            .expect_err("a negative hoa line must be rejected");
        assert!(err.to_string().contains("schedule_e[0].hoa"), "{err}");
        // A rental LOSS (net negative from legitimate, non-negative expenses) is
        // still allowed — it is the input *lines* that have a sign contract.
        let loss = parse(
            r#"{ "schema": "estimate-scenario/v1", "filing_status": "mfj",
                 "schedule_e": [{ "property": "R", "rents": "1000", "mortgage_interest": "9000" }] }"#,
        )
        .unwrap();
        assert!(loss.figures.validate("x").is_ok());
    }

    /// Every `DepreciableAsset` field is either a fact or a figure — the
    /// rollover carries each by that list. The exhaustive destructure fails
    /// to compile when a field is added, until the lists place it.
    #[test]
    fn the_asset_fields_are_facts_or_figures() {
        let DepreciableAsset {
            label: _,
            basis: _,
            land: _,
            placed_in_service: _,
            recovery: _,
        } = DepreciableAsset::default();
        let mut all: Vec<&str> = DepreciableAsset::FACT_FIELDS
            .iter()
            .chain(DepreciableAsset::FIGURE_FIELDS.iter())
            .copied()
            .collect();
        all.sort_unstable();
        assert_eq!(
            all,
            ["basis", "label", "land", "placed_in_service", "recovery"]
        );
    }

    #[test]
    fn depreciable_assets_parse_and_validate() {
        let with = |asset: &str| {
            parse(&format!(
                r#"{{ "schema": "estimate-scenario/v1", "filing_status": "mfj",
                     "schedule_e": [{{ "property": "R", "assets": [{asset}] }}] }}"#
            ))
        };
        let ok = with(
            r#"{ "label": "building", "basis": "250000", "land": "50000",
                 "placed_in_service": "2019-06", "recovery": "residential_27_5" }"#,
        )
        .unwrap();
        ok.figures.validate("x").unwrap();
        let a = &ok.figures.schedule_e[0].assets[0];
        assert_eq!(a.depreciable_basis(), Amount::from_dollars(200_000));
        assert_eq!(a.placed_in_service_month(), Some((2019, 6)));
        assert_eq!(a.recovery, RecoveryClass::Residential27_5);
        // A full date is accepted; only the month counts.
        let dated = with(r#"{ "basis": "1", "placed_in_service": "2019-06-17" }"#).unwrap();
        assert_eq!(
            dated.figures.schedule_e[0].assets[0].placed_in_service_month(),
            Some((2019, 6))
        );
        for (asset, needle) in [
            (
                r#"{ "basis": "1", "placed_in_service": "June 2019" }"#,
                "not a month",
            ),
            (r#"{ "basis": "1" }"#, "not a month"),
            (
                r#"{ "basis": "100", "land": "200", "placed_in_service": "2019-06" }"#,
                "exceeds its basis",
            ),
            (
                r#"{ "basis": "-1", "placed_in_service": "2019-06" }"#,
                "cannot be negative",
            ),
        ] {
            let err = with(asset)
                .unwrap()
                .figures
                .validate("x")
                .unwrap_err()
                .to_string();
            assert!(err.contains("schedule_e[0].assets[0]"), "{err}");
            assert!(err.contains(needle), "{err}");
        }
        // An unknown class or key is a parse error, not a silent default.
        assert!(
            with(r#"{ "basis": "1", "placed_in_service": "2019-06", "recovery": "39" }"#).is_err()
        );
        assert!(with(r#"{ "basis": "1", "placed_in_service": "2019-06", "bais": "1" }"#).is_err());
    }

    #[test]
    fn a_negative_prior_year_agi_is_allowed_but_a_negative_total_tax_is_not() {
        let loss_year = parse(
            r#"{ "schema": "estimate-scenario/v1", "filing_status": "single",
                 "prior_year": { "total_tax": "0", "agi": "-7500" } }"#,
        )
        .unwrap();
        assert!(loss_year.figures.validate("x").is_ok());
        assert_eq!(
            loss_year.figures.prior_year.as_ref().unwrap().agi,
            Amount::from_dollars(-7500)
        );
        let bad = parse(
            r#"{ "schema": "estimate-scenario/v1", "filing_status": "single",
                 "prior_year": { "total_tax": "-1", "agi": "1000" } }"#,
        )
        .unwrap();
        let err = bad
            .figures
            .validate("x")
            .expect_err("a negative total tax must be rejected");
        assert!(
            err.to_string()
                .contains("prior_year.total_tax cannot be negative"),
            "{err}"
        );
    }

    #[test]
    fn parses_strings_and_numbers_and_defaults_the_rest() {
        let s = parse(SAMPLE).unwrap();
        assert_eq!(s.filing_status, FilingStatus::Mfj);
        assert_eq!(s.figures.wages, Amount::from_dollars(100_000));
        assert_eq!(
            s.figures.federal_withholding_ytd,
            Amount::from_dollars(5_000)
        );
        assert_eq!(
            s.figures.ordinary_dividends,
            Amount::parse("1000.50").unwrap()
        );
        assert_eq!(s.figures.short_term_gains, Amount::ZERO);
        assert_eq!(s.figures.dependents_ctc, 0);
        assert!(s.figures.prior_year.is_none());
        assert_eq!(
            s.figures.estimated_payments_total(),
            Amount::from_dollars(250)
        );
    }

    #[test]
    fn an_engine_run_ref_reads_back_its_year_and_basis() {
        let held = SourceRef::engine_run(2026, true, "passive.suspended_carryforward");
        let as_written = SourceRef::engine_run(2026, false, "passive.suspended_carryforward");
        assert!(held.is_engine_run(2026, true));
        assert!(!held.is_engine_run(2026, false));
        assert!(as_written.is_engine_run(2026, false));
        assert!(!as_written.is_engine_run(2026, true));
        assert!(!as_written.is_engine_run(2025, false));
        let by_hand = SourceRef {
            kind: SourceKind::Owner,
            reference: as_written.reference.clone(),
        };
        assert!(!by_hand.is_engine_run(2026, false));
    }

    #[test]
    fn a_typo_is_an_error_not_a_silent_zero() {
        let raw = SAMPLE.replace("\"wages\"", "\"wage\"");
        let err = parse(&raw).unwrap_err().to_string();
        assert!(err.contains("wage"), "{err}");
    }

    #[test]
    fn the_legacy_capital_loss_carryforward_key_aliases_to_short_term() {
        // A pre-split scenario used `capital_loss_carryforward` (always short-term);
        // the alias keeps it loading with identical results.
        let legacy = parse(
            r#"{ "schema": "estimate-scenario/v1", "filing_status": "mfj",
                 "capital_loss_carryforward": "15000" }"#,
        )
        .unwrap();
        assert_eq!(
            legacy.figures.short_term_loss_carryforward,
            Amount::from_dollars(15_000)
        );
        // The canonical key parses to the same field.
        let canonical = parse(
            r#"{ "schema": "estimate-scenario/v1", "filing_status": "mfj",
                 "short_term_loss_carryforward": "15000" }"#,
        )
        .unwrap();
        assert_eq!(
            canonical.figures.short_term_loss_carryforward,
            legacy.figures.short_term_loss_carryforward
        );
        // Supplying BOTH the legacy and canonical keys is a duplicate-field error,
        // not a silent last-wins.
        assert!(parse(
            r#"{ "schema": "estimate-scenario/v1", "filing_status": "mfj",
                 "capital_loss_carryforward": "1", "short_term_loss_carryforward": "2" }"#,
        )
        .is_err());
    }

    #[test]
    fn validation_catches_the_dangerous_shapes() {
        let s = parse(SAMPLE).unwrap();
        assert!(s.validate(2026, "x").is_ok());

        let mut wrong_year = s.clone();
        wrong_year.tax_year = Some(2025);
        let err = wrong_year.validate(2026, "x").unwrap_err();
        assert_eq!(err.exit_code(), 2);
        assert!(err.to_string().contains("2025"));

        let mut qdiv = s.clone();
        qdiv.figures.qualified_dividends = Amount::from_dollars(9_999);
        assert!(qdiv
            .validate(2026, "x")
            .unwrap_err()
            .to_string()
            .contains("box 1b"));

        let mut negative = s.clone();
        negative.figures.wages = Amount::from_dollars(-1);
        assert!(negative
            .validate(2026, "x")
            .unwrap_err()
            .to_string()
            .contains("wages"));

        // The suspended-PAL carryforward is a magnitude (positive) — a negative
        // would flip a banked loss into phantom income.
        let mut negative_pal = s.clone();
        negative_pal.figures.passive_loss_carryforward = Amount::from_dollars(-1);
        assert!(negative_pal
            .validate(2026, "x")
            .unwrap_err()
            .to_string()
            .contains("passive_loss_carryforward"));

        // A contribution without its participation flag is a usage error, not a
        // silent drop — naming the field so the fix is an obvious edit.
        let mut orphan_401k = s.clone();
        orphan_401k.figures.retirement_401k_contributed = Amount::from_dollars(10_000);
        orphan_401k.figures.has_401k = false;
        assert!(orphan_401k
            .validate(2026, "x")
            .unwrap_err()
            .to_string()
            .contains("has_401k"));
        let mut orphan_hsa = s.clone();
        orphan_hsa.figures.hsa_contributed = Amount::from_dollars(2_000);
        orphan_hsa.figures.hsa_coverage = HsaCoverage::None;
        assert!(orphan_hsa
            .validate(2026, "x")
            .unwrap_err()
            .to_string()
            .contains("hsa_coverage"));

        // The unlinked family: magnitudes non-negative, and the additional
        // box-1b-subset rule holds on the hand-entered side too.
        let mut neg_unlinked = s.clone();
        neg_unlinked.figures.unlinked_wages = Amount::from_dollars(-1);
        assert!(neg_unlinked
            .validate(2026, "x")
            .unwrap_err()
            .to_string()
            .contains("unlinked_wages"));
        let mut unlinked_qdiv = s.clone();
        unlinked_qdiv.figures.unlinked_ordinary_dividends = Amount::from_dollars(100);
        unlinked_qdiv.figures.unlinked_qualified_dividends = Amount::from_dollars(200);
        assert!(unlinked_qdiv
            .validate(2026, "x")
            .unwrap_err()
            .to_string()
            .contains("unlinked_qualified_dividends"));
        // The MA wage guard sees the FULL household: base + unlinked wages.
        let mut ma_vs_unlinked = s.clone();
        ma_vs_unlinked.figures.wages = Amount::from_dollars(10_000);
        ma_vs_unlinked.figures.unlinked_wages = Amount::from_dollars(90_000);
        ma_vs_unlinked.ma = Some(MaPartYear {
            resident_days: 82,
            wages: Amount::from_dollars(50_000),
            interest_dividends: Amount::ZERO,
            short_term_gains: Amount::ZERO,
            long_term_gains: Amount::ZERO,
            short_term_loss_carryforward: Amount::ZERO,
            long_term_loss_carryforward: Amount::ZERO,
            schedule_e_net: Amount::ZERO,
            withholding: Amount::ZERO,
            withholding_1099: Amount::ZERO,
            dependents: 0,
            ira_distributions: Amount::ZERO,
        });
        assert!(ma_vs_unlinked.validate(2026, "x").is_ok());
        // A net capital loss is a signed class figure; a carryforward is
        // entered positive.
        let mut ma_loss = ma_vs_unlinked.clone();
        if let Some(ma) = ma_loss.ma.as_mut() {
            ma.long_term_gains = Amount::from_dollars(-3_000);
            ma.short_term_gains = Amount::from_dollars(-500);
        }
        assert!(ma_loss.validate(2026, "x").is_ok());
        if let Some(ma) = ma_loss.ma.as_mut() {
            ma.long_term_loss_carryforward = Amount::from_dollars(-1);
        }
        assert!(ma_loss
            .validate(2026, "x")
            .unwrap_err()
            .to_string()
            .contains("ma.long_term_loss_carryforward"));

        // A structured sale: its magnitudes are non-negative, and it requires the
        // disposition flag — the § 469(g) release and the sale travel together.
        let sale = RentalSale {
            sale_price: Amount::from_dollars(400_000),
            adjusted_basis: Some(Amount::from_dollars(300_000)),
            accumulated_depreciation: Amount::from_dollars(60_000),
            ..RentalSale::default()
        };
        let mut negative_sale = s.clone();
        negative_sale.figures.rental_disposed = true;
        negative_sale.figures.rental_sale = Some(RentalSale {
            sale_price: Amount::from_dollars(-1),
            ..sale.clone()
        });
        assert!(negative_sale
            .validate(2026, "x")
            .unwrap_err()
            .to_string()
            .contains("rental_sale.sale_price"));
        let mut sale_without_disposed = s.clone();
        sale_without_disposed.figures.rental_disposed = false;
        sale_without_disposed.figures.rental_sale = Some(sale.clone());
        assert!(sale_without_disposed
            .validate(2026, "x")
            .unwrap_err()
            .to_string()
            .contains("rental_disposed"));
        // The basis must be spelled exactly once: neither spelling is an
        // error, both is an error (they are one figure two ways).
        let with_sale = |sale: RentalSale| {
            let mut sc = s.clone();
            sc.figures.rental_disposed = true;
            sc.figures.rental_sale = Some(sale);
            sc
        };
        let no_basis = with_sale(RentalSale {
            adjusted_basis: None,
            ..sale.clone()
        });
        assert!(no_basis
            .validate(2026, "x")
            .unwrap_err()
            .to_string()
            .contains("needs a basis"));
        let both_bases = with_sale(RentalSale {
            cost_basis: Some(Amount::from_dollars(360_000)),
            ..sale.clone()
        });
        assert!(both_bases
            .validate(2026, "x")
            .unwrap_err()
            .to_string()
            .contains("BOTH cost_basis and adjusted_basis"));
        // The legacy adjusted basis reads as cost − depreciation: 300k + 60k.
        assert_eq!(
            sale.cost_basis_effective(),
            Some(Amount::from_dollars(360_000))
        );
        // Selling costs cannot exceed the price; the close date must be ISO.
        let costs_over_price = with_sale(RentalSale {
            selling_costs: Amount::from_dollars(400_001),
            ..sale.clone()
        });
        assert!(costs_over_price
            .validate(2026, "x")
            .unwrap_err()
            .to_string()
            .contains("selling_costs"));
        let bad_close = with_sale(RentalSale {
            close_date: Some("Oct 3 2026".into()),
            ..sale.clone()
        });
        assert!(bad_close
            .validate(2026, "x")
            .unwrap_err()
            .to_string()
            .contains("close_date"));
        assert!(with_sale(RentalSale {
            close_date: Some("2026-10-03".into()),
            ..sale
        })
        .validate(2026, "x")
        .is_ok());

        // The savings block: magnitudes non-negative, the idle slice within the
        // total, the APY a fraction in [0, 1], and a sane months target.
        let savings = |json: &str| -> Savings { serde_json::from_str(json).unwrap() };
        let with_savings = |sv: Savings| {
            let mut sc = s.clone();
            sc.savings = Some(sv);
            sc
        };
        let err = |sc: &Scenario| sc.validate(2026, "x").unwrap_err().to_string();
        assert!(err(&with_savings(savings(r#"{ "cash_on_hand": "-1" }"#)))
            .contains("savings.cash_on_hand"));
        assert!(err(&with_savings(savings(
            r#"{ "cash_on_hand": "1000", "idle_cash": "2000" }"#
        )))
        .contains("exceeds savings.cash_on_hand"));
        assert!(
            err(&with_savings(savings(r#"{ "hysa_apy": "4.0" }"#))).contains("decimal fraction"),
            "a percent-shaped APY (4.0 = 400%) must be rejected"
        );
        assert!(err(&with_savings(savings(
            r#"{ "emergency_months_target": 0 }"#
        )))
        .contains("emergency_months_target"));
        // The April earmark is a magnitude; it is a DESIGNATION (canonically an
        // invested account), so exceeding cash_on_hand is legitimate.
        assert!(err(&with_savings(savings(r#"{ "tax_earmarked": "-1" }"#)))
            .contains("savings.tax_earmarked"));
        assert!(with_savings(savings(
            r#"{ "cash_on_hand": "10000", "tax_earmarked": "101000" }"#
        ))
        .validate(2026, "x")
        .is_ok());
        // Account designations: a known role, both keys, each account once.
        let roles = savings(
            r#"{ "accounts": [
                { "provider": "wfr", "account": "JOINT_CASH", "role": "tax_reserve" },
                { "provider": "wfr", "account": "TEST-6", "role": "goal", "label": "dummy" }
            ] }"#,
        );
        assert_eq!(roles.accounts[0].role, AccountRole::TaxReserve);
        assert!(with_savings(roles).validate(2026, "x").is_ok());
        assert!(serde_json::from_str::<Savings>(
            r#"{ "accounts": [{ "provider": "wfr", "account": "X", "role": "spare" }] }"#
        )
        .is_err());
        assert!(err(&with_savings(savings(
            r#"{ "accounts": [{ "provider": "wfr", "account": " ", "role": "goal" }] }"#
        )))
        .contains("savings.accounts[0]"));
        assert!(err(&with_savings(savings(
            r#"{ "accounts": [
                { "provider": "wfr", "account": "X", "role": "goal" },
                { "provider": "wfr", "account": "X", "role": "emergency" }
            ] }"#
        )))
        .contains("a second time"));
        // The overflow flag belongs to the tax reserve, all of it or none.
        assert!(err(&with_savings(savings(
            r#"{ "accounts": [
                { "provider": "wfr", "account": "X", "role": "goal", "overflow_to_emergency": true }
            ] }"#
        )))
        .contains("tax_reserve"));
        assert!(err(&with_savings(savings(
            r#"{ "accounts": [
                { "provider": "wfr", "account": "X", "role": "tax_reserve", "overflow_to_emergency": true },
                { "provider": "wfr", "account": "Y", "role": "tax_reserve" }
            ] }"#
        )))
        .contains("must agree"));
        // A malformed APY fails at PARSE time (typed Rate), before validate.
        assert!(
            serde_json::from_str::<Savings>(r#"{ "hysa_apy": "four percent" }"#).is_err(),
            "a non-numeric APY must not deserialize"
        );

        let mut bad_date = s.clone();
        bad_date.figures.estimated_payments[0].date = "04/15/2026".into();
        assert!(bad_date
            .validate(2026, "x")
            .unwrap_err()
            .to_string()
            .contains("ISO date"));

        let mut bad_schema = s.clone();
        bad_schema.schema = "estimate-scenario/v2".into();
        assert!(bad_schema
            .validate(2026, "x")
            .unwrap_err()
            .to_string()
            .contains("expected"));
    }

    #[test]
    fn a_withholding_plan_parses_projects_and_supersedes_the_lump() {
        let s = parse(
            r#"{ "schema": "estimate-scenario/v1", "filing_status": "mfj",
                 "planned_additional_withholding": "5000",
                 "withholding_plan": { "remaining_checks": 8,
                                       "per_check_regular": "1250.25",
                                       "per_check_extra": "2000" } }"#,
        )
        .unwrap();
        let plan = s.figures.withholding_plan.as_ref().unwrap();
        assert_eq!(plan.remaining_regular(), Amount::parse("10002.00").unwrap());
        assert_eq!(plan.remaining_extra(), Amount::from_dollars(16_000));
        assert_eq!(plan.remaining_total(), Amount::parse("26002.00").unwrap());
        // The plan supersedes the lump in the projected future withholding —
        // two statements of the same future are never added.
        assert_eq!(
            s.figures.planned_future_withholding(),
            Amount::parse("26002.00").unwrap()
        );
        assert_eq!(
            s.figures.withholding_total(),
            Amount::parse("26002.00").unwrap()
        );
        assert!(s.figures.validate("x").is_ok());

        // Without a plan the lump is the future, unchanged.
        let lump = parse(
            r#"{ "schema": "estimate-scenario/v1", "filing_status": "mfj",
                 "planned_additional_withholding": "5000" }"#,
        )
        .unwrap();
        assert_eq!(
            lump.figures.planned_future_withholding(),
            Amount::from_dollars(5_000)
        );

        // A typo'd plan key is rejected (deny_unknown_fields), like the rest of
        // the strict scenario.
        assert!(parse(
            r#"{ "schema": "estimate-scenario/v1", "filing_status": "mfj",
                 "withholding_plan": { "remaining_cheques": 8 } }"#,
        )
        .is_err());
    }

    #[test]
    fn a_withholding_plan_with_bad_figures_is_a_usage_error_naming_the_field() {
        // Negative per-check figures would subtract withholding.
        let neg = parse(
            r#"{ "schema": "estimate-scenario/v1", "filing_status": "mfj",
                 "withholding_plan": { "remaining_checks": 8, "per_check_extra": "-1" } }"#,
        )
        .unwrap();
        let err = neg.figures.validate("x").unwrap_err();
        assert_eq!(err.exit_code(), 2);
        assert!(err.to_string().contains("per_check_extra"), "{err}");
        // An insane check count (even weekly payroll is ~52/yr) is rejected.
        let many = parse(
            r#"{ "schema": "estimate-scenario/v1", "filing_status": "mfj",
                 "withholding_plan": { "remaining_checks": 61 } }"#,
        )
        .unwrap();
        assert!(many
            .figures
            .validate("x")
            .unwrap_err()
            .to_string()
            .contains("remaining_checks"));
        // Zero checks is legitimate (no more paydays) and projects nothing.
        let done = parse(
            r#"{ "schema": "estimate-scenario/v1", "filing_status": "mfj",
                 "withholding_plan": { "remaining_checks": 0, "per_check_extra": "2000" } }"#,
        )
        .unwrap();
        assert!(done.figures.validate("x").is_ok());
        assert_eq!(done.figures.planned_future_withholding(), Amount::ZERO);
    }

    #[test]
    fn filing_split_folds_each_sides_future_withholding_into_the_combined_lump() {
        // Spouse A plans structurally (superseding A's own stale lump); spouse B
        // keeps a plain lump. The combined joint figures PROJECT each side and
        // sum — check counts cannot sum, so the combined set carries no
        // structured plan, while each separate return keeps its own.
        let split = split_of(
            r#"{
              "schema": "estimate-scenario/v1",
              "filing_status": "mfj",
              "filing_split": {
                "spouse_a": {
                  "wages": "50000",
                  "planned_additional_withholding": "999",
                  "withholding_plan": { "remaining_checks": 4,
                                        "per_check_regular": "100",
                                        "per_check_extra": "50" }
                },
                "spouse_b": { "wages": "50000", "planned_additional_withholding": "300" }
              }
            }"#,
        );
        let [(mfj_f, _), (a_f, _), (b_f, _)] = split.returns().unwrap();
        assert!(mfj_f.withholding_plan.is_none());
        // A projects 4 × (100 + 50) = 600 (its 999 lump superseded); B keeps 300.
        assert_eq!(
            mfj_f.planned_additional_withholding,
            Amount::from_dollars(900)
        );
        assert!(a_f.withholding_plan.is_some());
        assert_eq!(
            b_f.planned_additional_withholding,
            Amount::from_dollars(300)
        );
    }

    #[test]
    fn estimated_payments_are_credited_by_date() {
        let s = parse(SAMPLE).unwrap();
        assert_eq!(s.figures.estimated_paid_by("2026-04-14"), Amount::ZERO);
        assert_eq!(
            s.figures.estimated_paid_by("2026-04-15"),
            Amount::from_dollars(250)
        );
        assert_eq!(
            s.figures.estimated_paid_by("2027-01-15"),
            Amount::from_dollars(250)
        );
    }

    #[test]
    fn scenario_path_is_year_scoped_under_estimates() {
        assert_eq!(scenario_rel(2026), "estimates/2026-scenario.json");
        assert_eq!(scenario_year_of("2026-scenario.json"), Some(2026));
        for not_one in [
            "2026-scenario.json.bak",
            "old/2026-scenario.json",
            "0026-scenario.json",
            "+2026-scenario.json",
            "notes.md",
        ] {
            assert_eq!(scenario_year_of(not_one), None, "{not_one}");
        }
    }

    fn split_of(raw: &str) -> FilingSplit {
        serde_json::from_str::<Scenario>(raw)
            .unwrap()
            .filing_split
            .unwrap()
    }

    #[test]
    fn filing_split_validates_each_side() {
        // A negative figure on a spouse is a usage error naming the side — the
        // split path runs the SAME validate() a top-level load does, so it is
        // never silently accepted as a zero.
        let split = split_of(
            r#"{
              "schema": "estimate-scenario/v1",
              "filing_status": "mfj",
              "filing_split": {
                "spouse_a": { "wages": "-1" },
                "spouse_b": { "wages": "50000" }
              }
            }"#,
        );
        let err = split.returns().unwrap_err();
        assert_eq!(err.exit_code(), 2);
        let msg = err.to_string();
        assert!(msg.contains("wages"), "{msg}");
        assert!(msg.contains("spouse_a"), "{msg}");
    }

    #[test]
    fn filing_split_carries_one_rental_sale_and_rejects_two() {
        // One spouse's structured sale flows into the combined MFJ figures…
        let one = split_of(
            r#"{
              "schema": "estimate-scenario/v1",
              "filing_status": "mfj",
              "filing_split": {
                "spouse_a": {
                  "wages": "50000", "rental_disposed": true,
                  "rental_sale": { "sale_price": "400000", "adjusted_basis": "300000" }
                },
                "spouse_b": { "wages": "50000" }
              }
            }"#,
        );
        let [(mfj_f, _), _, _] = one.returns().unwrap();
        assert_eq!(
            mfj_f.rental_sale.as_ref().unwrap().sale_price,
            Amount::from_dollars(400_000)
        );
        // …but the SAME sale entered on both sides is one event twice — a usage
        // error naming the fix, never a silent single-side pick.
        let both = split_of(
            r#"{
              "schema": "estimate-scenario/v1",
              "filing_status": "mfj",
              "filing_split": {
                "spouse_a": {
                  "wages": "50000", "rental_disposed": true,
                  "rental_sale": { "sale_price": "400000", "adjusted_basis": "300000" }
                },
                "spouse_b": {
                  "wages": "50000", "rental_disposed": true,
                  "rental_sale": { "sale_price": "400000", "adjusted_basis": "300000" }
                }
              }
            }"#,
        );
        let err = both.returns().unwrap_err();
        assert_eq!(err.exit_code(), 2);
        assert!(err.to_string().contains("exactly one spouse"));
        // …and the SAME guard fires at scenario load, so the plain `tax estimate`
        // path (split-only file → effective_figures → combined()) can never reach
        // the merge with both sides set either.
        let loaded = parse(
            r#"{
              "schema": "estimate-scenario/v1",
              "filing_status": "mfj",
              "filing_split": {
                "spouse_a": {
                  "wages": "50000", "rental_disposed": true,
                  "rental_sale": { "sale_price": "400000", "adjusted_basis": "300000" }
                },
                "spouse_b": {
                  "wages": "50000", "rental_disposed": true,
                  "rental_sale": { "sale_price": "400000", "adjusted_basis": "300000" }
                }
              }
            }"#,
        )
        .unwrap();
        let err = loaded.validate(2026, "x").unwrap_err();
        assert_eq!(err.exit_code(), 2);
        assert!(err.to_string().contains("exactly one spouse"));
    }

    #[test]
    fn filing_split_canonicalizes_each_sides_dates() {
        // A ragged (non-zero-padded) payment date inside a spouse allocation is
        // re-padded, so the engine's string date comparisons order it by the
        // calendar instead of dropping it after September.
        let split = split_of(
            r#"{
              "schema": "estimate-scenario/v1",
              "filing_status": "mfj",
              "filing_split": {
                "spouse_a": {
                  "wages": "50000",
                  "estimated_payments": [{ "date": "2026-4-15", "amount": "100" }]
                },
                "spouse_b": { "wages": "50000" }
              }
            }"#,
        );
        let [(mfj_f, _), (a_f, _), _] = split.returns().unwrap();
        assert_eq!(a_f.estimated_payments[0].date, "2026-04-15");
        // The combined MFJ figures inherit (and canonicalize) the same date.
        assert_eq!(mfj_f.estimated_payments[0].date, "2026-04-15");
    }

    /// Every per-spouse figure key, as one JSON object.
    const ALL_FIGURES: &str = r#"{
      "wages": "1",
      "federal_withholding_ytd": "2",
      "planned_additional_withholding": "3",
      "additional_medicare_withheld": "4",
      "short_term_gains": "5",
      "long_term_gains": "6",
      "ordinary_dividends": "7",
      "qualified_dividends": "7",
      "interest": "8",
      "schedule_e_net": "9",
      "capital_loss_carryforward": "10",
      "student_loan_interest_paid": "11",
      "itemized": { "medical_paid": "12", "salt_paid": "13", "mortgage_interest": "14", "charitable": "15" },
      "credits": { "dependent_care_paid": "19", "education_expenses_paid": "20" },
      "dependents_ctc": 1,
      "prior_year": { "total_tax": "16", "agi": "17" },
      "estimated_payments": [{ "date": "2026-04-15", "amount": "18" }]
    }"#;

    #[test]
    fn household_figures_parse_standalone_and_flattened_identically() {
        // `HouseholdFigures` is the single owner of the figure vocabulary: a
        // `filing_split` spouse IS one, and a `Scenario` embeds one via
        // `#[serde(flatten)]`. This test verifies the two entry points read the
        // *same* keys the *same* way — a figure standalone equals the same figure
        // flattened at a scenario's top level. (It does NOT claim to catch a
        // field added to one struct but not the other: with a single owner there
        // is only one struct, so that drift can no longer happen — the compiler,
        // via the exhaustive `HouseholdFigures { .. }` sum in `combined`, is what
        // now forces a new figure to be handled.)
        let standalone: HouseholdFigures = serde_json::from_str(ALL_FIGURES).unwrap();
        assert_eq!(standalone.wages, Amount::from_dollars(1));
        assert_eq!(
            standalone.student_loan_interest_paid,
            Amount::from_dollars(11)
        );

        let mut obj: serde_json::Value = serde_json::from_str(ALL_FIGURES).unwrap();
        obj["schema"] = "estimate-scenario/v1".into();
        obj["filing_status"] = "mfs".into();
        let scenario: Scenario = serde_json::from_value(obj).unwrap();
        // The flattened figures on the scenario equal the standalone parse.
        assert_eq!(scenario.figures.wages, standalone.wages);
        assert_eq!(
            scenario.figures.student_loan_interest_paid,
            standalone.student_loan_interest_paid
        );
        assert_eq!(scenario.figures.estimated_payments.len(), 1);
        assert_eq!(
            standalone.credits.education_expenses_paid,
            Amount::from_dollars(20)
        );
    }

    #[test]
    fn credit_expenses_sum_across_a_split_and_refuse_a_negative() {
        let split = split_of(
            r#"{
              "schema": "estimate-scenario/v1",
              "filing_status": "mfj",
              "filing_split": {
                "spouse_a": { "credits": { "dependent_care_paid": "1200" } },
                "spouse_b": { "credits": { "dependent_care_paid": "300",
                                           "education_expenses_paid": "4000" } }
              }
            }"#,
        );
        let [(mfj, _), _, _] = split.returns().unwrap();
        assert_eq!(mfj.credits.dependent_care_paid, Amount::from_dollars(1500));
        assert_eq!(
            mfj.credits.education_expenses_paid,
            Amount::from_dollars(4000)
        );
        let negative: HouseholdFigures =
            serde_json::from_str(r#"{ "credits": { "dependent_care_paid": "-1" } }"#).unwrap();
        let err = negative.validate("test").unwrap_err().to_string();
        assert!(err.contains("credits.dependent_care_paid"), "{err}");
    }

    #[test]
    fn a_flattened_figure_typo_is_still_rejected() {
        // The safety property the flatten must not quietly drop: a typo'd figure
        // key at the scenario top level is an error, not a silent default. (serde
        // is documented as not always composing `deny_unknown_fields` with
        // `flatten`; this pins the behavior we rely on for this serde version.)
        let mut obj: serde_json::Value = serde_json::from_str(ALL_FIGURES).unwrap();
        obj["schema"] = "estimate-scenario/v1".into();
        obj["filing_status"] = "mfs".into();
        obj["wagez"] = "999".into(); // typo of `wages`
        let err = serde_json::from_value::<Scenario>(obj)
            .unwrap_err()
            .to_string();
        assert!(
            err.contains("wagez") || err.contains("unknown field"),
            "{err}"
        );
    }
}
