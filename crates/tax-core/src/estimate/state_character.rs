//! The **state layer for distribution characters**: which part of a fund's
//! distribution dollar a resident of a given state pays state income tax on.
//!
//! Two federal-character shares change at the state line:
//!
//! - **Interest on U.S. government obligations** is exempt from state income
//!   tax (31 U.S.C. § 3124), and a fund's dividends keep the exemption to the
//!   extent the fund earned them on such obligations. Some states pass that
//!   through only when the fund held at least 50% of its assets in U.S.
//!   obligations at the close of every quarter (CA, CT, NY); others need only
//!   the fund's year-end notice (MA).
//! - **Exempt-interest dividends** (box 12) are federally exempt, but a state
//!   generally exempts only the share earned on its OWN obligations and taxes
//!   the rest. California passes even that through only from a fund that held
//!   at least 50% of its assets in California obligations.
//!
//! Everything else in the distribution (ordinary, qualified, capital-gain
//! distributions) is state-taxable, and return of capital is not income now.
//! A state with no individual income tax taxes none of it. The one
//! exception read here is box by box only ([`box_shares`]): Massachusetts
//! deducts the part of a fund's capital gain dividends its notice
//! attributes to gain on Massachusetts obligations (M.G.L. c. 62
//! § 2(a)(2)(J)). The whole-distribution split ([`shares`]) does not take
//! it out.
//!
//! The fund-side figures are the issuer's, carried in
//! [`super::fund_catalog::StateData`]; the state-side rules are in
//! [`STATE_RULES`], each with its citation. A taxing state not in that table
//! has no rule here, and the caller names it rather than guessing. Pure: no
//! store, no clock.

use super::fund_catalog::FundEntry;

/// How a state treats a fund's dividends earned on U.S. obligations.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UsObligationRule {
    /// Exempt to the extent the fund reports, with no asset test.
    PassThrough,
    /// Exempt only when at least 50% of the fund's assets were U.S.
    /// obligations at the close of each quarter.
    QuarterlyAssetTest,
}

/// How a state treats the share of exempt-interest dividends earned on its
/// own obligations. The share earned on other states' obligations is taxable
/// under every rule here.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InStateMuniRule {
    /// Exempt to the extent the fund reports.
    PassThrough,
    /// Exempt only from a fund that met the state's own asset threshold
    /// ([`super::fund_catalog::StateData::muni_threshold_states`]).
    FundThreshold,
}

/// One income-taxing state's distribution rules.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct StateRule {
    pub code: &'static str,
    pub us_obligations: UsObligationRule,
    pub in_state_muni: InStateMuniRule,
    /// The statute or regulation each rule rests on.
    pub citation: &'static str,
}

/// The income-taxing states whose distribution rules are modeled. Tax year
/// 2026; re-check each year (the predecessor's AGENTS.md "Yearly-update discipline").
pub const STATE_RULES: &[StateRule] = &[
    StateRule {
        code: "MA",
        us_obligations: UsObligationRule::PassThrough,
        in_state_muni: InStateMuniRule::PassThrough,
        citation: "M.G.L. c. 62 § 2(a)(2)(A) (U.S.-obligation dividends of a RIC, identified \
                   in its notice within 60 days of year end; no asset test), § 2(a)(2)(I) \
                   (exempt-interest dividends from Massachusetts obligations), § 2(a)(2)(J) \
                   (capital gain dividends from gain on Massachusetts obligations, identified \
                   in the same notice) and § 2(a)(1)(A) (other states' obligation interest \
                   added back)",
    },
    StateRule {
        code: "CA",
        us_obligations: UsObligationRule::QuarterlyAssetTest,
        in_state_muni: InStateMuniRule::FundThreshold,
        citation: "Cal. Rev. & Tax. Code § 17145 (a fund passes state-exempt interest through \
                   only if at least 50% of its assets are such obligations at the close of \
                   each quarter)",
    },
    StateRule {
        code: "CT",
        us_obligations: UsObligationRule::QuarterlyAssetTest,
        in_state_muni: InStateMuniRule::PassThrough,
        citation: "Conn. Gen. Stat. § 12-718 (exempt dividends need 50% of assets in \
                   obligations the state may not tax at each quarter's close); Conn. Agencies \
                   Regs. § 12-701(a)(20)-2 (exempt-interest dividends added back except the \
                   share from Connecticut obligations)",
    },
    StateRule {
        code: "NY",
        us_obligations: UsObligationRule::QuarterlyAssetTest,
        in_state_muni: InStateMuniRule::PassThrough,
        citation: "20 NYCRR 112.3 (U.S.-obligation dividends need 50% of assets in such \
                   obligations at each quarter's close); N.Y. Tax Law § 612(b)(1) (other \
                   states' obligation interest, including through a fund, added back)",
    },
];

/// The modeled rule for `code` (upper-case), if any.
pub fn rule(code: &str) -> Option<&'static StateRule> {
    STATE_RULES.iter().find(|r| r.code == code)
}

/// What a residence state means for distributions.
///
/// The no-income-tax states are the facts layer's no-wage-tax list
/// (`crate::facts::taxes_wages`): for tax year 2026 the same nine states
/// levy no tax on interest or dividends either. New Hampshire's
/// interest-and-dividends tax ended after 2024 and Tennessee's Hall tax
/// after 2020; Washington taxes long-term gains on sales only (RCW 82.87),
/// not fund distributions.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Residence {
    /// No individual income tax on interest or dividends: nothing is
    /// state-taxed.
    NoIncomeTax(String),
    /// A taxing state with modeled rules.
    Taxing(&'static StateRule),
    /// A taxing state this layer carries no rules for.
    Unmodeled(String),
}

impl Residence {
    /// The residence state for a two-letter code (any case); `None` when the
    /// code is not one of the 50 states or DC.
    pub fn of(code: &str) -> Option<Residence> {
        let code = code.trim().to_ascii_uppercase();
        if !crate::facts::is_state_code(&code) {
            return None;
        }
        if let Some(rule) = rule(&code) {
            return Some(Residence::Taxing(rule));
        }
        Some(if crate::facts::taxes_wages(&code) {
            Residence::Unmodeled(code)
        } else {
            Residence::NoIncomeTax(code)
        })
    }

    pub fn code(&self) -> &str {
        match self {
            Residence::NoIncomeTax(c) | Residence::Unmodeled(c) => c,
            Residence::Taxing(r) => r.code,
        }
    }
}

/// One recorded move: its fact id, its date (the first day in the new
/// state), and the two state codes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Move<'a> {
    pub id: &'a str,
    pub date: &'a str,
    pub from: Option<&'a str>,
    pub to: Option<&'a str>,
}

/// The state the taxpayers live in on `today`, read from its moves: the
/// destination of the newest move dated on or before `today`, else the
/// origin of the first move after it. Returns the state and the id of the
/// move that says so; `None` when the moves do not say.
pub fn resident_on<'a>(moves: &[Move<'a>], today: &str) -> Option<(&'a str, &'a str)> {
    let by_date = |a: &&Move<'a>, b: &&Move<'a>| a.date.cmp(b.date).then_with(|| a.id.cmp(b.id));
    match moves.iter().filter(|m| m.date <= today).max_by(by_date) {
        Some(m) => m.to.map(|to| (to, m.id)),
        None => moves
            .iter()
            .filter(|m| m.date > today)
            .min_by(by_date)
            .and_then(|m| m.from.map(|from| (from, m.id))),
    }
}

/// One fund's distribution dollar split for one state, in millionths of the
/// TOTAL distribution (the same basis as the fund's character mix).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StateShares {
    /// The share the state taxes.
    pub taxable: i64,
    /// The U.S.-obligation share the state exempts.
    pub us_obligation_exempt: i64,
    /// The in-state muni share the state exempts.
    pub in_state_muni_exempt: i64,
    /// The federally exempt muni share the state taxes (other states'
    /// obligations, or in-state ones from a fund below the threshold).
    pub muni_taxed: i64,
    /// Why a share the fund reports was not exempted, when that happened.
    pub withheld: Option<String>,
}

impl StateShares {
    /// The state-exempt share of the distribution dollar.
    pub fn exempt(&self) -> i64 {
        self.us_obligation_exempt + self.in_state_muni_exempt
    }
}

/// `whole × share / 1_000_000`, half away from zero, in millionths.
fn share_of(whole: i64, share: i64) -> i64 {
    let p = i128::from(whole) * i128::from(share);
    let half = if p < 0 { -500_000 } else { 500_000 };
    ((p + half) / 1_000_000) as i64
}

/// Does `rule`'s state pass the fund's U.S.-obligation share through?
fn us_passes(entry: &FundEntry, rule: &StateRule) -> bool {
    match rule.us_obligations {
        UsObligationRule::PassThrough => true,
        UsObligationRule::QuarterlyAssetTest => entry.state.us_obligation_asset_test == Some(true),
    }
}

/// Does `rule`'s state pass the fund's in-state muni share through?
fn muni_passes(entry: &FundEntry, rule: &StateRule) -> bool {
    match rule.in_state_muni {
        InStateMuniRule::PassThrough => true,
        InStateMuniRule::FundThreshold => entry.state.muni_threshold_states.contains(&rule.code),
    }
}

/// The state-exempt shares of one fund for a feed that says which dollars
/// are which 1099-DIV box, in millionths of THAT box's dollars, not of the
/// whole distribution ([`shares`]'s basis). The issuer publishes each figure
/// on these bases: the U.S.-obligation share as a percentage of box 1a, the
/// state shares as percentages of box 12, and the share of capital gain
/// dividends from a state's obligations as a percentage of box 2a
/// ([`super::fund_catalog::StateData`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BoxShares {
    /// The U.S.-obligation share of box 1a the state exempts.
    pub box_1a: i64,
    /// The in-state obligation share of box 12 the state exempts.
    pub box_12: i64,
    /// The share of box 2a the fund's notice attributes to gain on the
    /// state's own obligations (MA: § 2(a)(2)(J)). `None` when the catalog
    /// records no notice for a fund that holds such obligations: unknown,
    /// not zero.
    pub box_2a: Option<i64>,
}

/// `entry`'s exempt shares by box for a resident of `rule`'s state: the
/// issuer's figures where the state's rules pass them through, zero where
/// they do not (the reasons [`shares`] names in `withheld`).
pub fn box_shares(entry: &FundEntry, rule: &StateRule) -> BoxShares {
    let data = &entry.state;
    BoxShares {
        box_1a: if us_passes(entry, rule) {
            data.us_government
        } else {
            0
        },
        box_12: if muni_passes(entry, rule) {
            data.exempt_share(rule.code)
        } else {
            0
        },
        box_2a: data.muni_gains.share(rule.code),
    }
}

/// Split `entry`'s distribution dollar for a resident of `rule`'s state.
pub fn shares(entry: &FundEntry, rule: &StateRule) -> StateShares {
    let mix = &entry.mix;
    let data = &entry.state;
    let mut withheld: Vec<String> = Vec::new();

    // The issuers' U.S.-obligation share is a share of box 1a (ordinary,
    // including qualified); capital-gain distributions and ROC are not
    // interest.
    let box_1a = mix.ordinary + mix.qualified;
    let us_reported = share_of(box_1a, data.us_government);
    let us_passes = us_passes(entry, rule);
    let us_obligation_exempt = if us_passes { us_reported } else { 0 };
    if us_reported > 0 && !us_passes {
        withheld.push(format!(
            "{}'s U.S.-obligation share is taxed in {}: the state exempts it only from a fund \
             holding at least 50% of its assets in U.S. obligations at every quarter's close, \
             and the issuer {}",
            entry.symbol,
            rule.code,
            match data.us_obligation_asset_test {
                Some(false) => "reports the test was not met",
                _ => "publishes no result for that test",
            }
        ));
    }

    let in_state_reported = share_of(mix.exempt, data.exempt_share(rule.code));
    let muni_passes = muni_passes(entry, rule);
    let in_state_muni_exempt = if muni_passes { in_state_reported } else { 0 };
    if in_state_reported > 0 && !muni_passes {
        withheld.push(format!(
            "{}'s {} muni share is taxed in {}: the fund did not meet the state's threshold \
             for passing in-state interest through",
            entry.symbol, rule.code, rule.code
        ));
    }
    let muni_taxed = mix.exempt - in_state_muni_exempt;

    StateShares {
        taxable: box_1a + mix.capital_gain + mix.exempt
            - us_obligation_exempt
            - in_state_muni_exempt,
        us_obligation_exempt,
        in_state_muni_exempt,
        muni_taxed,
        withheld: (!withheld.is_empty()).then(|| withheld.join("; ")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::estimate::amount::Rate;
    use crate::estimate::fund_catalog::{CharacterMix, MuniGains, StateData};

    /// A synthetic fund: the tests never couple to the refreshed catalog.
    fn fund(mix: CharacterMix, state: StateData) -> FundEntry {
        FundEntry {
            symbol: "TSTX",
            name: "Test Fund",
            mix,
            indicative_yield: Rate::from_millionths(40_000),
            as_of: "2025-12-31",
            yield_as_of: "2026-01-31",
            source: "https://example.com/test-fund",
            note: None,
            state,
        }
    }

    const ALL_ORDINARY: CharacterMix = CharacterMix {
        ordinary: 1_000_000,
        qualified: 0,
        exempt: 0,
        roc: 0,
        capital_gain: 0,
    };

    fn treasury(asset_test: Option<bool>) -> FundEntry {
        fund(
            ALL_ORDINARY,
            StateData {
                us_government: 950_000,
                us_obligation_asset_test: asset_test,
                exempt_by_state: &[],
                muni_threshold_states: &[],
                source: Some("https://example.com/test-fund"),
                muni_gains: MuniGains::NotHeld,
            },
        )
    }

    fn muni(threshold: &'static [&'static str]) -> FundEntry {
        fund(
            CharacterMix {
                ordinary: 0,
                qualified: 0,
                exempt: 1_000_000,
                roc: 0,
                capital_gain: 0,
            },
            StateData {
                us_government: 0,
                us_obligation_asset_test: None,
                exempt_by_state: &[("MA", 40_000), ("CA", 200_000), ("NY", 250_000)],
                muni_threshold_states: threshold,
                source: Some("https://example.com/test-fund"),
                muni_gains: MuniGains::Unknown,
            },
        )
    }

    fn rule(code: &str) -> &'static StateRule {
        super::rule(code).unwrap_or_else(|| panic!("{code} is not a modeled taxing state"))
    }

    /// M.G.L. c. 62 § 2(a)(2)(A): a RIC's dividends attributable to U.S.
    /// obligation interest are deducted, with no asset test, so even a fund
    /// that publishes no quarter-end result passes its share through.
    #[test]
    fn massachusetts_exempts_the_us_obligation_share_without_an_asset_test() {
        let s = shares(&treasury(None), rule("MA"));
        assert_eq!(s.us_obligation_exempt, 950_000);
        assert_eq!(s.taxable, 50_000);
        assert_eq!(s.withheld, None);
    }

    /// Cal. Rev. & Tax. Code § 17145, 20 NYCRR 112.3, Conn. Gen. Stat.
    /// § 12-718: the U.S.-obligation share passes through only from a fund
    /// with 50% of its assets in U.S. obligations at every quarter's close.
    #[test]
    fn the_quarterly_asset_test_states_need_the_issuer_to_report_it_met() {
        for code in ["CA", "CT", "NY"] {
            let met = shares(&treasury(Some(true)), rule(code));
            assert_eq!(met.us_obligation_exempt, 950_000, "{code}");
            assert_eq!(met.taxable, 50_000, "{code}");
            for test in [Some(false), None] {
                let s = shares(&treasury(test), rule(code));
                assert_eq!(s.us_obligation_exempt, 0, "{code}");
                assert_eq!(s.taxable, 1_000_000, "{code}");
                let why = s.withheld.expect("the withheld exemption is named");
                assert!(why.contains("50% of its assets"), "{why}");
            }
        }
    }

    /// § 2(a)(2)(I) exempts the Massachusetts share of exempt-interest
    /// dividends; § 2(a)(1)(A) adds back the rest.
    #[test]
    fn in_state_muni_interest_is_exempt_and_out_of_state_is_taxed() {
        let s = shares(&muni(&[]), rule("MA"));
        assert_eq!(s.in_state_muni_exempt, 40_000);
        assert_eq!(s.muni_taxed, 960_000);
        assert_eq!(s.taxable, 960_000);
        // N.Y. Tax Law § 612(b)(1): the same, with New York's own share.
        let s = shares(&muni(&[]), rule("NY"));
        assert_eq!(s.in_state_muni_exempt, 250_000);
        assert_eq!(s.taxable, 750_000);
        // CT has no share recorded for this fund: all of it is taxed.
        let s = shares(&muni(&[]), rule("CT"));
        assert_eq!((s.in_state_muni_exempt, s.taxable), (0, 1_000_000));
    }

    /// Cal. Rev. & Tax. Code § 17145: a fund below California's 50% threshold
    /// passes none of its California interest through.
    #[test]
    fn california_exempts_in_state_muni_interest_only_above_its_threshold() {
        let s = shares(&muni(&[]), rule("CA"));
        assert_eq!((s.in_state_muni_exempt, s.taxable), (0, 1_000_000));
        assert!(s.withheld.unwrap().contains("threshold"));
        let s = shares(&muni(&["CA"]), rule("CA"));
        assert_eq!((s.in_state_muni_exempt, s.taxable), (200_000, 800_000));
    }

    /// Return of capital is not income now; capital-gain distributions and
    /// qualified dividends are state-taxable like ordinary ones. The
    /// U.S.-obligation share applies to box 1a only.
    #[test]
    fn roc_is_untaxed_and_the_us_share_applies_to_box_1a_only() {
        let f = fund(
            CharacterMix {
                ordinary: 400_000,
                qualified: 200_000,
                exempt: 0,
                roc: 300_000,
                capital_gain: 100_000,
            },
            StateData {
                us_government: 500_000,
                ..StateData::NONE
            },
        );
        let s = shares(&f, rule("MA"));
        // Box 1a 60% × 50% = 30% exempt; 60% + 10% − 30% = 40% taxable.
        assert_eq!(s.us_obligation_exempt, 300_000);
        assert_eq!(s.taxable, 400_000);
    }

    /// The by-box shares are the issuer's own figures, on box 1a, box 12
    /// and box 2a, under the same pass-through rules as the
    /// whole-distribution split: MA passes all three (§ 2(a)(2)(A), (I),
    /// (J)); NY's U.S. share needs the asset test; CA's own muni share needs
    /// its fund threshold. A box 2a share the notice does not state for a
    /// fund holding state obligations is unknown, not zero.
    #[test]
    fn box_shares_are_the_issuers_figures_where_the_state_passes_them() {
        let mixed = fund(
            CharacterMix {
                ordinary: 300_000,
                qualified: 0,
                exempt: 500_000,
                roc: 0,
                capital_gain: 200_000,
            },
            StateData {
                us_government: 600_000,
                us_obligation_asset_test: None,
                exempt_by_state: &[("MA", 40_000), ("CA", 200_000)],
                muni_threshold_states: &[],
                source: Some("https://example.com/test-fund"),
                muni_gains: MuniGains::Notice {
                    by_state: &[("MA", 300_000)],
                    source: "https://example.com/test-fund",
                },
            },
        );
        assert_eq!(
            box_shares(&mixed, rule("MA")),
            BoxShares {
                box_1a: 600_000,
                box_12: 40_000,
                box_2a: Some(300_000),
            }
        );
        assert_eq!(
            box_shares(&mixed, rule("NY")),
            BoxShares {
                box_1a: 0,
                box_12: 0,
                box_2a: Some(0),
            }
        );
        assert_eq!(box_shares(&mixed, rule("CA")).box_12, 0);
        assert_eq!(box_shares(&muni(&["CA"]), rule("CA")).box_12, 200_000);
        assert_eq!(box_shares(&muni(&[]), rule("MA")).box_2a, None);
        assert_eq!(box_shares(&treasury(None), rule("MA")).box_2a, Some(0));
        // The whole-distribution split weighs the same figures by the mix:
        // 60% of the 30% box 1a share plus 4% of the 50% box 12 share.
        assert_eq!(shares(&mixed, rule("MA")).exempt(), 180_000 + 20_000);
    }

    #[test]
    fn residence_classifies_taxing_untaxing_and_unmodeled_states() {
        assert_eq!(
            Residence::of("fl"),
            Some(Residence::NoIncomeTax("FL".into()))
        );
        assert_eq!(
            Residence::of("NH"),
            Some(Residence::NoIncomeTax("NH".into()))
        );
        assert!(matches!(Residence::of("MA"), Some(Residence::Taxing(r)) if r.code == "MA"));
        assert_eq!(Residence::of("OR"), Some(Residence::Unmodeled("OR".into())));
        assert_eq!(Residence::of("OR").unwrap().code(), "OR");
        assert_eq!(Residence::of("ZZ"), None);
    }

    #[test]
    fn the_residence_is_the_newest_move_on_or_before_the_date() {
        let mv = |id, date, from, to| Move {
            id,
            date,
            from: Some(from),
            to: Some(to),
        };
        let moves = [
            mv("move-b", "2026-04-01", "MA", "NH"),
            mv("move-a", "2020-06-01", "NY", "MA"),
        ];
        assert_eq!(resident_on(&moves, "2026-03-31"), Some(("MA", "move-a")));
        // The move date is the first day in the new state.
        assert_eq!(resident_on(&moves, "2026-04-01"), Some(("NH", "move-b")));
        // Before any move, the first move's origin.
        assert_eq!(resident_on(&moves, "2019-01-01"), Some(("NY", "move-a")));
        assert_eq!(resident_on(&[], "2019-01-01"), None);
    }

    /// Every modeled rule is for a state that taxes income.
    #[test]
    fn every_rule_is_for_a_taxing_state() {
        for rule in STATE_RULES {
            assert!(crate::facts::taxes_wages(rule.code), "{}", rule.code);
            assert!(crate::facts::is_state_code(rule.code), "{}", rule.code);
        }
    }
}
