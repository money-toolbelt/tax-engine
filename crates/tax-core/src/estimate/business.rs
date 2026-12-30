//! The **business ledger** — the scenario's input for a sole proprietor's
//! trade or business (Schedule C), one entry per business.
//!
//! A business is its facts (who owns it, the legal form it is held in, the
//! date it began) plus its income and a ledger of dated costs. Each cost
//! names a category (which Schedule C line it lands on), the share of it
//! used for the business, and — for equipment — when the item was placed in
//! service. The engine decides each cost's treatment from those facts
//! (`estimate::schedule_c`): a current-year expense, a start-up cost under
//! § 195, or a capital cost. The ledger is the business's history, not one
//! year's slice: a start-up cost from before the business began stays in it
//! for as long as it is being amortized, and a cost dated in another year is
//! shown but not deducted this year.
//!
//! Both entity forms here file Schedule C: a sole proprietorship, and a
//! single-member LLC that has not elected to be taxed as a corporation (a
//! disregarded entity, Treas. Reg. § 301.7701-3(b)(1)(ii)). The form is
//! recorded because it changes the guidance (an LLC's formation costs), not
//! the arithmetic.
//!
//! Pure data and validation: no clock, no I/O.

use crate::dates;
use crate::error::CliError;
use serde::{Deserialize, Serialize};

use super::amount::{Amount, Rate};

/// One sole-proprietor business: a Schedule C.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Business {
    /// A stable id for the business (`studio`): a lowercase letter, then
    /// lowercase letters, digits, `-` and `_`; unique in its list. The estimate's `business[].id` is
    /// this, so a surface can key what it stores on it; absent, the
    /// business's position in the list is the id, and it changes when the
    /// list does.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub id: Option<String>,
    /// A human label for the business. Not used in the math.
    #[serde(default)]
    pub name: String,
    /// A specified service trade or business (§ 199A(d)(2)): health, law,
    /// accounting, consulting, financial services, performing arts,
    /// athletics, or one whose principal asset is its owner's skill or
    /// reputation. Its § 199A income phases out above the threshold.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub sstb: bool,
    /// The legal form it is held in. Both forms file Schedule C.
    #[serde(default)]
    pub entity: EntityForm,
    /// Whose business it is. On a joint return each spouse files a separate
    /// Schedule C (and Schedule SE) for their own business. Inside a
    /// `filing_split` spouse block, `taxpayer` is that spouse.
    #[serde(default)]
    pub owner: BusinessOwner,
    /// The date the active trade or business began (`YYYY-MM-DD`): the day it
    /// started operating, offering its product or service — not the day it
    /// was formed or the first dollar was spent. Costs before it are start-up
    /// costs (§ 195); its month starts the 180-month amortization. Absent
    /// means it has not begun.
    #[serde(default)]
    pub began: Option<String>,
    /// Schedule C line 1: gross receipts or sales for the year.
    #[serde(default)]
    pub gross_receipts: Amount,
    /// Schedule C line 2: returns and allowances.
    #[serde(default)]
    pub returns_allowances: Amount,
    /// Schedule C line 6: other business income (a refund of a deducted
    /// expense, a fuel tax credit).
    #[serde(default)]
    pub other_income: Amount,
    /// The ledger of costs, each dated and categorized.
    #[serde(default)]
    pub costs: Vec<BusinessCost>,
    /// The tax years the de minimis safe harbor was elected for (Treas. Reg.
    /// § 1.263(a)-1(f)): equipment costing $2,500 or less per item or
    /// invoice, paid in such a year, is deducted that year instead of
    /// depreciated. The election is annual, made by a statement attached to
    /// the timely filed return, and covers every qualifying cost of the
    /// year.
    #[serde(default)]
    pub de_minimis_years: Vec<u16>,
    /// The date the business adopted its accounting procedure of expensing
    /// property under the $2,500 threshold (`YYYY-MM-DD`). The safe harbor
    /// needs the procedure in place at the beginning of the year (Treas. Reg.
    /// § 1.263(a)-1(f)(1)(ii)(B)); it need not be written.
    #[serde(default)]
    pub accounting_policy_since: Option<String>,
}

/// The legal form a Schedule C business is held in.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EntityForm {
    #[default]
    SoleProprietor,
    /// A single-member LLC disregarded as separate from its owner.
    SingleMemberLlc,
}

impl EntityForm {
    pub fn as_str(self) -> &'static str {
        match self {
            EntityForm::SoleProprietor => "sole_proprietor",
            EntityForm::SingleMemberLlc => "single_member_llc",
        }
    }
}

/// Whose business: the filer, or their spouse on a joint return.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum BusinessOwner {
    #[default]
    Taxpayer,
    Spouse,
}

impl BusinessOwner {
    pub fn as_str(self) -> &'static str {
        match self {
            BusinessOwner::Taxpayer => "taxpayer",
            BusinessOwner::Spouse => "spouse",
        }
    }

    /// The same person seen from the other spouse's block — how a
    /// `filing_split` side's businesses land on the joint return.
    pub fn swapped(self) -> BusinessOwner {
        match self {
            BusinessOwner::Taxpayer => BusinessOwner::Spouse,
            BusinessOwner::Spouse => BusinessOwner::Taxpayer,
        }
    }
}

/// One cost in a business's ledger.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BusinessCost {
    /// The date it was paid or incurred (`YYYY-MM-DD`).
    pub date: String,
    /// What was paid, before the business-use share. A magnitude.
    pub amount: Amount,
    pub category: CostCategory,
    /// The share used for the business, as a percent from 0 to 100 (`"60"`,
    /// `"62.5"`). Absent means 100. Only this share is deductible.
    #[serde(default)]
    pub business_use: Option<String>,
    /// What it was. Not used in the math.
    #[serde(default)]
    pub description: String,
    /// Equipment only: the date the item was ready and available for its
    /// use in the business (`YYYY-MM-DD`). Depreciation starts from it, not
    /// from the order or the payment.
    #[serde(default)]
    pub placed_in_service: Option<String>,
    /// Equipment only: which item the cost belongs to. Rows sharing an
    /// `item` are one asset — the installments of one purchase, or the lines
    /// of one invoice — whose basis is their sum, whenever each was paid.
    /// Absent: the row is an item of its own.
    #[serde(default)]
    pub item: Option<String>,
    /// Equipment only: the MACRS class. Absent means `five_year`.
    #[serde(default)]
    pub recovery: Option<EquipmentClass>,
    /// Equipment only: listed property under § 280F(d)(4) — a passenger
    /// automobile, other transportation, or property of a type used for
    /// entertainment or recreation. (Computers are no longer listed.) At
    /// 50% business use or less it takes neither § 179 nor bonus
    /// depreciation and is depreciated straight line (ADS).
    #[serde(default)]
    pub listed: bool,
    /// Equipment only: elect to expense the item under § 179 in the year it
    /// is placed in service.
    #[serde(default)]
    pub section_179: bool,
    /// Equipment only: `false` records the § 168(k)(7) election out of bonus
    /// depreciation for the item's class in the year it was placed in
    /// service. Absent: bonus depreciation applies.
    #[serde(default)]
    pub bonus: Option<bool>,
    /// Equipment only: the date the item was acquired — a written binding
    /// contract, else when most of its cost was paid or incurred (Notice
    /// 2026-11 § 3.03). It sets the bonus rate. Absent: the item's earliest
    /// cost date.
    #[serde(default)]
    pub acquired: Option<String>,
}

/// The MACRS class of a piece of equipment (Rev. Proc. 87-56).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EquipmentClass {
    /// Computers, peripherals, office machinery, cars and light trucks
    /// (asset classes 00.12, 00.22, 00.241).
    #[default]
    FiveYear,
    /// Office furniture, fixtures and equipment (asset class 00.11).
    SevenYear,
}

impl EquipmentClass {
    pub fn as_str(self) -> &'static str {
        match self {
            EquipmentClass::FiveYear => "five_year",
            EquipmentClass::SevenYear => "seven_year",
        }
    }
}

/// Where a cost lands. Each expense category is a Schedule C Part II line;
/// `equipment` is a capital cost recovered through depreciation (line 13,
/// Form 4562); `organizational` is the cost of forming the entity.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CostCategory {
    Advertising,
    CarTruck,
    CommissionsFees,
    ContractLabor,
    EmployeeBenefits,
    Insurance,
    InterestMortgage,
    InterestOther,
    LegalProfessional,
    Office,
    PensionProfitSharing,
    RentVehiclesEquipment,
    RentProperty,
    Repairs,
    Supplies,
    TaxesLicenses,
    Travel,
    Meals,
    Utilities,
    Wages,
    #[default]
    Other,
    Equipment,
    Organizational,
}

impl CostCategory {
    pub fn as_str(self) -> &'static str {
        match self {
            CostCategory::Advertising => "advertising",
            CostCategory::CarTruck => "car_truck",
            CostCategory::CommissionsFees => "commissions_fees",
            CostCategory::ContractLabor => "contract_labor",
            CostCategory::EmployeeBenefits => "employee_benefits",
            CostCategory::Insurance => "insurance",
            CostCategory::InterestMortgage => "interest_mortgage",
            CostCategory::InterestOther => "interest_other",
            CostCategory::LegalProfessional => "legal_professional",
            CostCategory::Office => "office",
            CostCategory::PensionProfitSharing => "pension_profit_sharing",
            CostCategory::RentVehiclesEquipment => "rent_vehicles_equipment",
            CostCategory::RentProperty => "rent_property",
            CostCategory::Repairs => "repairs",
            CostCategory::Supplies => "supplies",
            CostCategory::TaxesLicenses => "taxes_licenses",
            CostCategory::Travel => "travel",
            CostCategory::Meals => "meals",
            CostCategory::Utilities => "utilities",
            CostCategory::Wages => "wages",
            CostCategory::Other => "other",
            CostCategory::Equipment => "equipment",
            CostCategory::Organizational => "organizational",
        }
    }

    /// The Schedule C (2025 form) Part II line an expense in this category
    /// is reported on. Equipment reaches line 13 through Form 4562; an
    /// organizational cost of a business already operating is an other
    /// expense (line 27a).
    pub fn line(self) -> &'static str {
        match self {
            CostCategory::Advertising => "8",
            CostCategory::CarTruck => "9",
            CostCategory::CommissionsFees => "10",
            CostCategory::ContractLabor => "11",
            CostCategory::Equipment => "13",
            CostCategory::EmployeeBenefits => "14",
            CostCategory::Insurance => "15",
            CostCategory::InterestMortgage => "16a",
            CostCategory::InterestOther => "16b",
            CostCategory::LegalProfessional => "17",
            CostCategory::Office => "18",
            CostCategory::PensionProfitSharing => "19",
            CostCategory::RentVehiclesEquipment => "20a",
            CostCategory::RentProperty => "20b",
            CostCategory::Repairs => "21",
            CostCategory::Supplies => "22",
            CostCategory::TaxesLicenses => "23",
            CostCategory::Travel => "24a",
            CostCategory::Meals => "24b",
            CostCategory::Utilities => "25",
            CostCategory::Wages => "26",
            CostCategory::Other | CostCategory::Organizational => "27a",
        }
    }
}

impl BusinessCost {
    /// The business-use share as a rate (1 = 100%). Call after
    /// [`Business::validate`], which refuses a share that does not parse or
    /// lies outside 0–100.
    pub fn business_share(&self) -> Rate {
        self.business_use
            .as_deref()
            .and_then(|raw| Rate::from_percent_str(raw).ok())
            .unwrap_or(Rate::from_millionths(1_000_000))
    }

    /// `amount × business_use`, half-up to the cent.
    pub fn business_amount(&self) -> Amount {
        self.business_share().apply(self.amount)
    }
}

/// `YYYY-MM-DD` → `(year, month, day)`.
pub fn parse_date(raw: &str) -> Option<(i64, u32, u32)> {
    dates::parse_iso(raw).ok()
}

impl Business {
    /// The day the business began, when recorded.
    pub fn began_date(&self) -> Option<(i64, u32, u32)> {
        self.began.as_deref().and_then(parse_date)
    }

    /// Refuse what the engine cannot read: a date that does not parse, a
    /// negative money figure, a business-use share outside 0–100, or a
    /// placed-in-service date on a cost that is not equipment. `at` names
    /// the entry (`businesses[0]`) for the message.
    pub fn validate(&self, at: &str) -> Result<(), String> {
        if let Some(began) = &self.began {
            if parse_date(began).is_none() {
                return Err(format!("{at}.began `{began}` is not a date (YYYY-MM-DD)"));
            }
        }
        for (field, value) in [
            ("gross_receipts", self.gross_receipts),
            ("returns_allowances", self.returns_allowances),
            ("other_income", self.other_income),
        ] {
            if value.is_negative() {
                return Err(format!("{at}.{field} cannot be negative (got {value})"));
            }
        }
        for (j, cost) in self.costs.iter().enumerate() {
            let at = format!("{at}.costs[{j}]");
            if parse_date(&cost.date).is_none() {
                return Err(format!(
                    "{at}.date `{}` is not a date (YYYY-MM-DD)",
                    cost.date
                ));
            }
            if cost.amount.is_negative() {
                return Err(format!(
                    "{at}.amount cannot be negative (got {}); a refund of a deducted \
                     cost is other income (`other_income`)",
                    cost.amount
                ));
            }
            if let Some(raw) = &cost.business_use {
                let share = Rate::from_percent_str(raw)
                    .map_err(|_| format!("{at}.business_use `{raw}` is not a percent"))?;
                if share.millionths() < 0 || share.millionths() > 1_000_000 {
                    return Err(format!(
                        "{at}.business_use `{raw}` is outside 0–100 percent"
                    ));
                }
            }
            if cost.category == CostCategory::Equipment {
                for (field, raw) in [
                    ("placed_in_service", &cost.placed_in_service),
                    ("acquired", &cost.acquired),
                ] {
                    if let Some(raw) = raw {
                        if parse_date(raw).is_none() {
                            return Err(format!("{at}.{field} `{raw}` is not a date (YYYY-MM-DD)"));
                        }
                    }
                }
            } else {
                let set = [
                    ("placed_in_service", cost.placed_in_service.is_some()),
                    ("item", cost.item.is_some()),
                    ("recovery", cost.recovery.is_some()),
                    ("listed", cost.listed),
                    ("section_179", cost.section_179),
                    ("bonus", cost.bonus.is_some()),
                    ("acquired", cost.acquired.is_some()),
                ];
                if let Some((field, _)) = set.iter().find(|(_, on)| *on) {
                    return Err(format!(
                        "{at}.{field} is set on a `{}` cost; it applies to equipment only",
                        cost.category.as_str()
                    ));
                }
            }
        }
        // The rows of one item describe one asset: its facts must agree.
        let mut items: Vec<(&str, &BusinessCost, usize)> = Vec::new();
        for (j, cost) in self.costs.iter().enumerate() {
            let Some(item) = cost.item.as_deref() else {
                continue;
            };
            if cost.category != CostCategory::Equipment {
                continue;
            }
            match items.iter().find(|(name, _, _)| *name == item) {
                None => items.push((item, cost, j)),
                Some((_, first, k)) => {
                    let differs = [
                        (
                            "placed_in_service",
                            first.placed_in_service != cost.placed_in_service,
                        ),
                        ("recovery", first.recovery != cost.recovery),
                        ("listed", first.listed != cost.listed),
                        ("section_179", first.section_179 != cost.section_179),
                        ("bonus", first.bonus != cost.bonus),
                        ("acquired", first.acquired != cost.acquired),
                        (
                            "business_use",
                            first.business_share() != cost.business_share(),
                        ),
                    ];
                    if let Some((field, _)) = differs.iter().find(|(_, d)| *d) {
                        return Err(format!(
                            "{at}.costs[{j}] and costs[{k}] are both item `{item}` but \
                             disagree on `{field}`: the rows of one item share its facts"
                        ));
                    }
                }
            }
        }
        if let Some(raw) = &self.accounting_policy_since {
            if parse_date(raw).is_none() {
                return Err(format!(
                    "{at}.accounting_policy_since `{raw}` is not a date (YYYY-MM-DD)"
                ));
            }
        }
        Ok(())
    }

    /// Rewrite every date into zero-padded ISO form, so the engine's string
    /// comparisons follow the calendar (`2026-4-1` would sort after
    /// `2026-10-01`).
    pub fn canonicalize_dates(&mut self) {
        let canon = |raw: &mut String| {
            if let Ok(civil) = dates::parse_iso(raw) {
                *raw = dates::fmt_iso(civil);
            }
        };
        if let Some(began) = self.began.as_mut() {
            canon(began);
        }
        for cost in &mut self.costs {
            canon(&mut cost.date);
            if let Some(p) = cost.placed_in_service.as_mut() {
                canon(p);
            }
        }
    }
}

/// Validate every business in a figure set; the error is a usage error
/// naming the entry.
pub fn validate_all(businesses: &[Business], label: &str) -> Result<(), CliError> {
    let usage = |msg: String| CliError::Usage(format!("`{label}`: {msg}"));
    let mut ids: Vec<&str> = Vec::new();
    for (i, b) in businesses.iter().enumerate() {
        b.validate(&format!("businesses[{i}]")).map_err(usage)?;
        if let Some(id) = &b.id {
            // A letter first: an all-digit id would read as another
            // business's position, the id of one without its own.
            let ok = id.starts_with(|c: char| c.is_ascii_lowercase())
                && id
                    .chars()
                    .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-' || c == '_');
            if !ok {
                return Err(usage(format!(
                    "businesses[{i}].id `{id}` must start with a lowercase letter and hold \
                     only lowercase letters, digits, `-` or `_`"
                )));
            }
            if ids.contains(&id.as_str()) {
                return Err(usage(format!("businesses[{i}].id `{id}` is used twice")));
            }
            ids.push(id);
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn named(id: &str) -> Business {
        Business {
            id: Some(id.into()),
            ..Business::default()
        }
    }

    #[test]
    fn an_id_is_a_unique_slug() {
        assert!(validate_all(&[named("studio"), named("shop-2")], "s").is_ok());
        let twice = validate_all(&[named("studio"), named("studio")], "s").unwrap_err();
        assert!(twice.to_string().contains("used twice"), "{twice}");
        let caps = validate_all(&[named("Studio")], "s").unwrap_err();
        assert!(caps.to_string().contains("lowercase"), "{caps}");
        assert!(validate_all(&[named("")], "s").is_err());
        // All digits would clash with a positional id.
        assert!(validate_all(&[Business::default(), named("0")], "s").is_err());
    }
}
