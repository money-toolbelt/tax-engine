//! **Depreciation from basis** — the year's MACRS allowance for a rental's
//! depreciable assets, computed from recorded facts instead of hand-entered.
//!
//! Each Schedule E worksheet may carry `assets` (`scenario::DepreciableAsset`):
//! the building and every capital improvement, each with its basis (less any
//! land) and the month it was placed in service. Residential rental property
//! is recovered over 27.5 years, straight line, under the **mid-month
//! convention** (§ 168(b)(3), (c), (d)(2)): an asset is treated as placed in
//! service — and disposed of — at the middle of its month. The allowance is
//! the published **Pub 946 Table A-6** percentage for the asset's recovery
//! year and placed-in-service month, times the depreciable basis — the table
//! a filed Form 4562 uses, so the figure reconciles with the return to the
//! cent rather than drifting by the table's rounding.
//!
//! The three phases:
//!
//! - **First year**: Table A-6 row 1 — `(12 − month + ½) / 12` of a year.
//! - **Full years**: 3.636% (3.637% in alternating years 10–27, the table's
//!   rounding so each column sums to exactly 100%), and the stub in the
//!   final recovery year (28, or 29 for a July–December start).
//! - **Disposition year**: the year's table amount × the half-months in
//!   service through the middle of the month of sale (Pub 946, "Figuring
//!   depreciation for a year of disposition" — `(2m − 1) / 24` in a full
//!   year; in a stub final year the in-service half-months over the stub's
//!   own). An asset placed in service and disposed of in the SAME year gets
//!   none (Pub 946, "Property placed in service and disposed of in the same
//!   year").
//!
//! This module is the ONE computation: the engine's Schedule E line, the
//! sale-year proration and the sale's accumulated depreciation (the § 1250
//! slice, the dual basis) all read it, and so does `--sale-compare`'s later
//! close. A hand `depreciation` line on the worksheet stays an override.
//!
//! Pure: no clock, no I/O.

use super::amount::Amount;
use super::scenario::{DepreciableAsset, HouseholdFigures, RecoveryClass, RentalSale};

/// Pub 946 Table A-6 percentages are published to three decimals; the table
/// is held in thousandths of a percent (3.485% → 3485), so 100% = 100_000.
const HUNDRED_PERCENT: i128 = 100_000;

/// Table A-6, recovery year 1, by placed-in-service month (Jan..Dec).
const A6_YEAR_1: [u32; 12] = [
    3485, 3182, 2879, 2576, 2273, 1970, 1667, 1364, 1061, 758, 455, 152,
];
/// Table A-6, recovery year 28.
const A6_YEAR_28: [u32; 12] = [
    1970, 2273, 2576, 2879, 3182, 3485, 3636, 3636, 3636, 3636, 3636, 3636,
];
/// Table A-6, recovery year 29 (only a July–December start reaches it).
const A6_YEAR_29: [u32; 12] = [0, 0, 0, 0, 0, 0, 152, 455, 758, 1061, 1364, 1667];

/// A hand figure within this of the computed one is rounding, not a
/// disagreement worth a warning.
pub const OVERRIDE_TOLERANCE: Amount = Amount::from_cents(100);

/// 27.5 years in half-months — the whole recovery period.
const RECOVERY_HALF_MONTHS: i64 = 660;

/// The Table A-6 percentage (thousandths of a percent) for an asset placed in
/// service in `month` (1–12), in its `recovery_year` (1 = the year placed in
/// service). Zero outside the recovery period.
pub fn table_a6(month: u32, recovery_year: i64) -> u32 {
    let m = month.clamp(1, 12) as usize - 1;
    match recovery_year {
        1 => A6_YEAR_1[m],
        2..=9 => 3636,
        // Years 10–27 alternate 3.637 / 3.636 so each column sums to 100%:
        // a January–June start takes 3.637 in the EVEN years, a July–December
        // start in the ODD ones.
        10..=27 => {
            if (recovery_year % 2 == 0) == (month <= 6) {
                3637
            } else {
                3636
            }
        }
        28 => A6_YEAR_28[m],
        29 => A6_YEAR_29[m],
        _ => 0,
    }
}

/// The half-months of service the Table A-6 percentage for `recovery_year`
/// stands for — 24 in a full year, fewer in the first and final (stub) years.
fn table_half_months(month: u32, recovery_year: i64) -> i64 {
    let first = 25 - 2 * i64::from(month.clamp(1, 12));
    match recovery_year {
        r if r < 1 => 0,
        1 => first,
        r => (RECOVERY_HALF_MONTHS - first - 24 * (r - 2)).clamp(0, 24),
    }
}

impl RecoveryClass {
    /// The published table percentage (thousandths of a percent) for an
    /// asset of this class placed in service in `month`, in its
    /// `recovery_year`. A new class is a new arm — the compiler refuses it
    /// until its table exists.
    pub fn percent(self, month: u32, recovery_year: i64) -> u32 {
        match self {
            RecoveryClass::Residential27_5 => table_a6(month, recovery_year),
        }
    }

    /// The half-months of service the class's percentage for
    /// `recovery_year` stands for.
    fn half_months(self, month: u32, recovery_year: i64) -> i64 {
        match self {
            RecoveryClass::Residential27_5 => table_half_months(month, recovery_year),
        }
    }
}

/// `amount × num / den`, half-up to the cent for either sign.
fn scale(amount: Amount, num: i64, den: i64) -> Amount {
    amount.scaled(num, den)
}

/// Mid-month convention: the allowance for a year in which the property is
/// disposed of in month `m` (1–12) is `full × (2m − 1) / 24` — through the
/// middle of the month of sale. Half-up to the cent.
pub fn prorate_mid_month(full_year: Amount, close_month: u32) -> Amount {
    let half_months = i64::from(close_month.clamp(1, 12)) * 2 - 1;
    scale(full_year, half_months, 24)
}

/// One asset's depreciation for one year.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AssetYear {
    pub label: String,
    pub recovery: RecoveryClass,
    /// `basis − land`.
    pub depreciable_basis: Amount,
    /// `YYYY-MM`.
    pub placed_in_service: String,
    /// 1 = the year placed in service; ≤ 0 = not yet in service.
    pub recovery_year: i64,
    /// The Table A-6 percentage, thousandths of a percent.
    pub percent_milli: u32,
    /// The table amount for a full year of this recovery year.
    pub full_year: Amount,
    /// The year's allowance actually taken: `full_year`, or its
    /// disposition-year fraction when the property is sold this year.
    pub allowed: Amount,
    /// Depreciation allowed through the end of this year — or through the
    /// close, in the disposition year.
    pub accumulated: Amount,
}

/// A disposition: the close's `(year, month)`.
pub type Close = (i64, u32);

fn asset_full_year(class: RecoveryClass, basis: Amount, month: u32, recovery_year: i64) -> Amount {
    let pct = i128::from(class.percent(month, recovery_year));
    let cents = i128::from(basis.cents()) * pct;
    Amount::from_cents(((cents + HUNDRED_PERCENT / 2) / HUNDRED_PERCENT) as i64)
}

/// The disposition-year allowance for recovery year `r`, closing in
/// `close_month`.
fn disposition_allowance(
    class: RecoveryClass,
    full: Amount,
    month: u32,
    r: i64,
    close_month: u32,
) -> Amount {
    if r <= 1 {
        // Placed in service and disposed of in the same year: no allowance.
        return Amount::ZERO;
    }
    let of = class.half_months(month, r);
    if of == 24 {
        return prorate_mid_month(full, close_month);
    }
    let served = (i64::from(close_month.clamp(1, 12)) * 2 - 1).min(of);
    scale(full, served, of)
}

/// One asset's depreciation for `year`, with an optional disposition. A
/// close in an earlier year than `year` leaves nothing (the asset is gone);
/// a close in a later year does not touch `year`. `None` when the
/// placed-in-service month does not parse (validation rejects that).
pub fn asset_year(asset: &DepreciableAsset, year: i64, close: Option<Close>) -> Option<AssetYear> {
    let (pis_year, month) = asset.placed_in_service_month()?;
    let basis = asset.depreciable_basis();
    let class = asset.recovery;
    let recovery_year = year - pis_year + 1;
    let close_in_year = close.filter(|(y, _)| *y == year).map(|(_, m)| m);
    let sold_before = close.is_some_and(|(y, _)| y < year);
    let full_year = if sold_before {
        Amount::ZERO
    } else {
        asset_full_year(class, basis, month, recovery_year)
    };
    let allowed = match close_in_year {
        Some(close_month) => {
            disposition_allowance(class, full_year, month, recovery_year, close_month)
        }
        None => full_year,
    };
    // Every earlier year at its full table amount (a prior-year close has
    // already ended the asset: its own year is taken through the close).
    let mut accumulated = Amount::ZERO;
    for r in 1..recovery_year {
        let y = pis_year + r - 1;
        match close {
            Some((cy, cm)) if cy == y => {
                let full = asset_full_year(class, basis, month, r);
                accumulated += disposition_allowance(class, full, month, r, cm);
                break;
            }
            _ => accumulated += asset_full_year(class, basis, month, r),
        }
    }
    if !sold_before {
        accumulated += allowed;
    }
    Some(AssetYear {
        label: asset.label.clone(),
        recovery: asset.recovery,
        depreciable_basis: basis,
        placed_in_service: format!("{pis_year:04}-{month:02}"),
        recovery_year,
        percent_milli: class.percent(month, recovery_year),
        full_year,
        allowed,
        accumulated,
    })
}

/// One worksheet's computed depreciation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WorksheetDepreciation {
    /// The worksheet's index in `schedule_e`.
    pub index: usize,
    pub property: String,
    pub assets: Vec<AssetYear>,
    /// The year's full-year table amount, summed over the assets.
    pub full_year: Amount,
    /// The year's allowance after any disposition, summed.
    pub allowed: Amount,
    /// Accumulated through the year end (or the close), summed.
    pub accumulated: Amount,
    /// A nonzero hand `depreciation` line — an OVERRIDE of the computed
    /// figure for the year's Schedule E line. `None` → the computed figure
    /// is the line.
    pub hand: Option<Amount>,
}

impl WorksheetDepreciation {
    /// The full-year line the worksheet carries: the hand override, else the
    /// computed table amount. With [`Self::sale_year_line`], the ONE place the
    /// hand-over-computed rule for the line is decided.
    pub fn full_year_line(&self) -> Amount {
        self.hand.unwrap_or(self.full_year)
    }

    /// The line in a year the rental closes in `close_month`: a hand
    /// override, read as a full-year figure, prorated mid-month; else the
    /// assets' own disposition-year allowance (which also handles the first-
    /// and final-year stubs).
    pub fn sale_year_line(&self, close_month: u32) -> Amount {
        match self.hand {
            Some(hand) => prorate_mid_month(hand, close_month),
            None => self.allowed,
        }
    }

    /// True when the hand line differs from the computed figure by more than
    /// a dollar (rounding noise below that is not worth a warning).
    pub fn override_differs(&self) -> bool {
        self.hand
            .is_some_and(|h| (h - self.full_year).abs() > OVERRIDE_TOLERANCE)
    }
}

/// The year's depreciation computed from every worksheet's assets.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct DepreciationSchedule {
    /// The year computed: the tax year, or the close's year when the rental
    /// is sold (the disposition year IS the return's year; `--sale-compare`
    /// prices a later close on stand-in parameters, and the close keeps the
    /// depreciation on the right year).
    pub year: i64,
    pub close: Option<Close>,
    /// Only the worksheets that record assets.
    pub worksheets: Vec<WorksheetDepreciation>,
}

impl DepreciationSchedule {
    /// The computed entry for worksheet `index`, if it records assets.
    pub fn worksheet(&self, index: usize) -> Option<&WorksheetDepreciation> {
        self.worksheets.iter().find(|w| w.index == index)
    }

    /// Depreciation allowed through the close (or the year end), over every
    /// worksheet with assets. `None` when no worksheet records any.
    pub fn accumulated(&self) -> Option<Amount> {
        (!self.worksheets.is_empty()).then(|| self.worksheets.iter().map(|w| w.accumulated).sum())
    }

    /// The sale's accumulated depreciation and where it came from — the ONE
    /// place the hand-over-computed rule for it is decided: a nonzero hand
    /// `accumulated_depreciation` stands; a zero one gives way to the
    /// schedule's total when any worksheet records assets.
    pub fn sale_accumulated(&self, hand: Amount) -> SaleAccumulated {
        match self.accumulated() {
            Some(computed) if hand.is_zero() => SaleAccumulated::Computed(computed),
            computed => SaleAccumulated::Hand { hand, computed },
        }
    }
}

/// The sale's accumulated depreciation, resolved
/// ([`DepreciationSchedule::sale_accumulated`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SaleAccumulated {
    /// Computed from the worksheets' assets.
    Computed(Amount),
    /// The hand figure, with the schedule's own total when assets exist.
    Hand {
        hand: Amount,
        computed: Option<Amount>,
    },
}

impl SaleAccumulated {
    pub fn amount(self) -> Amount {
        match self {
            SaleAccumulated::Computed(a) => a,
            SaleAccumulated::Hand { hand, .. } => hand,
        }
    }
}

/// Compute the year's depreciation for every worksheet that records assets.
/// The close, when the figures carry a dated `rental_sale`, is the
/// disposition month of every asset (the sale disposes of the rental whole).
pub fn schedule(tax_year: u16, figures: &HouseholdFigures) -> DepreciationSchedule {
    let close = figures
        .rental_sale
        .as_ref()
        .and_then(RentalSale::close_civil)
        .map(|(y, m, _)| (y, m));
    schedule_at(
        close.map_or(i64::from(tax_year), |(y, _)| y),
        close,
        figures,
    )
}

fn schedule_at(
    year: i64,
    close: Option<Close>,
    figures: &HouseholdFigures,
) -> DepreciationSchedule {
    let worksheets = figures
        .schedule_e
        .iter()
        .enumerate()
        .filter(|(_, w)| !w.assets.is_empty())
        .map(|(index, w)| {
            let assets: Vec<AssetYear> = w
                .assets
                .iter()
                .filter_map(|a| asset_year(a, year, close))
                .collect();
            WorksheetDepreciation {
                index,
                property: w.property.clone(),
                full_year: assets.iter().map(|a| a.full_year).sum(),
                allowed: assets.iter().map(|a| a.allowed).sum(),
                accumulated: assets.iter().map(|a| a.accumulated).sum(),
                assets,
                hand: (!w.depreciation.is_zero()).then_some(w.depreciation),
            }
        })
        .collect();
    DepreciationSchedule {
        year,
        close,
        worksheets,
    }
}

/// The figures with each asset-bearing worksheet's `depreciation` line set to
/// its computed FULL-year amount — unless a hand override sits there, which
/// stays. The sale-year proration (the engine's `rental_sale` step) then
/// takes the line to the disposition-year allowance.
pub fn apply(figures: &HouseholdFigures, schedule: &DepreciationSchedule) -> HouseholdFigures {
    let mut out = figures.clone();
    for ws in &schedule.worksheets {
        out.schedule_e[ws.index].depreciation = ws.full_year_line();
    }
    out
}

/// What a sale moved one year later carries, for `--sale-compare`: the
/// worksheets' full-year line this year (computed or hand), the sale's
/// accumulated depreciation this year, and through the later close. A
/// computed figure is COMPUTED through the moved close (the same table, one
/// more year); a hand one rolls by one more full year of the line.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LaterClose {
    pub full_year: Amount,
    /// The accumulated figure the engine uses at THIS year's close.
    pub this_year: Amount,
    pub accumulated: Amount,
}

pub fn later_close(tax_year: u16, figures: &HouseholdFigures, sale: &RentalSale) -> LaterClose {
    let now = schedule(tax_year, figures);
    let full_year: Amount = figures
        .schedule_e
        .iter()
        .enumerate()
        .map(|(i, w)| {
            now.worksheet(i)
                .map_or(w.depreciation, |c| c.full_year_line())
        })
        .sum();
    let (this_year, accumulated) = match now.sale_accumulated(sale.accumulated_depreciation) {
        SaleAccumulated::Computed(this_year) => {
            let later = schedule_at(now.year + 1, now.close.map(|(y, m)| (y + 1, m)), figures);
            (this_year, later.accumulated().unwrap_or(Amount::ZERO))
        }
        SaleAccumulated::Hand { hand, .. } => (hand, hand + full_year),
    };
    LaterClose {
        full_year,
        this_year,
        accumulated,
    }
}

/// `"3.636%"` from thousandths of a percent.
pub fn percent_label(milli: u32) -> String {
    format!("{}.{:03}%", milli / 1000, milli % 1000)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn asset(basis: i64, pis: &str) -> DepreciableAsset {
        DepreciableAsset {
            label: "building".into(),
            basis: Amount::from_dollars(basis),
            placed_in_service: pis.into(),
            ..DepreciableAsset::default()
        }
    }

    fn year_of(a: &DepreciableAsset, year: i64, close: Option<Close>) -> AssetYear {
        asset_year(a, year, close).unwrap()
    }

    /// Pub 946 Table A-6 as published, the rows the formula cannot round on
    /// its own: year 1, the alternating years, and the final stubs.
    #[test]
    fn the_table_matches_pub_946_a6() {
        // Year 1, every month.
        let year1 = [
            3.485, 3.182, 2.879, 2.576, 2.273, 1.970, 1.667, 1.364, 1.061, 0.758, 0.455, 0.152,
        ];
        for (i, pct) in year1.iter().enumerate() {
            assert_eq!(table_a6(i as u32 + 1, 1), (pct * 1000.0_f64).round() as u32);
        }
        // Years 2–9: 3.636 for every month.
        for m in 1..=12 {
            for r in 2..=9 {
                assert_eq!(table_a6(m, r), 3636, "month {m} year {r}");
            }
        }
        // Year 10: 3.637 Jan–Jun, 3.636 Jul–Dec; year 11 the reverse.
        assert_eq!(table_a6(1, 10), 3637);
        assert_eq!(table_a6(6, 10), 3637);
        assert_eq!(table_a6(7, 10), 3636);
        assert_eq!(table_a6(1, 11), 3636);
        assert_eq!(table_a6(12, 11), 3637);
        // Year 28 and 29.
        assert_eq!(table_a6(1, 28), 1970);
        assert_eq!(table_a6(6, 28), 3485);
        assert_eq!(table_a6(7, 28), 3636);
        assert_eq!(table_a6(6, 29), 0);
        assert_eq!(table_a6(7, 29), 152);
        assert_eq!(table_a6(12, 29), 1667);
        assert_eq!(table_a6(12, 30), 0);
        assert_eq!(table_a6(3, 0), 0);
    }

    /// Every column recovers exactly 100%, and each cell is within the
    /// table's rounding of the straight-line, mid-month formula.
    #[test]
    fn every_column_sums_to_one_hundred_percent_and_tracks_the_formula() {
        for m in 1..=12u32 {
            let total: u32 = (1..=29).map(|r| table_a6(m, r)).sum();
            assert_eq!(total, 100_000, "month {m}");
            for r in 1..=29 {
                let exact = table_half_months(m, r) as f64 / 660.0 * 100_000.0;
                let diff = (f64::from(table_a6(m, r)) - exact).abs();
                assert!(
                    diff <= 1.0,
                    "month {m} year {r}: {} vs {exact}",
                    table_a6(m, r)
                );
            }
        }
    }

    #[test]
    fn the_first_year_is_the_months_after_mid_month() {
        // $100,000 building placed in service in March: 2.879%.
        let a = asset(100_000, "2026-03");
        let y = year_of(&a, 2026, None);
        assert_eq!(y.recovery_year, 1);
        assert_eq!(y.allowed, Amount::from_dollars(2_879));
        assert_eq!(y.accumulated, Amount::from_dollars(2_879));
        // September: 1.061%; December: 0.152%.
        assert_eq!(
            year_of(&asset(100_000, "2026-09"), 2026, None).allowed,
            Amount::from_dollars(1_061)
        );
        assert_eq!(
            year_of(&asset(100_000, "2026-12-15"), 2026, None).allowed,
            Amount::from_dollars(152)
        );
        // Not yet in service.
        let early = year_of(&a, 2025, None);
        assert_eq!(early.allowed, Amount::ZERO);
        assert_eq!(early.accumulated, Amount::ZERO);
    }

    #[test]
    fn full_years_and_the_accumulated_total_follow_the_table() {
        // $200,000 placed in service June 2019: 2026 is recovery year 8.
        let a = asset(200_000, "2019-06");
        let y = year_of(&a, 2026, None);
        assert_eq!(y.recovery_year, 8);
        assert_eq!(y.percent_milli, 3636);
        assert_eq!(y.allowed, Amount::from_dollars(7_272));
        // 1.970% + 7 × 3.636% = 27.422% of 200k.
        assert_eq!(y.accumulated, Amount::from_dollars(54_844));
        // Year 10 (2028) is a 3.637% year for a June start.
        assert_eq!(year_of(&a, 2028, None).allowed, Amount::from_cents(727_400));
    }

    #[test]
    fn land_is_never_depreciated() {
        let mut a = asset(250_000, "2026-01");
        a.land = Amount::from_dollars(50_000);
        let y = year_of(&a, 2026, None);
        assert_eq!(y.depreciable_basis, Amount::from_dollars(200_000));
        assert_eq!(y.allowed, Amount::from_dollars(6_970)); // 3.485%
    }

    #[test]
    fn the_recovery_period_ends_and_the_total_is_the_basis() {
        // A July start runs into year 29.
        let a = asset(100_000, "2000-07");
        assert_eq!(year_of(&a, 2028, None).recovery_year, 29);
        assert_eq!(year_of(&a, 2028, None).allowed, Amount::from_dollars(152));
        assert_eq!(
            year_of(&a, 2028, None).accumulated,
            Amount::from_dollars(100_000)
        );
        assert_eq!(year_of(&a, 2029, None).allowed, Amount::ZERO);
        assert_eq!(
            year_of(&a, 2029, None).accumulated,
            Amount::from_dollars(100_000)
        );
    }

    #[test]
    fn the_disposition_year_runs_to_the_middle_of_the_closing_month() {
        // $200,000 placed in service June 2019, sold October 2026: 19 of 24
        // half-months of the 3.636% year.
        let a = asset(200_000, "2019-06");
        let y = year_of(&a, 2026, Some((2026, 10)));
        assert_eq!(y.full_year, Amount::from_dollars(7_272));
        assert_eq!(y.allowed, Amount::from_dollars(5_757)); // 7,272 × 19/24
        assert_eq!(y.allowed, prorate_mid_month(y.full_year, 10));
        // Accumulated through the close: 6 prior years + the stub.
        assert_eq!(
            y.accumulated,
            Amount::from_dollars(3_940 + 6 * 7_272 + 5_757)
        );
        // A January close keeps half a month.
        assert_eq!(
            year_of(&a, 2026, Some((2026, 1))).allowed,
            Amount::from_dollars(303) // 7,272 / 24
        );
        // Sold the year before: nothing this year, the total frozen at the close.
        let gone = year_of(&a, 2027, Some((2026, 10)));
        assert_eq!(gone.allowed, Amount::ZERO);
        assert_eq!(gone.accumulated, y.accumulated);
        // A close in a later year leaves this year whole.
        assert_eq!(
            year_of(&a, 2026, Some((2027, 3))).allowed,
            Amount::from_dollars(7_272)
        );
    }

    #[test]
    fn placed_in_service_and_sold_the_same_year_takes_nothing() {
        let a = asset(100_000, "2026-02");
        let y = year_of(&a, 2026, Some((2026, 11)));
        assert_eq!(y.allowed, Amount::ZERO);
        assert_eq!(y.accumulated, Amount::ZERO);
    }

    #[test]
    fn a_disposition_in_the_final_stub_year_uses_the_stub() {
        // January 2000 start: year 28 (2027) is 13 half-months (1.970%).
        let a = asset(100_000, "2000-01");
        assert_eq!(table_half_months(1, 28), 13);
        // Sold in March: 5 of the stub's 13 half-months.
        let y = year_of(&a, 2027, Some((2027, 3)));
        assert_eq!(y.allowed, scale(Amount::from_dollars(1_970), 5, 13));
        // Sold in December, after recovery ended mid-July: the whole stub.
        assert_eq!(
            year_of(&a, 2027, Some((2027, 12))).allowed,
            Amount::from_dollars(1_970)
        );
        assert_eq!(
            year_of(&a, 2027, Some((2027, 12))).accumulated,
            Amount::from_dollars(100_000)
        );
    }

    #[test]
    fn prorate_mid_month_rounds_half_up() {
        assert_eq!(
            prorate_mid_month(Amount::from_dollars(12_000), 1),
            Amount::from_dollars(500)
        );
        assert_eq!(
            prorate_mid_month(Amount::from_dollars(12_000), 12),
            Amount::from_dollars(11_500)
        );
        assert_eq!(
            prorate_mid_month(Amount::from_cents(100), 1),
            Amount::from_cents(4)
        );
    }

    fn figures(accumulated: &str, close: &str) -> HouseholdFigures {
        serde_json::from_str(&format!(
            r#"{{ "rental_disposed": true,
                  "schedule_e": [ {{ "property": "unit", "rents": "24000", "assets": [
                    {{ "label": "building", "basis": "250000", "land": "50000",
                       "placed_in_service": "2019-06" }},
                    {{ "label": "roof", "basis": "27500", "placed_in_service": "2023-04" }} ] }} ],
                  "rental_sale": {{ "sale_price": "300000", "cost_basis": "277500",
                                    "accumulated_depreciation": "{accumulated}"{close} }} }}"#
        ))
        .unwrap()
    }

    /// `--sale-compare`'s later close: with the accumulated figure computed,
    /// the moved sale carries the schedule's total through the close a year
    /// later — not this year's total plus a full year.
    #[test]
    fn a_later_close_accumulates_through_the_moved_close() {
        let f = figures("0", r#", "close_date": "2026-10-15""#);
        let sale = f.rental_sale.clone().unwrap();
        let later = later_close(2026, &f, &sale);
        // 2026 full-year line: 7,272.00 + 999.90.
        assert_eq!(later.full_year, Amount::from_cents(827_190));
        // Through 2027-10: building 3,940 + 7 × 7,272 + 7,272 × 19/24
        // (5,757) = 60,601.00; roof 708.40 + 3 × 999.90 + 791.59 = 4,499.69.
        assert_eq!(later.accumulated, Amount::from_cents(6_510_069));
        assert_eq!(later.this_year, Amount::from_cents(5_682_879));
        // A hand accumulated figure rolls by one more full year, as before.
        let f = figures("40000", r#", "close_date": "2026-10-15""#);
        let sale = f.rental_sale.clone().unwrap();
        assert_eq!(
            later_close(2026, &f, &sale).accumulated,
            Amount::from_cents(4_827_190)
        );
        // Undated: through the end of the following year.
        let f = figures("0", "");
        let sale = f.rental_sale.clone().unwrap();
        let s = schedule(2026, &f);
        assert_eq!(s.year, 2026);
        assert_eq!(s.close, None);
        assert_eq!(
            later_close(2026, &f, &sale).accumulated,
            s.accumulated().unwrap() + Amount::from_cents(827_190)
        );
    }

    /// The schedule's year follows the close: a sale priced a year later on
    /// stand-in parameters still depreciates the close's own year.
    #[test]
    fn the_schedule_year_is_the_close_year() {
        let f = figures("0", r#", "close_date": "2027-03-01""#);
        let s = schedule(2026, &f);
        assert_eq!(s.year, 2027);
        assert_eq!(s.close, Some((2027, 3)));
        // Building year 9 (3.636%): 7,272 × 5/24 = 1,515.00.
        assert_eq!(
            s.worksheets[0].assets[0].allowed,
            Amount::from_dollars(1_515)
        );
    }

    #[test]
    fn percent_labels() {
        assert_eq!(percent_label(3636), "3.636%");
        assert_eq!(percent_label(152), "0.152%");
    }
}
