//! The cash-reserves analysis — the first rung of the money-optimizer ladder:
//! is the **emergency fund** funded (months of essential spending covered), and
//! is any **idle cash** earning nothing that a HYSA would pay for? Pure and
//! offline-tested (the engine house rule); `tax next` turns the results into
//! actions. Inputs are the scenario's `savings` block plus, when a spending
//! capture exists, the burn rate derived from it (`crate::spending`).
//!
//! **Which burn rate.** A hand `monthly_essential_spend` whose `sources`
//! ledger entry still describes it (recorded with `tax note figure`) wins —
//! the owner said what a month of essentials costs and why. Otherwise a
//! derived burn rate wins over an untrailed hand figure, and the hand
//! figure is used only when nothing was derived ([`BurnSource`]).

use super::amount::Amount;
use super::scenario::Savings;

/// The scenario path the burn rate lives at (its `sources` ledger key).
pub const BURN_PATH: &str = "savings.monthly_essential_spend";

/// Months of essential spending the **robo tier** holds beyond the emergency
/// floor: the lower-risk, robo-advised slice of a deployable surplus, ahead
/// of anything higher-risk or the debt paydown. Policy, not law — 6 months
/// sits between the HYSA floor (instant, no market risk) and money meant for
/// a long hold.
pub const ROBO_TIER_MONTHS: i64 = 6;

/// A burn rate derived from a transactions feed (`crate::spending`), with
/// the window it averages and what it set aside. Pure data, so the
/// analysis stays offline-testable.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DerivedBurn {
    /// Essential spending per month (essential plus unclassified outflows).
    pub monthly_essential: Amount,
    /// Discretionary spending per month (reported, not in the floor).
    pub monthly_discretionary: Amount,
    /// Outflows no rule classified, per month — already inside
    /// `monthly_essential` (the conservative reading for a safety floor).
    pub monthly_unclassified: Amount,
    /// Credit-card payoffs per month — excluded (a payoff moves a balance;
    /// the card's own purchases are the spending, and this feed cannot see
    /// them).
    pub monthly_card_payoffs: Amount,
    /// Complete calendar months averaged, and their first and last days.
    pub months: u32,
    pub from: String,
    pub to: String,
    /// The provider CLIs whose captures fed it.
    pub providers: Vec<String>,
    /// The oldest contributing capture's date.
    pub as_of: String,
}

/// Where the analysis's burn rate came from.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BurnSource {
    /// A hand figure with a live `sources` trail — wins over a derived rate.
    HandSourced,
    /// Derived from captured transactions.
    Derived(DerivedBurn),
    /// A hand figure with no trail, and nothing derived to replace it.
    Hand,
    /// No burn rate at all.
    None,
}

impl BurnSource {
    /// The stable machine tag (`hand_sourced`, `derived`, `hand`, `none`).
    pub fn id(&self) -> &'static str {
        match self {
            BurnSource::HandSourced => "hand_sourced",
            BurnSource::Derived(_) => "derived",
            BurnSource::Hand => "hand",
            BurnSource::None => "none",
        }
    }

    /// One clause naming where the burn rate came from, for the digest.
    pub fn describe(&self) -> String {
        match self {
            BurnSource::HandSourced => "hand-entered with a recorded source".into(),
            BurnSource::Derived(d) => format!(
                "derived from {} month(s) of {} transactions, {} to {}",
                d.months,
                d.providers.join(" + "),
                d.from,
                d.to
            ),
            BurnSource::Hand => "hand-entered with no recorded source".into(),
            BurnSource::None => "not known".into(),
        }
    }
}

/// Pick the burn rate per the module rule: a trailed hand figure, else a
/// derived rate, else an untrailed hand figure. `hand_trailed` says the
/// scenario's `sources` entry for [`BURN_PATH`] holds the live value.
pub fn choose_burn(
    hand: Amount,
    hand_trailed: bool,
    derived: Option<&DerivedBurn>,
) -> (Amount, BurnSource) {
    if hand.is_positive() && hand_trailed {
        return (hand, BurnSource::HandSourced);
    }
    if let Some(d) = derived.filter(|d| d.monthly_essential.is_positive()) {
        return (d.monthly_essential, BurnSource::Derived(d.clone()));
    }
    if hand.is_positive() {
        (hand, BurnSource::Hand)
    } else {
        (Amount::ZERO, BurnSource::None)
    }
}

/// The robo tier: up to [`ROBO_TIER_MONTHS`] of essential spending out of a
/// deployable surplus. Zero without a burn rate.
pub fn robo_slice(deployable: Amount, monthly: Amount) -> Amount {
    if !monthly.is_positive() || !deployable.is_positive() {
        return Amount::ZERO;
    }
    deployable.min(Amount::from_cents(monthly.cents() * ROBO_TIER_MONTHS))
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SavingsAnalysis {
    /// Months of essential spending the cash on hand covers, in TENTHS of a
    /// month (37 = 3.7 months) — integer math end to end, rendered as one
    /// decimal. `None` when no burn rate was entered (nothing to divide by).
    pub months_covered_tenths: Option<i64>,
    pub months_target: u8,
    /// `monthly_essential_spend × months_target`.
    pub target_cash: Amount,
    /// How far cash on hand falls short of the target (zero when funded).
    pub shortfall: Amount,
    /// The burn rate the months figure divides by, carried so consumers format
    /// the owning module's number instead of re-deriving it.
    pub monthly_essential_spend: Amount,
    /// Cash beyond the emergency target — the deployable slice the risk-tier /
    /// paydown decisions are actually about. Zero when the target isn't met,
    /// when no burn rate was entered (a $0 target would call everything
    /// "excess"), or when the surplus is under ONE month of spending (a
    /// near-target reserve is noise, not a deployable balance).
    pub excess_cash: Amount,
    /// The idle slice, when there is one.
    pub idle_cash: Amount,
    /// What the idle slice would earn per year at the HYSA's APY — `None` when
    /// no APY was entered (the move can't be priced).
    pub idle_annual_yield: Option<Amount>,
    /// The owner's April-payment earmark (`savings.tax_earmarked`), carried
    /// through for the tax-reserve rung — a designation (canonically an
    /// invested account), not a slice of `cash_on_hand`.
    pub tax_earmarked: Amount,
    /// The tax reserve's balance beyond the April claim that backs the
    /// emergency reserve ([`emergency_overflow`]) — already inside the
    /// months covered, the shortfall and `excess_cash`; zero unless the
    /// reserve's designations say `overflow_to_emergency`.
    pub emergency_overflow: Amount,
    /// The tax reserve is spendable cash that backs the emergency reserve
    /// past the April claim (its designations say `overflow_to_emergency`),
    /// rather than an account kept invested until the payment is due.
    pub earmark_overflows: bool,
    /// Where `monthly_essential_spend` came from ([`choose_burn`]).
    pub burn_source: BurnSource,
    /// The scenario's own `monthly_essential_spend` — equal to the figure
    /// used unless a derived rate replaced an untrailed hand figure, in
    /// which case consumers can name the figure it shadowed.
    pub hand_monthly: Amount,
}

/// Analyze the cash picture from the scenario alone (no derived burn rate).
#[cfg(test)]
pub fn analyze(s: &Savings) -> SavingsAnalysis {
    analyze_with(s, false, None, Amount::ZERO)
}

/// Analyze the cash picture. `hand_trailed` and `derived` choose the burn
/// rate ([`choose_burn`]). `overflow` is the tax reserve's balance beyond
/// the April claim that backs the emergency reserve
/// ([`emergency_overflow`]): the emergency cash is `cash_on_hand +
/// overflow`. The APY arrives already typed + range-checked by the scenario,
/// so pricing is a plain multiply.
pub fn analyze_with(
    s: &Savings,
    hand_trailed: bool,
    derived: Option<&DerivedBurn>,
    overflow: Amount,
) -> SavingsAnalysis {
    let (monthly, burn_source) = choose_burn(s.monthly_essential_spend, hand_trailed, derived);
    let emergency = s.cash_on_hand + overflow;
    let months_covered_tenths = if monthly.is_positive() {
        Some(emergency.cents() * 10 / monthly.cents())
    } else {
        None
    };
    let target_cash = Amount::from_cents(monthly.cents() * i64::from(s.emergency_months_target));
    let shortfall = (target_cash - emergency).clamp_low();
    let idle_annual_yield = s.hysa_apy.map(|apy| apy.apply(s.idle_cash));
    // Deployable surplus: only meaningful with a real target (a burn rate was
    // entered), and only when it clears a full month of spending.
    let raw_excess = (emergency - target_cash).clamp_low();
    let excess_cash = if monthly.is_positive() && raw_excess >= monthly {
        raw_excess
    } else {
        Amount::ZERO
    };

    SavingsAnalysis {
        months_covered_tenths,
        months_target: s.emergency_months_target,
        target_cash,
        shortfall,
        monthly_essential_spend: monthly,
        excess_cash,
        idle_cash: s.idle_cash,
        idle_annual_yield,
        tax_earmarked: s.tax_earmarked,
        emergency_overflow: overflow,
        earmark_overflows: s.earmark_overflows(),
        burn_source,
        hand_monthly: s.monthly_essential_spend,
    }
}

/// The **tax reserve**: the projected balance due at filing is a real claim on
/// future cash, offset by whatever the owner has already earmarked for it.
/// `None` when nothing is projected due (a refund is not a claim). Pure
/// arithmetic; the digest turns it into a rung.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TaxReserve {
    /// The federal balance due, clamped at zero — a projected refund neither
    /// claims cash nor offsets the state's claim (it arrives on its own
    /// schedule, not at the April payment).
    pub federal_due: Amount,
    /// The MA balance due, clamped likewise (zero when no MA layer).
    pub ma_due: Amount,
    /// `federal_due + ma_due` — the whole April claim.
    pub projected_due: Amount,
    /// The owner's earmarked designation (`savings.tax_earmarked`).
    pub earmarked: Amount,
    /// `projected_due − earmarked`, never negative — the slice no designation
    /// covers, i.e. what still needs a parking place.
    pub uncovered: Amount,
}

impl TaxReserve {
    /// Net a deployable cash surplus against the uncovered April claim —
    /// money the tax bill already claims is not deployable. The ONE home for
    /// that subtraction, so the digest's number and any DTO consumer's can
    /// never diverge.
    pub fn net_deployable(&self, excess_cash: Amount) -> Amount {
        (excess_cash - self.uncovered).clamp_low()
    }
}

/// Compute the reserve from the projected balances and the earmark. Each
/// balance is clamped at zero separately — refunds do not offset the other
/// jurisdiction's claim.
pub fn tax_reserve(
    federal_balance: Amount,
    ma_balance: Option<Amount>,
    earmarked: Amount,
) -> Option<TaxReserve> {
    let federal_due = federal_balance.clamp_low();
    let ma_due = ma_balance.unwrap_or(Amount::ZERO).clamp_low();
    let projected_due = federal_due + ma_due;
    projected_due.is_positive().then(|| TaxReserve {
        federal_due,
        ma_due,
        projected_due,
        earmarked,
        uncovered: (projected_due - earmarked).clamp_low(),
    })
}

/// The tax reserve's balance beyond the April claim — `max(0, earmarked −
/// projected_due)`, the whole earmark when nothing is due — when the owner
/// says it backs the emergency reserve (`overflows`: the reserve's
/// designations carry `overflow_to_emergency`); zero otherwise. The ONE
/// home for that netting. The overflow only exists when the earmark covers
/// the whole claim, so the reserve's `uncovered` is then zero and
/// [`TaxReserve::net_deployable`] subtracts nothing: the overflow reaches
/// the deployable surplus once, through the emergency cash, and never
/// twice.
pub fn emergency_overflow(
    reserve: Option<&TaxReserve>,
    earmarked: Amount,
    overflows: bool,
) -> Amount {
    if !overflows {
        return Amount::ZERO;
    }
    match reserve {
        Some(r) => (r.earmarked - r.projected_due).clamp_low(),
        None => earmarked.clamp_low(),
    }
}

/// Render tenths-of-a-month as `3.7`.
pub fn months_str(tenths: i64) -> String {
    format!("{}.{}", tenths / 10, tenths % 10)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn savings(json: &str) -> Savings {
        serde_json::from_str(json).expect("savings block parses")
    }

    #[test]
    fn months_covered_and_the_shortfall_come_from_the_burn_rate() {
        // $18,500 cash / $5,000 a month = 3.7 months; the 6-month target is
        // $30,000, so the fund is $11,500 short.
        let a = analyze(&savings(
            r#"{ "cash_on_hand": "18500", "monthly_essential_spend": "5000" }"#,
        ));
        assert_eq!(a.months_covered_tenths, Some(37));
        assert_eq!(months_str(37), "3.7");
        assert_eq!(a.months_target, 6); // the default
        assert_eq!(a.target_cash, Amount::from_dollars(30_000));
        assert_eq!(a.shortfall, Amount::from_dollars(11_500));
    }

    #[test]
    fn a_funded_target_has_no_shortfall_and_no_burn_rate_no_months() {
        let funded = analyze(&savings(
            r#"{ "cash_on_hand": "40000", "monthly_essential_spend": "5000",
                  "emergency_months_target": 3 }"#,
        ));
        assert_eq!(funded.shortfall, Amount::ZERO);
        assert_eq!(funded.months_covered_tenths, Some(80));
        // No burn rate entered → months can't be computed, and the target is $0.
        let unknown = analyze(&savings(r#"{ "cash_on_hand": "40000" }"#));
        assert_eq!(unknown.months_covered_tenths, None);
        assert_eq!(unknown.shortfall, Amount::ZERO);
    }

    #[test]
    fn excess_cash_needs_a_real_target_and_a_full_month_of_surplus() {
        // $38,000 vs a $30,000 target = $8,000 excess (> one $5,000 month).
        let deployable = analyze(&savings(
            r#"{ "cash_on_hand": "38000", "monthly_essential_spend": "5000" }"#,
        ));
        assert_eq!(deployable.excess_cash, Amount::from_dollars(8_000));
        // $33,000 is only $3,000 over — under a month → not called deployable.
        let near = analyze(&savings(
            r#"{ "cash_on_hand": "33000", "monthly_essential_spend": "5000" }"#,
        ));
        assert_eq!(near.excess_cash, Amount::ZERO);
        // No burn rate → a $0 target would call everything excess → zero.
        let no_rate = analyze(&savings(r#"{ "cash_on_hand": "38000" }"#));
        assert_eq!(no_rate.excess_cash, Amount::ZERO);
    }

    #[test]
    fn the_tax_reserve_nets_the_earmark_against_the_projected_due() {
        let amt = |s: &str| Amount::parse(s).unwrap();
        // No earmark: the whole claim is uncovered.
        let r = tax_reserve(amt("40000"), None, Amount::ZERO).unwrap();
        assert_eq!(r.projected_due, amt("40000"));
        assert_eq!(r.uncovered, amt("40000"));
        // Partially earmarked: the remainder is uncovered.
        let r = tax_reserve(amt("40000"), Some(amt("3000")), amt("30000")).unwrap();
        assert_eq!(r.projected_due, amt("43000"));
        assert_eq!(r.uncovered, amt("13000"));
        // Fully covered (earmark ≥ due): uncovered is zero, never negative.
        let r = tax_reserve(amt("40000"), Some(amt("3000")), amt("101000")).unwrap();
        assert_eq!(r.uncovered, Amount::ZERO);
        assert_eq!(r.earmarked, amt("101000"));
        // A federal REFUND is not a claim and does not offset the MA due.
        let r = tax_reserve(amt("-5000"), Some(amt("3000")), Amount::ZERO).unwrap();
        assert_eq!(r.federal_due, Amount::ZERO);
        assert_eq!(r.projected_due, amt("3000"));
        // Nothing due anywhere → no reserve at all.
        assert_eq!(
            tax_reserve(amt("-5000"), Some(amt("-1")), amt("101000")),
            None
        );
        assert_eq!(tax_reserve(Amount::ZERO, None, Amount::ZERO), None);
    }

    #[test]
    fn the_earmark_rides_the_analysis_and_may_exceed_cash() {
        // The earmark is a designation (an invested account), so it legally
        // exceeds cash_on_hand — carried through untouched.
        let a = analyze(&savings(
            r#"{ "cash_on_hand": "20000", "monthly_essential_spend": "5000",
                  "tax_earmarked": "101000" }"#,
        ));
        assert_eq!(a.tax_earmarked, Amount::from_dollars(101_000));
        // Absent → zero.
        let a = analyze(&savings(r#"{ "cash_on_hand": "20000" }"#));
        assert_eq!(a.tax_earmarked, Amount::ZERO);
    }

    fn derived(monthly: i64) -> DerivedBurn {
        DerivedBurn {
            monthly_essential: Amount::from_dollars(monthly),
            monthly_discretionary: Amount::from_dollars(1_000),
            monthly_unclassified: Amount::ZERO,
            monthly_card_payoffs: Amount::ZERO,
            months: 6,
            from: "2026-03-01".into(),
            to: "2026-08-31".into(),
            providers: vec!["sfi".into()],
            as_of: "2026-09-15".into(),
        }
    }

    #[test]
    fn a_trailed_hand_figure_beats_a_derived_rate_which_beats_an_untrailed_one() {
        let d = derived(4_000);
        let s = savings(r#"{ "cash_on_hand": "24000", "monthly_essential_spend": "6000" }"#);
        // Trailed hand figure wins.
        let a = analyze_with(&s, true, Some(&d), Amount::ZERO);
        assert_eq!(a.monthly_essential_spend, Amount::from_dollars(6_000));
        assert_eq!(a.burn_source, BurnSource::HandSourced);
        // Untrailed: the derived rate replaces it, and the shadowed hand
        // figure is carried for the consumer to name.
        let a = analyze_with(&s, false, Some(&d), Amount::ZERO);
        assert_eq!(a.monthly_essential_spend, Amount::from_dollars(4_000));
        assert_eq!(a.burn_source.id(), "derived");
        assert_eq!(a.hand_monthly, Amount::from_dollars(6_000));
        assert_eq!(a.months_covered_tenths, Some(60));
        // No derived rate: the untrailed hand figure stands.
        let a = analyze_with(&s, false, None, Amount::ZERO);
        assert_eq!(a.burn_source, BurnSource::Hand);
        assert_eq!(a.monthly_essential_spend, Amount::from_dollars(6_000));
        // No hand figure, a derived one: derived. Neither: none.
        let bare = savings(r#"{ "cash_on_hand": "24000" }"#);
        assert_eq!(
            analyze_with(&bare, false, Some(&d), Amount::ZERO)
                .burn_source
                .id(),
            "derived"
        );
        assert_eq!(
            analyze_with(&bare, false, None, Amount::ZERO).burn_source,
            BurnSource::None
        );
        // A zero derived rate is no rate.
        assert_eq!(
            analyze_with(&bare, false, Some(&derived(0)), Amount::ZERO).burn_source,
            BurnSource::None
        );
    }

    #[test]
    fn the_robo_tier_is_capped_at_its_months_of_spending() {
        let m = Amount::from_dollars(5_000);
        assert_eq!(
            robo_slice(Amount::from_dollars(10_000), m),
            Amount::from_dollars(10_000)
        );
        assert_eq!(
            robo_slice(Amount::from_dollars(100_000), m),
            Amount::from_dollars(5_000 * ROBO_TIER_MONTHS)
        );
        assert_eq!(
            robo_slice(Amount::from_dollars(100_000), Amount::ZERO),
            Amount::ZERO
        );
        assert_eq!(robo_slice(Amount::ZERO, m), Amount::ZERO);
    }

    #[test]
    fn idle_cash_is_priced_only_when_an_apy_is_given() {
        // $12,000 idle at 4% ≈ $480/yr.
        let priced = analyze(&savings(
            r#"{ "cash_on_hand": "20000", "idle_cash": "12000", "hysa_apy": "0.04" }"#,
        ));
        assert_eq!(priced.idle_annual_yield, Some(Amount::from_dollars(480)));
        let unpriced = analyze(&savings(
            r#"{ "cash_on_hand": "20000", "idle_cash": "12000" }"#,
        ));
        assert_eq!(unpriced.idle_annual_yield, None);
        assert_eq!(unpriced.idle_cash, Amount::from_dollars(12_000));
    }

    /// The reserve, the overflow and the cash picture for a dummy household:
    /// 10,000 cash on hand, 1,000 a month (a 6,000 target), an earmark
    /// flagged to overflow, and a projected April claim.
    fn with_overflow(earmarked: &str, due: i64) -> (Option<TaxReserve>, SavingsAnalysis) {
        let s = savings(&format!(
            r#"{{ "cash_on_hand": "10000", "monthly_essential_spend": "1000",
                  "tax_earmarked": "{earmarked}", "accounts": [
                  {{ "provider": "wfr", "account": "TEST-3", "role": "tax_reserve",
                     "overflow_to_emergency": true }} ] }}"#
        ));
        let reserve = tax_reserve(Amount::from_dollars(due), None, s.tax_earmarked);
        let overflow = emergency_overflow(reserve.as_ref(), s.tax_earmarked, s.earmark_overflows());
        (reserve, analyze_with(&s, false, None, overflow))
    }

    #[test]
    fn an_earmark_below_the_claim_lends_the_emergency_reserve_nothing() {
        let (reserve, a) = with_overflow("3000", 5000);
        let r = reserve.unwrap();
        assert_eq!(a.emergency_overflow, Amount::ZERO);
        assert_eq!(a.months_covered_tenths, Some(100));
        assert_eq!(a.excess_cash, Amount::from_dollars(4000));
        // The 2,000 the earmark leaves uncovered comes out of the surplus.
        assert_eq!(r.uncovered, Amount::from_dollars(2000));
        assert_eq!(r.net_deployable(a.excess_cash), Amount::from_dollars(2000));
    }

    #[test]
    fn an_earmark_above_the_claim_lifts_the_emergency_figure_once() {
        let (reserve, a) = with_overflow("8000", 5000);
        let r = reserve.unwrap();
        // 3,000 beyond the claim backs the emergency reserve.
        assert_eq!(a.emergency_overflow, Amount::from_dollars(3000));
        assert_eq!(a.months_covered_tenths, Some(130));
        assert_eq!(a.excess_cash, Amount::from_dollars(7000));
        // The claim is covered, so nothing more is netted: the overflow
        // reaches the deployable surplus exactly once.
        assert_eq!(r.uncovered, Amount::ZERO);
        assert_eq!(r.net_deployable(a.excess_cash), Amount::from_dollars(7000));
        // Unflagged, the same earmark lends nothing.
        assert_eq!(
            emergency_overflow(Some(&r), r.earmarked, false),
            Amount::ZERO
        );
        // With nothing due, the whole flagged earmark backs the reserve.
        assert_eq!(
            emergency_overflow(None, Amount::from_dollars(8000), true),
            Amount::from_dollars(8000)
        );
    }

    #[test]
    fn the_overflow_closes_a_shortfall_it_covers() {
        let s = savings(
            r#"{ "cash_on_hand": "4000", "monthly_essential_spend": "1000",
                  "tax_earmarked": "7000", "accounts": [
                  { "provider": "wfr", "account": "TEST-3", "role": "tax_reserve",
                    "overflow_to_emergency": true } ] }"#,
        );
        let reserve = tax_reserve(Amount::from_dollars(5000), None, s.tax_earmarked);
        let overflow = emergency_overflow(reserve.as_ref(), s.tax_earmarked, s.earmark_overflows());
        let a = analyze_with(&s, false, None, overflow);
        // 4,000 + 2,000 overflow against a 6,000 target: funded, no surplus.
        assert_eq!(a.shortfall, Amount::ZERO);
        assert_eq!(a.excess_cash, Amount::ZERO);
        assert_eq!(analyze(&s).shortfall, Amount::from_dollars(2000));
    }
}
