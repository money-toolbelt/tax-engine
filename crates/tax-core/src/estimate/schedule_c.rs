//! **Schedule C** — each business's profit or loss for the year, computed
//! from its ledger (`estimate::business`).
//!
//! Every cost gets one treatment, decided from its date, its category and
//! the date the business began:
//!
//! | Cost | Treatment | Rule |
//! | --- | --- | --- |
//! | equipment, any date | capital: depreciated from the year it is placed in service | `schedule_c.capital` |
//! | before the business began (or it has not begun) | start-up cost, § 195 | `sec195.startup` |
//! | dated after the tax year | later year: not deducted now | `schedule_c.timing` |
//! | after the start, before the tax year | prior year: deducted in its own year | `schedule_c.timing` |
//! | after the start, in the tax year | expense on its Part II line | the category's |
//!
//! Only the business-use share of a cost is ever deducted, and a meal only
//! half of that (§ 274(n)). An organizational cost (forming the LLC) is a
//! start-up cost before the business began and an other expense after: a
//! Schedule C business has no § 248 (corporations) or § 709 (partnerships)
//! organizational-cost deduction of its own.
//!
//! **Start-up costs (§ 195(b)).** In the year the business begins, up to
//! $5,000 is deducted, reduced by the pool's excess over $50,000; the rest is
//! amortized ratably over 180 months starting with the month it began. Each
//! year's share is the difference of the cumulative amortization at the end
//! of the year and at the end of the one before, so the years sum to the
//! pool exactly. The $5,000 and $50,000 are statutory and not indexed.
//!
//! Net profit (line 31) is gross income (line 7) less total expenses
//! (line 28). It is nonpassive income on 1040 line 8 — the engine assumes the
//! owner materially participates and has the money at risk, and says so.
//!
//! Pure: no clock, no I/O.

use super::amount::{Amount, Rate};
use super::business::{Business, BusinessOwner, CostCategory, EntityForm};
use super::equipment::{self, Equipment};

/// § 195(b)(1)(A)(ii): the first-year start-up deduction before the
/// phase-down. Statutory, not indexed.
pub const STARTUP_FIRST_YEAR: Amount = Amount::from_cents(500_000);
/// § 195(b)(1)(A)(ii): the pool above which the first-year deduction is
/// reduced dollar for dollar. Statutory, not indexed.
pub const STARTUP_PHASEDOWN_START: Amount = Amount::from_cents(5_000_000);
/// § 195(b)(1)(B): the amortization period, in months.
pub const STARTUP_MONTHS: i64 = 180;

/// § 274(n)(1): the deductible share of a business meal.
const MEALS_SHARE: Rate = Rate::from_millionths(500_000);

/// What the engine did with one cost.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Treatment {
    /// Deducted this year on its Part II line.
    Expense,
    /// A start-up cost: in the § 195 pool.
    StartUp,
    /// Equipment: recovered through depreciation.
    Capital,
    /// Dated before this tax year, after the business began: deducted in
    /// its own year.
    PriorYear,
    /// Dated after this tax year.
    LaterYear,
}

impl Treatment {
    pub fn as_str(self) -> &'static str {
        match self {
            Treatment::Expense => "expense",
            Treatment::StartUp => "start_up",
            Treatment::Capital => "capital",
            Treatment::PriorYear => "prior_year",
            Treatment::LaterYear => "later_year",
        }
    }
}

/// One ledger cost and its treatment.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CostTreatment {
    /// The cost's index in the business's `costs`.
    pub index: usize,
    pub date: String,
    pub category: CostCategory,
    pub description: String,
    pub amount: Amount,
    pub business_share: Rate,
    /// `amount × business_share`.
    pub business_amount: Amount,
    pub treatment: Treatment,
    /// What this cost takes off this year's profit directly (an expense's
    /// deductible amount, the meal limit applied). Zero for every other
    /// treatment: a start-up cost reaches the year through the pool's
    /// deduction, equipment through depreciation.
    pub deductible: Amount,
    /// The Schedule C line it lands on this year, when it is an expense.
    pub line: Option<&'static str>,
    /// The catalog rule behind the treatment (`estimate::rules`).
    pub rule: &'static str,
}

/// The § 195 start-up pool of one business and this year's deduction from it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StartupCosts {
    /// Every start-up cost's deductible amount (business share, meal limit).
    pub pool: Amount,
    /// The month the business began (`YYYY-MM`); `None` while it has not.
    pub began_month: Option<String>,
    /// The first-year deduction allowed: $5,000 less the pool over
    /// $50,000, at most the pool. Taken only in the year the business began.
    pub first_year_allowed: Amount,
    /// The part of `first_year_allowed` deducted this year (all of it in the
    /// year the business began, else zero).
    pub first_year_deduction: Amount,
    /// `pool − first_year_allowed`: amortized over 180 months.
    pub amortizable: Amount,
    /// Months of amortization falling in this year (0–12).
    pub months_this_year: i64,
    pub amortization: Amount,
    /// `first_year_deduction + amortization` — Schedule C line 27a.
    pub deduction: Amount,
    /// What is left to amortize after this year.
    pub remaining: Amount,
    pub rule: &'static str,
}

/// One business's Schedule C.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BusinessResult {
    /// Its index in the scenario's `businesses`.
    pub index: usize,
    /// The business's `id`, or its index when it has none.
    pub id: String,
    pub name: String,
    pub entity: EntityForm,
    pub owner: BusinessOwner,
    pub began: Option<String>,
    /// The business began on or before the last day of the tax year.
    pub begun: bool,
    /// Line 1.
    pub gross_receipts: Amount,
    /// Line 2.
    pub returns_allowances: Amount,
    /// Line 6.
    pub other_income: Amount,
    /// Line 7: `gross_receipts − returns_allowances + other_income` (no
    /// cost of goods sold is modeled).
    pub gross_income: Amount,
    /// Part II, line by line: each line with a nonzero deduction, in form
    /// order. Line 27a includes the start-up deduction.
    pub lines: Vec<(&'static str, Amount)>,
    /// Line 28.
    pub total_expenses: Amount,
    /// Line 31: `gross_income − total_expenses`. A loss is negative.
    pub net_profit: Amount,
    /// The business share of the equipment rows in its ledger (any year):
    /// recovered through line 13, never deducted directly.
    pub capital_costs: Amount,
    pub startup: Option<StartupCosts>,
    pub costs: Vec<CostTreatment>,
}

/// Every business on the return.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ScheduleC {
    pub businesses: Vec<BusinessResult>,
    /// The sum of every business's line 31 — Schedule 1 line 3, Form 1040
    /// line 8.
    pub net: Amount,
    /// Form 4562: every business's equipment, its § 179 limits and the
    /// mid-quarter test. Each business's line 13 is its assets' deductions.
    pub equipment: Equipment,
}

impl ScheduleC {
    /// The ids of every rule a treatment named, catalog order not implied,
    /// each once.
    pub fn rule_ids(&self) -> Vec<&'static str> {
        let mut ids: Vec<&'static str> = Vec::new();
        let mut add = |id: &'static str| {
            if !ids.contains(&id) {
                ids.push(id);
            }
        };
        for b in &self.businesses {
            add("schedule_c");
            if b.entity == EntityForm::SingleMemberLlc {
                add("schedule_c.entity");
            }
            if b.net_profit.is_negative() {
                add("schedule_c.loss");
            }
            if let Some(s) = &b.startup {
                add(s.rule);
            }
            for c in &b.costs {
                add(c.rule);
                if c.business_share.millionths() < 1_000_000 {
                    add("schedule_c.business_use");
                }
            }
        }
        for a in &self.equipment.assets {
            for rule in &a.rules {
                add(rule);
            }
        }
        ids
    }
}

/// `(year, month)` → months since year 0, for month arithmetic.
fn month_index(year: i64, month: u32) -> i64 {
    year * 12 + i64::from(month) - 1
}

/// The § 195(b)(1)(A) first-year deduction allowed for a pool.
pub fn startup_first_year(pool: Amount) -> Amount {
    let over = (pool - STARTUP_PHASEDOWN_START).clamp_low();
    (STARTUP_FIRST_YEAR - over).clamp_low().min(pool)
}

/// The cumulative amortization of `amortizable` after `months` months of
/// the 180, half-up to the cent.
fn amortized_after(amortizable: Amount, months: i64) -> Amount {
    amortizable.scaled(months.clamp(0, STARTUP_MONTHS), STARTUP_MONTHS)
}

/// The start-up deduction for `year`, from a pool and the date the business
/// began (`None`: not begun, or begun after `year`).
pub fn startup_costs(pool: Amount, began: Option<(i64, u32)>, year: i64) -> StartupCosts {
    let first_year_allowed = startup_first_year(pool);
    let amortizable = pool - first_year_allowed;
    let rule = if began.is_some_and(|(y, _)| y <= year) {
        "sec195.startup"
    } else {
        "sec195.not_begun"
    };
    let Some((by, bm)) = began.filter(|(y, _)| *y <= year) else {
        return StartupCosts {
            pool,
            began_month: began.map(|(y, m)| format!("{y:04}-{m:02}")),
            first_year_allowed,
            first_year_deduction: Amount::ZERO,
            amortizable,
            months_this_year: 0,
            amortization: Amount::ZERO,
            deduction: Amount::ZERO,
            remaining: pool,
            rule,
        };
    };
    // Months of the period elapsed by the end of `year`, and by the end of
    // the year before: the month the business began counts in full.
    let start = month_index(by, bm);
    let through = |y: i64| (month_index(y, 12) - start + 1).clamp(0, STARTUP_MONTHS);
    let (now, before) = (through(year), through(year - 1));
    let amortization = amortized_after(amortizable, now) - amortized_after(amortizable, before);
    let first_year_deduction = if by == year {
        first_year_allowed
    } else {
        Amount::ZERO
    };
    StartupCosts {
        pool,
        began_month: Some(format!("{by:04}-{bm:02}")),
        first_year_allowed,
        first_year_deduction,
        amortizable,
        months_this_year: now - before,
        amortization,
        deduction: first_year_deduction + amortization,
        remaining: amortizable - amortized_after(amortizable, now),
        rule,
    }
}

/// The catalog rule behind an expense in this category.
fn expense_rule(category: CostCategory) -> &'static str {
    match category {
        CostCategory::Meals => "schedule_c.meals",
        CostCategory::Organizational => "sec195.organizational",
        _ => "schedule_c.ordinary_necessary",
    }
}

/// A cost's deductible amount as an expense: its business share, and half
/// of that for a meal.
fn deductible_share(category: CostCategory, business_amount: Amount) -> Amount {
    match category {
        CostCategory::Meals => MEALS_SHARE.apply(business_amount),
        _ => business_amount,
    }
}

/// One business's Schedule C for `year`. Call on a validated,
/// date-canonicalized business (`Business::validate`).
pub fn compute_business(
    index: usize,
    b: &Business,
    year: i64,
    de_minimis_rows: &[usize],
) -> BusinessResult {
    let year_start = format!("{year:04}-01-01");
    let year_end = format!("{year:04}-12-31");
    let began = b.began_date();
    let begun = began.is_some_and(|(y, _, _)| y <= year);
    let began_iso = b.began.clone();

    let mut costs = Vec::with_capacity(b.costs.len());
    let mut pool = Amount::ZERO;
    let mut lines: Vec<(&'static str, Amount)> = Vec::new();
    let mut add_line =
        |line: &'static str, amount: Amount| match lines.iter_mut().find(|(l, _)| *l == line) {
            Some((_, total)) => *total += amount,
            None => lines.push((line, amount)),
        };
    let mut capital_costs = Amount::ZERO;
    for (i, cost) in b.costs.iter().enumerate() {
        let business_share = cost.business_share();
        let business_amount = cost.business_amount();
        // With no start date every cost precedes the start.
        let before_start = began_iso
            .as_deref()
            .is_none_or(|start| cost.date.as_str() < start);
        let de_minimis = de_minimis_rows.contains(&i);
        let (treatment, rule) = if de_minimis {
            // Deducted in the year paid (Treas. Reg. § 1.263(a)-1(f)(3)(iv)).
            let when = if cost.date.as_str() > year_end.as_str() {
                Treatment::LaterYear
            } else if cost.date.as_str() < year_start.as_str() {
                Treatment::PriorYear
            } else {
                Treatment::Expense
            };
            (when, "de_minimis")
        } else if cost.category == CostCategory::Equipment {
            (Treatment::Capital, "schedule_c.capital")
        } else if before_start {
            let rule = if cost.category == CostCategory::Organizational {
                "sec195.organizational"
            } else {
                "sec195.startup"
            };
            (Treatment::StartUp, rule)
        } else if cost.date.as_str() > year_end.as_str() {
            (Treatment::LaterYear, "schedule_c.timing")
        } else if cost.date.as_str() < year_start.as_str() {
            (Treatment::PriorYear, "schedule_c.timing")
        } else {
            (Treatment::Expense, expense_rule(cost.category))
        };
        let mut deductible = Amount::ZERO;
        let mut line = None;
        match treatment {
            Treatment::Expense => {
                deductible = deductible_share(cost.category, business_amount);
                // A de minimis item is an other expense, not line 13.
                let on = if de_minimis {
                    "27a"
                } else {
                    cost.category.line()
                };
                line = Some(on);
                add_line(on, deductible);
            }
            Treatment::StartUp => pool += deductible_share(cost.category, business_amount),
            Treatment::Capital => capital_costs += business_amount,
            Treatment::PriorYear | Treatment::LaterYear => {}
        }
        costs.push(CostTreatment {
            index: i,
            date: cost.date.clone(),
            category: cost.category,
            description: cost.description.clone(),
            amount: cost.amount,
            business_share,
            business_amount,
            treatment,
            deductible,
            line,
            rule,
        });
    }
    let has_startup = costs.iter().any(|c| c.treatment == Treatment::StartUp);
    let startup = has_startup.then(|| startup_costs(pool, began.map(|(y, m, _)| (y, m)), year));
    if let Some(s) = &startup {
        if !s.deduction.is_zero() {
            add_line("27a", s.deduction);
        }
    }
    lines.retain(|(_, amount)| !amount.is_zero());
    lines.sort_by_key(|(line, _)| line_order(line));

    let gross_income = b.gross_receipts - b.returns_allowances + b.other_income;
    let total_expenses: Amount = lines.iter().map(|(_, a)| *a).sum();
    BusinessResult {
        index,
        id: b.id.clone().unwrap_or_else(|| index.to_string()),
        name: b.name.clone(),
        entity: b.entity,
        owner: b.owner,
        began: began_iso,
        begun,
        gross_receipts: b.gross_receipts,
        returns_allowances: b.returns_allowances,
        other_income: b.other_income,
        gross_income,
        lines,
        total_expenses,
        net_profit: gross_income - total_expenses,
        capital_costs,
        startup,
        costs,
    }
}

/// Form order of the Part II lines (`16a` before `16b`, `9` before `10`).
fn line_order(line: &str) -> (u32, String) {
    let digits: String = line.chars().take_while(char::is_ascii_digit).collect();
    let suffix: String = line.chars().skip(digits.len()).collect();
    (digits.parse().unwrap_or(u32::MAX), suffix)
}

/// Every business's Schedule C for `year`: the ledger's treatments, then
/// equipment (Form 4562) across all of them — the de minimis items first,
/// since they are expenses, and line 13 last, since the § 179
/// business-income limit reads every business's profit before it.
pub fn compute(businesses: &[Business], year: i64, ctx: &equipment::Context) -> ScheduleC {
    let mut assets = equipment::assets(businesses);
    let mut notes = Vec::new();
    equipment::de_minimis(businesses, &mut assets, &mut notes);
    let mut results: Vec<BusinessResult> = businesses
        .iter()
        .enumerate()
        .map(|(i, b)| {
            let rows: Vec<usize> = assets
                .iter()
                .filter(|a| a.business == i && a.de_minimis_year.is_some())
                .flat_map(|a| a.rows.iter().copied())
                .collect();
            compute_business(i, b, year, &rows)
        })
        .collect();
    let nets: Vec<Amount> = results.iter().map(|r| r.net_profit).collect();
    let mut equipment = equipment::compute(&assets, year, ctx, &nets);
    notes.append(&mut equipment.warnings);
    equipment.warnings = notes;
    for r in &mut results {
        let line_13 = equipment.line_13(r.index);
        if !line_13.is_zero() {
            r.lines.push(("13", line_13));
            r.lines.sort_by_key(|(line, _)| line_order(line));
            r.total_expenses += line_13;
            r.net_profit = r.net_profit - line_13;
        }
    }
    let net = results.iter().map(|b| b.net_profit).sum();
    ScheduleC {
        businesses: results,
        net,
        equipment,
    }
}

#[cfg(test)]
mod tests;
