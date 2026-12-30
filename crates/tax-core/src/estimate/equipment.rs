//! **Equipment** — a business's capital costs recovered through § 179,
//! bonus depreciation and MACRS (Form 4562), computed from the ledger's
//! `equipment` rows (`estimate::business`).
//!
//! **Assets.** Rows sharing an `item` are one asset (installments of one
//! purchase, lines of one invoice); its cost is their sum whenever each was
//! paid, so a financed purchase counts in full the year it is placed in
//! service. A row without an `item` is an asset of its own.
//!
//! **Placed in service.** Depreciation starts when an item is ready and
//! available for its use (Treas. Reg. § 1.167(a)-11(e)(1)), never before the
//! business itself begins (no deduction before a business is carried on:
//! *Richmond Television Corp. v. United States*, 345 F.2d 901 (4th Cir.
//! 1965)). The engine uses the later of the item's `placed_in_service` and
//! the business's `began`. An item with neither in the year deducts nothing.
//!
//! **Order, in the year placed in service:**
//!
//! 1. The de minimis safe harbor (Treas. Reg. § 1.263(a)-1(f), Notice
//!    2015-82): in a year it is elected, an item costing $2,500 or less, paid
//!    that year after the business began, is deducted as an expense instead
//!    (`schedule_c` puts it on line 27a). The procedure must be in place at
//!    the start of the year.
//! 2. § 179, for items elected and used more than 50% for business (Treas.
//!    Reg. § 1.179-1(d)): up to the year's dollar limit, reduced by the cost
//!    of § 179 property over the threshold (one limit for a joint return,
//!    half each for married filing separately). The deduction is further
//!    limited to the taxable income from the active conduct of a business —
//!    every Schedule C's profit before § 179 plus wages (Treas. Reg.
//!    § 1.179-2(c)(1), (6)(iv)); the excess carries forward, and the basis is
//!    still reduced by the full amount elected.
//! 3. Bonus depreciation (§ 168(k)) on what is left: 100% for property
//!    acquired after January 19, 2025 (OBBBA § 70301; Notice 2026-11);
//!    earlier acquisitions keep the TCJA phase-down (20% placed in service in
//!    2026). An election out (`bonus: false`) is per class per year.
//! 4. MACRS (GDS, 200% declining balance) on the rest, from Pub 946 Table
//!    A-1 (half-year) or A-2 to A-5 (mid-quarter). The mid-quarter
//!    convention applies to the whole year's property when more than 40% of
//!    its depreciable basis (after § 179, before bonus — Treas. Reg.
//!    § 1.168(d)-1(b)(4), § 1.168(k)-2(g)(11)) was placed in service in the
//!    last quarter. The test runs over every business on the return.
//!
//! Listed property (§ 280F(d)(4)) at 50% business use or less takes neither
//! § 179 nor bonus and is depreciated straight line under ADS (§ 280F(b)(1)):
//! 5 years for the five-year class, 10 for the seven-year class.
//!
//! Later years read the same ledger: an item's recovery year is the tax year
//! less the year placed in service, plus one, and its § 179, bonus and
//! convention are recomputed from the facts of that year. A § 179 amount the
//! business-income limit deferred is not carried into later years' estimates.
//!
//! Pure: no clock, no I/O.

use crate::dates::Civil;

use super::amount::{Amount, Rate};
use super::business::{parse_date, Business, CostCategory, EquipmentClass};
use super::params::Section179;
use super::FilingStatus;

/// Notice 2015-82: the de minimis safe-harbor ceiling per invoice or item
/// for a taxpayer without an applicable financial statement. Not indexed.
pub const DE_MINIMIS_LIMIT: Amount = Amount::from_cents(250_000);

/// OBBBA § 70301(c)(1): property acquired after this date takes 100% bonus.
const OBBBA_ACQUIRED_AFTER: Civil = (2025, 1, 19);

/// Pub 946 percentages in hundredths of a percent (20.00% → 2000).
const HUNDRED: i64 = 10_000;
/// Table A-1, half-year convention.
const HY_5: [i64; 6] = [2000, 3200, 1920, 1152, 1152, 576];
const HY_7: [i64; 8] = [1429, 2449, 1749, 1249, 893, 892, 893, 446];
/// Tables A-2 to A-5, mid-quarter convention, placed in service in quarter
/// 1 to 4.
const MQ_5: [[i64; 6]; 4] = [
    [3500, 2600, 1560, 1101, 1101, 138],
    [2500, 3000, 1800, 1137, 1137, 426],
    [1500, 3400, 2040, 1224, 1130, 706],
    [500, 3800, 2280, 1368, 1094, 958],
];
const MQ_7: [[i64; 8]; 4] = [
    [2500, 2143, 1531, 1093, 875, 874, 875, 109],
    [1785, 2347, 1676, 1197, 887, 887, 887, 334],
    [1071, 2551, 1822, 1302, 930, 885, 886, 553],
    [357, 2755, 1968, 1406, 1004, 873, 873, 764],
];

/// The bonus depreciation rate for property acquired on `acquired` and
/// placed in service in `year`. Statutory, not indexed: 100% for property
/// acquired after January 19, 2025 (§ 168(k)(1)(A) as amended by OBBBA
/// § 70301); before that, the TCJA phase-down of the former § 168(k)(6)(A)
/// by the year placed in service.
pub fn bonus_rate(acquired: Civil, year: i64) -> Rate {
    let pct = if acquired > OBBBA_ACQUIRED_AFTER {
        100
    } else {
        match year {
            ..=2022 => 100,
            2023 => 80,
            2024 => 60,
            2025 => 40,
            2026 => 20,
            _ => 0,
        }
    };
    Rate::from_millionths(pct * 10_000)
}

/// The convention the year's property is depreciated under.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Convention {
    HalfYear,
    /// Mid-quarter, with the quarter (1–4) the item was placed in service.
    MidQuarter(u32),
}

impl Convention {
    pub fn as_str(self) -> &'static str {
        match self {
            Convention::HalfYear => "half_year",
            Convention::MidQuarter(_) => "mid_quarter",
        }
    }
}

/// How an asset is recovered.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Method {
    /// GDS, 200% declining balance (Pub 946 Tables A-1 to A-5).
    Gds,
    /// ADS straight line: listed property at 50% business use or less.
    AdsStraightLine,
    /// Deducted under the de minimis safe harbor in the year paid.
    DeMinimis,
    /// Not yet placed in service (or the business has not begun).
    NotInService,
}

impl Method {
    pub fn as_str(self) -> &'static str {
        match self {
            Method::Gds => "gds_200db",
            Method::AdsStraightLine => "ads_straight_line",
            Method::DeMinimis => "de_minimis",
            Method::NotInService => "not_in_service",
        }
    }
}

/// One asset, assembled from its ledger rows.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Asset {
    pub business: usize,
    /// The `item` label, or `costs[j]` for a row of its own.
    pub item: String,
    pub description: String,
    /// The ledger rows (indexes into the business's `costs`).
    pub rows: Vec<usize>,
    /// Every row's amount summed.
    pub cost: Amount,
    pub business_share: Rate,
    /// `cost × business_share`.
    pub business_cost: Amount,
    pub class: EquipmentClass,
    pub listed: bool,
    pub elect_179: bool,
    pub bonus_elected_out: bool,
    pub acquired: Civil,
    /// The date depreciation starts from: the later of the item's
    /// `placed_in_service` and the business's start. `None`: not in service.
    pub in_service: Option<Civil>,
    /// The year the item was deducted under the de minimis safe harbor.
    pub de_minimis_year: Option<i64>,
}

impl Asset {
    /// More than 50% business use: § 179 is available (Treas. Reg.
    /// § 1.179-1(d)) and listed property stays on GDS.
    pub fn predominantly_business(&self) -> bool {
        self.business_share.millionths() > 500_000
    }

    fn ads(&self) -> bool {
        self.listed && !self.predominantly_business()
    }

    fn eligible_179(&self) -> bool {
        self.predominantly_business() && self.de_minimis_year.is_none()
    }
}

/// One asset's figures for the tax year.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AssetYear {
    pub asset: Asset,
    pub method: Method,
    pub convention: Option<Convention>,
    /// `YYYY-MM-DD`, the effective date depreciation starts from.
    pub placed_in_service: Option<String>,
    /// 1 = the year placed in service; 0 = not yet in service.
    pub recovery_year: i64,
    /// The § 179 expense elected for the item (in the year placed in
    /// service; in a later year, what was elected then).
    pub section_179_elected: Amount,
    /// The part of this year's § 179 deduction allocated to the item.
    pub section_179_allowed: Amount,
    pub bonus_rate: Rate,
    pub bonus: Amount,
    /// The basis MACRS recovers: `business_cost − § 179 − bonus`.
    pub depreciable_basis: Amount,
    /// The year's table percentage, hundredths of a percent.
    pub percent: Option<i64>,
    pub depreciation: Amount,
    /// What the item takes off this year's profit on line 13:
    /// `section_179_allowed + bonus + depreciation` in the year placed in
    /// service, `depreciation` after it.
    pub deduction: Amount,
    pub rules: Vec<&'static str>,
}

/// The § 179 limits for the tax year, return-wide.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Section179Year {
    /// The year's dollar limit (halved for married filing separately).
    pub limit: Amount,
    pub phaseout_threshold: Amount,
    /// § 179(b)(5)(A): the year's cap on a heavy SUV's § 179 cost, shown
    /// for reference (vehicles are not modeled).
    pub suv_limit: Amount,
    /// The cost of § 179 property placed in service in the year.
    pub eligible_cost: Amount,
    /// `limit` less the eligible cost over the threshold.
    pub dollar_limit: Amount,
    /// The cost elected, up to the dollar limit.
    pub elected: Amount,
    /// The taxable income from the active conduct of a business: every
    /// Schedule C before § 179 plus wages, at least zero.
    pub business_income_limit: Amount,
    pub allowed: Amount,
    /// `elected − allowed`, carried to the next year (§ 179(b)(3)(B)).
    pub carryover: Amount,
}

/// The mid-quarter test for the tax year.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MidQuarterTest {
    /// Depreciable basis placed in service in October to December.
    pub fourth_quarter_basis: Amount,
    pub total_basis: Amount,
    pub applies: bool,
}

/// Every asset on the return for the tax year.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Equipment {
    pub assets: Vec<AssetYear>,
    /// `None` when nothing elected § 179 this year.
    pub section_179: Option<Section179Year>,
    /// `None` when nothing was placed in service this year.
    pub mid_quarter: Option<MidQuarterTest>,
    /// `(code, message)` the engine raises as warnings.
    pub warnings: Vec<(&'static str, String)>,
}

impl Equipment {
    /// Line 13 for one business: its assets' deductions.
    pub fn line_13(&self, business: usize) -> Amount {
        self.assets
            .iter()
            .filter(|a| a.asset.business == business)
            .map(|a| a.deduction)
            .sum()
    }
}

/// What the § 179 limits depend on beyond the ledger.
pub struct Context<'a> {
    pub status: FilingStatus,
    /// Form 1040 line 1a: wages count toward the business-income limit.
    pub wages: Amount,
    pub section_179: &'a Section179,
}

/// The assets of every business, in ledger order (an item where its first
/// row is). Pure assembly: the de minimis decision is [`de_minimis`]'s.
///
/// `Business::validate` refuses an unreadable date. A row whose date still
/// does not parse stays in its item, so [`de_minimis`] names it, but dates
/// nothing: an item whose first row has no date is not in service.
pub fn assets(businesses: &[Business]) -> Vec<Asset> {
    let mut out: Vec<Asset> = Vec::new();
    for (i, b) in businesses.iter().enumerate() {
        let began = b.began_date();
        for (j, cost) in b.costs.iter().enumerate() {
            if cost.category != CostCategory::Equipment {
                continue;
            }
            let date = parse_date(&cost.date);
            if let Some(item) = &cost.item {
                if let Some(a) = out.iter_mut().find(|a| a.business == i && a.item == *item) {
                    a.rows.push(j);
                    a.cost += cost.amount;
                    a.business_cost = a.business_share.apply(a.cost);
                    if let (None, Some(date)) = (&cost.acquired, date) {
                        if date < a.acquired {
                            a.acquired = date;
                        }
                    }
                    continue;
                }
            }
            let recorded = cost.placed_in_service.as_deref().and_then(parse_date);
            let in_service = match (recorded, began, date) {
                (Some(p), Some(b), Some(_)) => Some(p.max(b)),
                _ => None,
            };
            let acquired = cost.acquired.as_deref().and_then(parse_date).or(date);
            let share = cost.business_share();
            out.push(Asset {
                business: i,
                item: cost.item.clone().unwrap_or_else(|| format!("costs[{j}]")),
                description: cost.description.clone(),
                rows: vec![j],
                cost: cost.amount,
                business_share: share,
                business_cost: share.apply(cost.amount),
                class: cost.recovery.unwrap_or_default(),
                listed: cost.listed,
                elect_179: cost.section_179,
                bonus_elected_out: cost.bonus == Some(false),
                // Undated only when not in service, where it is never read.
                acquired: acquired.or(recorded).unwrap_or((0, 1, 1)),
                in_service,
                de_minimis_year: None,
            });
        }
    }
    out
}

/// Decide each asset's de minimis year, and name each election the safe
/// harbor could not honor. An item qualifies when its cost is $2,500 or
/// less, every row was paid in one year the business elected, on or after
/// the business began, with the accounting procedure in place by the start
/// of that year (or of the business, if it began later that year).
pub fn de_minimis(
    businesses: &[Business],
    assets: &mut [Asset],
    warnings: &mut Vec<(&'static str, String)>,
) {
    for a in assets.iter_mut() {
        let b = &businesses[a.business];
        if b.de_minimis_years.is_empty() || a.cost > DE_MINIMIS_LIMIT {
            continue;
        }
        let paid: Vec<Civil> = a
            .rows
            .iter()
            .filter_map(|&j| parse_date(&b.costs[j].date))
            .collect();
        if paid.len() != a.rows.len() {
            warnings.push((
                "de_minimis_date_unreadable",
                format!(
                    "businesses[{}] item `{}`: a row's date does not read as YYYY-MM-DD, so \
                     the year it was paid is unknown and the de minimis safe harbor is not \
                     applied",
                    a.business, a.item
                ),
            ));
            continue;
        }
        let Some(&(year, _, _)) = paid.first() else {
            continue;
        };
        let elected = u16::try_from(year).is_ok_and(|y| b.de_minimis_years.contains(&y));
        if paid.iter().any(|d| d.0 != year) || !elected {
            continue;
        }
        let Some(began) = b.began_date() else {
            continue;
        };
        if paid.iter().any(|d| *d < began) {
            continue;
        }
        let year_start = (year, 1, 1).max(began);
        let policy = b.accounting_policy_since.as_deref().and_then(parse_date);
        if policy.is_none_or(|p| p > year_start) {
            warnings.push((
                "de_minimis_policy_missing",
                format!(
                    "businesses[{}]: the de minimis safe harbor is elected for {year}, but \
                     the accounting procedure of expensing items under $2,500 was not in \
                     place by {} (`accounting_policy_since`), as Treas. Reg. \
                     § 1.263(a)-1(f)(1)(ii)(B) requires; item `{}` is depreciated instead",
                    a.business,
                    crate::dates::fmt_iso(year_start),
                    a.item
                ),
            ));
            continue;
        }
        a.de_minimis_year = Some(year);
    }
}

/// The table percentage (hundredths of a percent) for a GDS asset in its
/// recovery year `k` (1-based); zero past the period.
fn gds_percent(class: EquipmentClass, convention: Convention, k: i64) -> i64 {
    let at = |row: &[i64]| row.get((k - 1) as usize).copied().unwrap_or(0);
    if k < 1 {
        return 0;
    }
    match (class, convention) {
        (EquipmentClass::FiveYear, Convention::HalfYear) => at(&HY_5),
        (EquipmentClass::SevenYear, Convention::HalfYear) => at(&HY_7),
        (EquipmentClass::FiveYear, Convention::MidQuarter(q)) => at(&MQ_5[(q - 1) as usize]),
        (EquipmentClass::SevenYear, Convention::MidQuarter(q)) => at(&MQ_7[(q - 1) as usize]),
    }
}

/// ADS recovery period in years (§ 168(g)(3)(C), (D); Rev. Proc. 87-56):
/// 5 for computers and cars, 10 for office furniture.
fn ads_years(class: EquipmentClass) -> i64 {
    match class {
        EquipmentClass::FiveYear => 5,
        EquipmentClass::SevenYear => 10,
    }
}

/// Straight-line ADS depreciation for recovery year `k`: the share of the
/// recovery period's half-months falling in that year, with service
/// starting at the convention's midpoint. Cumulative differences, so the
/// years sum to the basis exactly.
fn ads_depreciation(
    basis: Amount,
    class: EquipmentClass,
    convention: Convention,
    k: i64,
) -> Amount {
    let total = 24 * ads_years(class);
    let start = match convention {
        Convention::HalfYear => 12,
        Convention::MidQuarter(q) => i64::from(q - 1) * 6 + 3,
    };
    let through = |years: i64| basis.scaled((24 * years - start).clamp(0, total), total);
    through(k) - through(k - 1)
}

fn quarter(d: Civil) -> u32 {
    (d.1 - 1) / 3 + 1
}

/// The § 179 expense an asset elected in the year it was placed in service,
/// given the dollar room left (in a later year the room is not known, and
/// the full eligible cost is assumed).
fn elected_179(a: &Asset, room: &mut Amount) -> Amount {
    if !a.elect_179 || !a.eligible_179() {
        return Amount::ZERO;
    }
    let take = a.business_cost.min(*room).clamp_low();
    *room = *room - take;
    take
}

/// The mid-quarter test over the assets placed in service in `year`, with
/// each one's § 179 expense.
fn mid_quarter(year: i64, placed: &[(&Asset, Amount)]) -> MidQuarterTest {
    let mut total = Amount::ZERO;
    let mut q4 = Amount::ZERO;
    for (a, s179) in placed {
        let Some(d) = a.in_service.filter(|d| d.0 == year) else {
            continue;
        };
        let basis = a.business_cost - *s179;
        total += basis;
        if quarter(d) == 4 {
            q4 += basis;
        }
    }
    MidQuarterTest {
        fourth_quarter_basis: q4,
        total_basis: total,
        applies: total.is_positive() && i128::from(q4.cents()) * 10 > i128::from(total.cents()) * 4,
    }
}

/// The § 179 room for a year: the dollar limit less the eligible cost over
/// the threshold, halved for married filing separately.
fn dollar_room(p: &Section179, status: FilingStatus, eligible: Amount) -> (Amount, Amount, Amount) {
    let (limit, threshold) = if status == FilingStatus::Mfs {
        (p.limit.scaled(1, 2), p.phaseout_threshold.scaled(1, 2))
    } else {
        (p.limit, p.phaseout_threshold)
    };
    let room = (limit - (eligible - threshold).clamp_low()).clamp_low();
    (limit, threshold, room)
}

/// The year's equipment figures. `nets_before` is each business's line 31
/// before equipment (`schedule_c::compute_business`), for the § 179
/// business-income limit.
pub fn compute(assets: &[Asset], year: i64, ctx: &Context, nets_before: &[Amount]) -> Equipment {
    let mut warnings = Vec::new();
    // § 179 elected per asset: this year's against this year's dollar
    // room; an earlier year's assumed elected in full (the room then is not
    // recomputed).
    let eligible_now: Amount = assets
        .iter()
        .filter(|a| a.in_service.is_some_and(|d| d.0 == year) && a.eligible_179())
        .map(|a| a.business_cost)
        .sum();
    let (limit, threshold, mut room) = dollar_room(ctx.section_179, ctx.status, eligible_now);
    let elected: Vec<Amount> = assets
        .iter()
        .map(|a| match a.in_service {
            Some(d) if d.0 == year => elected_179(a, &mut room),
            Some(d) if d.0 < year => elected_179(a, &mut Amount::from_cents(i64::MAX / 4)),
            _ => Amount::ZERO,
        })
        .collect();
    for (a, e) in assets.iter().zip(&elected) {
        if a.elect_179 && !a.eligible_179() && a.de_minimis_year.is_none() {
            warnings.push((
                "section_179_needs_business_use",
                format!(
                    "businesses[{}] item `{}`: § 179 is elected, but the item's business use \
                     is not more than 50% (Treas. Reg. § 1.179-1(d)), so it is depreciated \
                     instead",
                    a.business, a.item
                ),
            ));
        } else if a.elect_179 && e < &a.business_cost && a.in_service.is_some_and(|d| d.0 == year) {
            warnings.push((
                "section_179_dollar_limit",
                format!(
                    "businesses[{}] item `{}`: the § 179 dollar limit left {} of its cost \
                     unelected; that part takes bonus or MACRS depreciation",
                    a.business,
                    a.item,
                    (a.business_cost - *e).money()
                ),
            ));
        }
    }

    // The convention of an item placed in service on `start`: mid-quarter,
    // in its own quarter, when that year's property failed the 40% test.
    let placed: Vec<(&Asset, Amount)> = assets
        .iter()
        .zip(&elected)
        .filter(|(a, _)| a.de_minimis_year.is_none())
        .map(|(a, e)| (a, *e))
        .collect();
    let convention_for = |start: Civil| -> Convention {
        if mid_quarter(start.0, &placed).applies {
            Convention::MidQuarter(quarter(start))
        } else {
            Convention::HalfYear
        }
    };

    let mut rows: Vec<AssetYear> = Vec::with_capacity(assets.len());
    for (a, &s179) in assets.iter().zip(&elected) {
        let mut rules = vec!["equipment.placed_in_service"];
        if a.rows.len() > 1 {
            rules.push("equipment.installments");
        }
        let not_in_service = AssetYear {
            asset: a.clone(),
            method: Method::NotInService,
            convention: None,
            placed_in_service: a.in_service.map(crate::dates::fmt_iso),
            recovery_year: 0,
            section_179_elected: Amount::ZERO,
            section_179_allowed: Amount::ZERO,
            bonus_rate: Rate::from_millionths(0),
            bonus: Amount::ZERO,
            depreciable_basis: Amount::ZERO,
            percent: None,
            depreciation: Amount::ZERO,
            deduction: Amount::ZERO,
            rules: rules.clone(),
        };
        if a.de_minimis_year.is_some() {
            rules.push("de_minimis");
            rows.push(AssetYear {
                method: Method::DeMinimis,
                rules,
                ..not_in_service
            });
            continue;
        }
        let Some(start) = a.in_service.filter(|d| d.0 <= year) else {
            rows.push(not_in_service);
            continue;
        };
        let k = year - start.0 + 1;
        let convention = convention_for(start);
        let ads = a.ads();
        let rate = if ads || a.bonus_elected_out {
            Rate::from_millionths(0)
        } else {
            bonus_rate(a.acquired, start.0)
        };
        let after_179 = a.business_cost - s179;
        let bonus = rate.apply(after_179);
        let basis = after_179 - bonus;
        let (percent, depreciation) = if ads {
            (None, ads_depreciation(basis, a.class, convention, k))
        } else {
            let p = gds_percent(a.class, convention, k);
            (Some(p), basis.scaled(p, HUNDRED))
        };
        if s179.is_positive() {
            rules.push("sec179");
        }
        if a.elect_179 && !a.predominantly_business() {
            rules.push("sec179.business_use");
        }
        if ads {
            rules.push("listed.ads");
        } else {
            rules.push(if a.bonus_elected_out {
                "bonus.elect_out"
            } else {
                "bonus"
            });
            rules.push("macrs.gds");
        }
        if matches!(convention, Convention::MidQuarter(_)) {
            rules.push("macrs.mid_quarter");
        }
        let first = k == 1;
        rows.push(AssetYear {
            asset: a.clone(),
            method: if ads {
                Method::AdsStraightLine
            } else {
                Method::Gds
            },
            convention: Some(convention),
            placed_in_service: Some(crate::dates::fmt_iso(start)),
            recovery_year: k,
            section_179_elected: s179,
            section_179_allowed: Amount::ZERO,
            bonus_rate: rate,
            bonus: if first { bonus } else { Amount::ZERO },
            depreciable_basis: basis,
            percent,
            depreciation,
            deduction: depreciation + if first { bonus } else { Amount::ZERO },
            rules,
        });
    }

    // The business-income limit: every Schedule C after its other
    // deductions (this year's bonus and MACRS included), before § 179, plus
    // wages.
    let elected_now: Amount = rows
        .iter()
        .filter(|r| r.recovery_year == 1)
        .map(|r| r.section_179_elected)
        .sum();
    let section_179 = elected_now.is_positive().then(|| {
        let mut income = ctx.wages;
        for (i, net) in nets_before.iter().enumerate() {
            income += *net
                - rows
                    .iter()
                    .filter(|r| r.asset.business == i)
                    .map(|r| r.deduction)
                    .sum::<Amount>();
        }
        let income = income.clamp_low();
        let allowed = elected_now.min(income);
        let mut left = allowed;
        for r in rows.iter_mut().filter(|r| r.recovery_year == 1) {
            let take = r.section_179_elected.min(left);
            left = left - take;
            r.section_179_allowed = take;
            r.deduction += take;
        }
        let carryover = elected_now - allowed;
        if carryover.is_positive() {
            warnings.push((
                "section_179_carryover",
                format!(
                    "{} of the § 179 expense elected exceeds the taxable income from the \
                     active conduct of a business ({}, wages included) and carries forward \
                     (§ 179(b)(3)(B)); later years' estimates do not deduct it yet",
                    carryover.money(),
                    income.money()
                ),
            ));
        }
        Section179Year {
            limit,
            phaseout_threshold: threshold,
            suv_limit: ctx.section_179.suv_limit,
            eligible_cost: eligible_now,
            dollar_limit: (limit - (eligible_now - threshold).clamp_low()).clamp_low(),
            elected: elected_now,
            business_income_limit: income,
            allowed,
            carryover,
        }
    });

    let mid = mid_quarter(year, &placed);
    let mid_quarter = mid.total_basis.is_positive().then_some(mid);

    for r in &rows {
        if r.method == Method::NotInService {
            warnings.push((
                "business_equipment_not_in_service",
                format!(
                    "businesses[{}] item `{}`: {} of equipment is not placed in service in \
                     the year (no `placed_in_service`, a later date, or the business has not \
                     begun), so nothing is deducted for it",
                    r.asset.business,
                    r.asset.item,
                    r.asset.business_cost.money()
                ),
            ));
        }
        if r.asset.listed && r.asset.class == EquipmentClass::FiveYear && r.recovery_year >= 1 {
            warnings.push((
                "listed_property_limits_not_modeled",
                format!(
                    "businesses[{}] item `{}` is listed property: a passenger automobile's \
                     § 280F(a) annual caps and the recapture when business use falls to 50% \
                     or less are not modeled",
                    r.asset.business, r.asset.item
                ),
            ));
        }
    }
    let bonus_classes: Vec<(i64, EquipmentClass, bool)> = rows
        .iter()
        .filter_map(|r| {
            let d = r.asset.in_service?;
            (r.method == Method::Gds).then_some((d.0, r.asset.class, r.asset.bonus_elected_out))
        })
        .collect();
    for &(y, class, out) in &bonus_classes {
        if bonus_classes
            .iter()
            .any(|&(y2, c2, o2)| y2 == y && c2 == class && o2 != out)
        {
            warnings.push((
                "bonus_election_inconsistent",
                format!(
                    "the election out of bonus depreciation is per class of property per \
                     year (§ 168(k)(7)), but {y}'s {} items differ (`bonus`); each item is \
                     computed as recorded",
                    class.as_str()
                ),
            ));
            break;
        }
    }

    Equipment {
        assets: rows,
        section_179,
        mid_quarter,
        warnings,
    }
}

#[cfg(test)]
mod tests;
