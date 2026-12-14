//! The **fund tax-character catalog** — committed, PII-free public data about
//! how well-known funds' distributions are taxed, plus the curated
//! comparable-fund map. This is the raw material of the after-tax layer
//! ([`super::after_tax`]): a fund's pre-tax yield says nothing until its
//! distribution dollars are split by CHARACTER (ordinary / qualified / exempt
//! / return-of-capital) and multiplied through the household's next-dollar
//! marginal rates.
//!
//! Every figure here is **public fund data** read from the issuer's own
//! year-end tax-character files (the 1099-DIV basis, not the 19a-1
//! estimates) and product pages — each entry cites its `source` and carries
//! two stamps: the character year (`as_of`, its last day) and the yield date
//! (`yield_as_of`). Fund character moves slowly (annually) while yields
//! drift. The analysis layer computes a staleness warning from `as_of`;
//! nothing here reads a clock. Indicative yields are **not quotes** — the
//! analysis says so, once, in an engine-owned note.
//!
//! The yearly refresh (the predecessor's docs/forms/fund-catalog.md) runs each February, once
//! issuers publish the prior year's character: bump [`CHARACTER_YEAR_END`] and
//! re-read every entry. The staleness warning is the backstop; the test that
//! ties the character year to the newest tax-parameter year is the process.
//!
//! Each entry also carries the issuer's figures for STATE returns
//! ([`StateData`]): the share of income earned on U.S. government
//! obligations, whether the fund met the 50% quarter-end asset test some
//! states require, and the muni share by issuing state. The state rules that
//! read them are in [`super::state_character`].
//!
//! Nothing personal lives here and nothing may: symbols, mixes, and yields
//! are the same public facts for every household. Which funds the household
//! HOLDS comes from the captured positions at runtime, never from this file.

use super::amount::Rate;

/// How a fund's distribution dollar splits by tax character, in millionths
/// summing to exactly 1_000_000 (an integrity test enforces the sum). The
/// characters map onto the next-dollar probes: `ordinary` prices at the
/// taxable-interest rate (non-qualified distributions), `qualified` at the
/// qualified-dividend rate, `exempt` at the engine's tax-exempt rate,
/// `capital_gain` (box 2a capital-gain distributions — long-term whatever
/// the holding period) at the qualified rate too, and `roc` (return of
/// capital) is kept in full now — deferred via basis reduction, not exempt.
/// `capital_gain` is its own character, not folded into `qualified`, because
/// the qualified-dividend true-up compares `qualified` against box 1b, which
/// never includes it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CharacterMix {
    pub ordinary: i64,
    pub qualified: i64,
    pub exempt: i64,
    pub roc: i64,
    pub capital_gain: i64,
}

impl CharacterMix {
    /// Test-only: the integrity test asserts every committed mix sums to
    /// exactly 1_000_000; runtime code never needs the total (it is an
    /// invariant, not a datum).
    #[cfg(test)]
    pub const fn total(&self) -> i64 {
        self.ordinary + self.qualified + self.exempt + self.roc + self.capital_gain
    }
}

/// One fund's public tax profile.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FundEntry {
    pub symbol: &'static str,
    pub name: &'static str,
    pub mix: CharacterMix,
    /// Indicative annual distribution yield — the issuer's published figure
    /// as of [`Self::yield_as_of`], for the comparable-fund sentences and the
    /// asset-location tax drag only. Never a
    /// quote; the holdings table's realized yield is the household's real
    /// figure.
    pub indicative_yield: Rate,
    /// ISO stamp of the character data: the last day of the calendar year
    /// whose distributions [`Self::mix`] classifies ([`CHARACTER_YEAR_END`]
    /// for every committed entry). The analysis warns when this is more than
    /// ~400 days behind its own analysis date — i.e. once the next year's
    /// character data has been out for a month.
    pub as_of: &'static str,
    /// ISO date the issuer page stated for [`Self::indicative_yield`]. Yields
    /// drift monthly; a comparison or asset-location figure that reads a yield
    /// stamped more than `after_tax::YIELD_STALE_AFTER_DAYS` ago names it.
    pub yield_as_of: &'static str,
    /// The issuer's own page or document the mix was read from — the
    /// citation a refresh re-reads (the predecessor's docs/forms/fund-catalog.md).
    pub source: &'static str,
    /// An engine-owned caveat the analysis surfaces when the fund
    /// participates (e.g. a leveraged fund's soft yield).
    pub note: Option<&'static str>,
    /// The issuer-published figures a STATE return needs: the U.S.-obligation
    /// share, the quarter-end asset test, and the muni share by issuing state.
    /// The state rules that read them live in [`super::state_character`].
    pub state: StateData,
}

/// What the issuer publishes for state returns, for the same character year
/// as [`FundEntry::mix`]. Shares are in millionths at the issuer's own
/// precision (hundredths of a percent).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct StateData {
    /// Share of the fund's box 1a ordinary dividends earned on U.S.
    /// government obligations: the issuer's "income from federal securities"
    /// figure, which shareholders multiply by box 1a. Zero when the issuer
    /// publishes none, which taxes the whole distribution in every state.
    pub us_government: i64,
    /// Whether at least 50% of the fund's assets were U.S. obligations at the
    /// close of every quarter, the test CA, CT and NY apply before passing
    /// the exemption through. `Some(true)` or `Some(false)` when the issuer
    /// states it; `None` when it is not recorded, which those states read as
    /// not met.
    pub us_obligation_asset_test: Option<bool>,
    /// Share of the box 12 exempt-interest dividends earned on each state's
    /// obligations, for the states whose rules [`super::state_character`]
    /// carries. A state missing here reads as zero: its residents are taxed
    /// on the whole exempt share.
    pub exempt_by_state: &'static [(&'static str, i64)],
    /// States whose own fund-level threshold for passing through in-state
    /// muni interest (California's 50%) the fund met that year.
    pub muni_threshold_states: &'static [&'static str],
    /// The issuer document the figures were read from; `None` when there are
    /// none to read (an equity fund publishes no U.S.-obligation share).
    pub source: Option<&'static str>,
    /// The part of the fund's capital gain dividends (box 2a) its year-end
    /// notice attributes to gain on each state's tax-exempt obligations.
    pub muni_gains: MuniGains,
}

/// What a fund's year-end notice says about its capital gain dividends
/// (1099-DIV box 2a) that are gain on a state's own tax-exempt obligations.
/// Massachusetts deducts that part, but only when the fund identifies it in
/// a written notice to shareholders within 60 days after its tax year
/// closes (M.G.L. c. 62 § 2(a)(2)(J)). The issuer states it as a share of
/// box 2a.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MuniGains {
    /// The fund holds no tax-exempt state or local obligations: its
    /// year-end data reports no exempt-interest dividends and no by-state
    /// share, so none of its capital gain dividends is gain on them.
    NotHeld,
    /// The share of box 2a by issuing state, read from the issuer's
    /// year-end notice at its precision. A state missing from the list
    /// reads as zero: the notice attributes none of the gain to it.
    // No catalog fund's 2025 notice states a share (none paid a capital
    // gain dividend from state obligations); the refresh records one here
    // when a notice does.
    Notice {
        by_state: &'static [(&'static str, i64)],
        source: &'static str,
    },
    /// The fund holds such obligations and no notice of the share is
    /// recorded: UNKNOWN, never zero. Its box 2a counts in full, and the
    /// surfaces that read it name the fund.
    Unknown,
}

impl MuniGains {
    /// The share of box 2a attributable to `state`'s obligations, in
    /// millionths; `None` when it is unknown.
    pub fn share(&self, state: &str) -> Option<i64> {
        match self {
            MuniGains::NotHeld => Some(0),
            MuniGains::Notice { by_state, .. } => Some(
                by_state
                    .iter()
                    .find(|(s, _)| *s == state)
                    .map_or(0, |(_, share)| *share),
            ),
            MuniGains::Unknown => None,
        }
    }
}

impl StateData {
    /// No state-relevant figures: the whole distribution is state-taxable.
    pub const NONE: StateData = StateData {
        us_government: 0,
        us_obligation_asset_test: None,
        exempt_by_state: &[],
        muni_threshold_states: &[],
        source: None,
        muni_gains: MuniGains::NotHeld,
    };

    /// A U.S.-obligation share with its quarter-end test and source.
    const fn us_government(share: i64, asset_test: Option<bool>, source: &'static str) -> Self {
        StateData {
            us_government: share,
            us_obligation_asset_test: asset_test,
            exempt_by_state: &[],
            muni_threshold_states: &[],
            source: Some(source),
            muni_gains: MuniGains::NotHeld,
        }
    }

    /// The share of exempt-interest dividends from `state`'s obligations.
    pub fn exempt_share(&self, state: &str) -> i64 {
        self.exempt_by_state
            .iter()
            .find(|(s, _)| *s == state)
            .map_or(0, |(_, share)| *share)
    }
}

const fn millionths(m: i64) -> Rate {
    Rate::from_millionths(m)
}

/// A mix from whole-percent shares — the catalog's precision (see
/// [`CATALOG`]). Arguments are in [`CharacterMix`] field order: ordinary,
/// qualified, exempt, roc, capital_gain.
const fn pct_mix(
    ordinary: i64,
    qualified: i64,
    exempt: i64,
    roc: i64,
    capital_gain: i64,
) -> CharacterMix {
    CharacterMix {
        ordinary: ordinary * 10_000,
        qualified: qualified * 10_000,
        exempt: exempt * 10_000,
        roc: roc * 10_000,
        capital_gain: capital_gain * 10_000,
    }
}

/// The last day of the character year every catalog entry is refreshed to
/// together — each committed entry's `as_of`. The yearly sweep bumps this and
/// re-reads every entry in one change (the predecessor's docs/forms/fund-catalog.md).
pub const CHARACTER_YEAR_END: &str = "2025-12-31";

/// Where the catalog's figures come from, for the surfaces' provenance
/// sentences. Owned here so a change to the sourcing contract is one edit.
pub const PROVENANCE: &str = "each issuer's year-end tax-character data, the 1099-DIV basis";
/// What to do about a stale or disagreeing entry — the refresh procedure's
/// one-line form.
pub const REFRESH_HINT: &str = "re-read the entry from the issuer's year-end tax-character \
                                file (docs/forms/fund-catalog.md)";

/// Shorthand: a mix that is 100% one character.
const ALL_ORDINARY: CharacterMix = CharacterMix {
    ordinary: 1_000_000,
    qualified: 0,
    exempt: 0,
    roc: 0,
    capital_gain: 0,
};
const ALL_EXEMPT: CharacterMix = CharacterMix {
    ordinary: 0,
    qualified: 0,
    exempt: 1_000_000,
    roc: 0,
    capital_gain: 0,
};

/// iShares' year-end U.S. government source income table: SGOV's and TFLO's
/// shares, each marked as meeting the 50% quarter-end asset test.
const ISHARES_US_GOVERNMENT: &str = "https://www.ishares.com/us/literature/tax-information/2025-ishares-us-government-source-income-information-stamped.pdf";
/// SSGA's ICI secondary layout: BIL's "% of income from federal securities"
/// (column 11), and no state listed in column 9, "threshold requirements for
/// passthrough of interest from federal obligations not satisfied".
const SSGA_SECONDARY: &str = "https://www.ssga.com/library-content/products/fund-docs/etfs/us/tax-documents/SPDR_ICI_Tax_Summary_Secondary.xlsx";
/// Vanguard's 2025 tax-exempt interest dividends by state (table 2, the
/// Tax-Exempt Bond Index Fund column, which covers its ETF share class).
const VANGUARD_BY_STATE: &str =
    "https://investor.vanguard.com/content/dam/retail/us/en/pdfs/taxes/inbst-012026.pdf";
/// iShares' 2025 tax-exempt interest by state (the MUB column).
const ISHARES_BY_STATE: &str = "https://www.ishares.com/us/literature/tax-information/2025-ishares-tax-exempt-interest-by-state-stamped.pdf";

/// Calendar-2025 distribution tax character, read from each issuer's own
/// year-end data (the ICI "primary layout" 1099-DIV files, QDI tables and
/// tax supplements published January 2026 — [`FundEntry::source`] cites
/// each), and indicative yields from the issuer's product page as of
/// [`FundEntry::yield_as_of`]. Shares are of the TOTAL distribution dollar,
/// rounded to whole percent (largest remainder, so each mix still sums to
/// 100%): an annual classification moves a few points year to year, and
/// finer precision would launder into the after-tax figures. The refresh
/// procedure and the per-fund reading are in the predecessor's docs/forms/fund-catalog.md.
pub const CATALOG: &[FundEntry] = &[
    FundEntry {
        symbol: "MINT",
        name: "PIMCO Enhanced Short Maturity Active ETF",
        // No qualified dividends in PIMCO's 2025 QDI table; only 2.16% of its
        // income came from U.S. government obligations.
        mix: ALL_ORDINARY,
        indicative_yield: millionths(46_000), // ~4.6% — prior stamp, not re-verified (issuer page blocks automated reads)
        as_of: CHARACTER_YEAR_END,
        yield_as_of: CHARACTER_YEAR_END,
        source: "https://www.pimco.com/us/en/resources/tax-center/2025-tax-information-and-year-end-forms",
        note: None,
        // 2.16% of its income came from U.S. government obligations; the
        // quarter-end asset test is not recorded (and could not be met at
        // that share).
        state: StateData::us_government(
            21_600,
            None,
            "https://www.pimco.com/us/en/resources/tax-center/2025-tax-information-and-year-end-forms",
        ),
    },
    FundEntry {
        symbol: "SGOV",
        name: "iShares 0-3 Month Treasury Bond ETF",
        mix: ALL_ORDINARY,
        indicative_yield: millionths(36_900), // 3.69% 12m trailing
        as_of: CHARACTER_YEAR_END,
        yield_as_of: "2026-09-28",
        source: "https://www.ishares.com/us/literature/tax-information/2025-ishares-distribution-summary-stamped.pdf",
        note: None,
        state: StateData::us_government(951_400, Some(true), ISHARES_US_GOVERNMENT), // 95.14%
    },
    FundEntry {
        symbol: "BIL",
        name: "SPDR Bloomberg 1-3 Month T-Bill ETF",
        mix: ALL_ORDINARY,
        indicative_yield: millionths(37_100), // 3.71% fund distribution yield
        as_of: CHARACTER_YEAR_END,
        yield_as_of: "2026-09-28",
        source: "https://www.ssga.com/library-content/products/fund-docs/etfs/us/tax-documents/SPDR_ICI_Tax_Summary_Primary.xlsx",
        note: None,
        state: StateData::us_government(972_600, Some(true), SSGA_SECONDARY), // 97.26%
    },
    FundEntry {
        symbol: "USFR",
        name: "WisdomTree Floating Rate Treasury Fund",
        mix: ALL_ORDINARY,
        indicative_yield: millionths(38_100), // 3.81% — latest payment annualized
        as_of: CHARACTER_YEAR_END,
        yield_as_of: "2026-09-24",
        source: "https://www.wisdomtree.com/investments/-/media/us-media-files/documents/resource-library/fund-reports-schedules/tax-reporting/2025-tax-supplement-report.xlsx",
        note: None,
        // 99.95% from federal securities (the supplement's secondary layout);
        // the quarter-end asset test is not recorded.
        state: StateData::us_government(
            999_500,
            None,
            "https://www.wisdomtree.com/investments/-/media/us-media-files/documents/resource-library/fund-reports-schedules/tax-reporting/2025-tax-supplement-report.xlsx",
        ),
    },
    FundEntry {
        symbol: "TFLO",
        name: "iShares Treasury Floating Rate Bond ETF",
        mix: ALL_ORDINARY,
        indicative_yield: millionths(37_400), // 3.74% 12m trailing
        as_of: CHARACTER_YEAR_END,
        yield_as_of: "2026-09-25",
        source: "https://www.ishares.com/us/literature/tax-information/2025-ishares-distribution-summary-stamped.pdf",
        note: None,
        state: StateData::us_government(992_100, Some(true), ISHARES_US_GOVERNMENT), // 99.21%
    },
    FundEntry {
        symbol: "VTEB",
        name: "Vanguard Tax-Exempt Bond ETF",
        // "100% of the income dividends … were tax-exempt interest dividends"; 0% AMT.
        mix: ALL_EXEMPT,
        indicative_yield: millionths(36_300), // 3.63% — trailing 12 payouts over price, from Vanguard's distribution data
        as_of: CHARACTER_YEAR_END,
        yield_as_of: "2026-09-28",
        source: "https://investor.vanguard.com/content/dam/retail/us/en/pdfs/taxes/fasamt-012026.pdf",
        note: None,
        // Exempt-interest dividends by issuing state; national, so it meets
        // no state's in-state threshold (Vanguard's footnote 2 for CA).
        state: StateData {
            us_government: 0,
            us_obligation_asset_test: None,
            exempt_by_state: &[
                ("CA", 158_900),
                ("CT", 17_800),
                ("MA", 44_300),
                ("NY", 246_400),
            ],
            muni_threshold_states: &[],
            source: Some(VANGUARD_BY_STATE),
            // The 2025 mix carries no capital gain dividend, so no notice
            // attributes one to Massachusetts obligations (§ 2(a)(2)(J)).
            // Vanguard's by-state table covers box 12 only. A later year's
            // box 2a share is unknown until the refresh reads its notice.
            muni_gains: MuniGains::Unknown,
        },
    },
    FundEntry {
        symbol: "MUB",
        name: "iShares National Muni Bond ETF",
        // 2025: 99.46% exempt interest, 0.54% taxable ordinary dividends; 0% AMT.
        mix: pct_mix(1, 0, 99, 0, 0),
        indicative_yield: millionths(34_200), // 3.42% 12m trailing
        as_of: CHARACTER_YEAR_END,
        yield_as_of: "2026-09-28",
        source: "https://www.ishares.com/us/literature/tax-information/2025-ishares-distribution-summary-stamped.pdf",
        note: None,
        // Exempt interest by issuing state; iShares' footnote: MUB did not
        // satisfy California's threshold.
        state: StateData {
            us_government: 0,
            us_obligation_asset_test: None,
            exempt_by_state: &[
                ("CA", 164_900),
                ("CT", 18_800),
                ("MA", 41_500),
                ("NY", 227_300),
            ],
            muni_threshold_states: &[],
            source: Some(ISHARES_BY_STATE),
            // The 2025 distribution summary (`source` above), TOTAL LTCG
            // column: none on any 2025 row, so no notice attributes one to
            // Massachusetts obligations (§ 2(a)(2)(J)). A later year's box
            // 2a share is unknown until the refresh.
            muni_gains: MuniGains::Unknown,
        },
    },
    FundEntry {
        symbol: "JEPQ",
        name: "JPMorgan Nasdaq Equity Premium Income ETF",
        // Option-premium income is ordinary; 5.10% of 2025 ordinary dividends
        // were qualified. No capital-gain distributions.
        mix: pct_mix(95, 5, 0, 0, 0),
        indicative_yield: millionths(115_600), // 11.56% 12-month rolling dividend yield
        as_of: CHARACTER_YEAR_END,
        yield_as_of: "2026-09-28",
        source: "https://am.jpmorgan.com/content/dam/jpm-am-aem/americas/us/en/supplemental/income-distribution-rates/2025-jpmorgan-etf-distribution-notice.pdf",
        note: None,
        state: StateData::NONE,
    },
    FundEntry {
        symbol: "JEPI",
        name: "JPMorgan Equity Premium Income ETF",
        // 15.86% of 2025 ordinary dividends were qualified (the notice's 14.56% is
        // the corporate DRD share, not QDI). No capital-gain distributions.
        mix: pct_mix(84, 16, 0, 0, 0),
        indicative_yield: millionths(80_400), // 8.04% 12-month rolling dividend yield
        as_of: CHARACTER_YEAR_END,
        yield_as_of: "2026-09-28",
        source: "https://am.jpmorgan.com/content/dam/jpm-am-aem/americas/us/en/supplemental/income-distribution-rates/2025-jpmorgan-etf-distribution-notice.pdf",
        note: None,
        state: StateData::NONE,
    },
    FundEntry {
        symbol: "DIVO",
        name: "Amplify CWP Enhanced Dividend Income ETF",
        // 2025 final character ($2.866/share): 75.4% ordinary dividends (a
        // $0.587 short-term gain rides inside box 1a), 34.45% of which qualified;
        // 24.6% return of capital.
        mix: pct_mix(49, 26, 0, 25, 0),
        indicative_yield: millionths(48_400), // 4.84% distribution rate
        as_of: CHARACTER_YEAR_END,
        yield_as_of: "2026-08-31",
        source: "https://storage.googleapis.com/amplify-etfs-data-feed.firebasestorage.app/tax-documents/DIVO/ICI_Primary_2025.pdf",
        note: None,
        state: StateData::NONE,
    },
    FundEntry {
        symbol: "IDVO",
        name: "Amplify CWP International Enhanced Dividend Income ETF",
        // 2025 final character ($2.080/share cash): 41.6% ordinary dividends
        // (53.40% qualified), 7.5% long-term capital-gain distributions, 50.9%
        // return of capital. The box 7 foreign-tax gross-up is not cash and is
        // left out of the shares.
        mix: pct_mix(19, 22, 0, 51, 8),
        indicative_yield: millionths(61_000), // 6.10% distribution rate
        as_of: CHARACTER_YEAR_END,
        yield_as_of: "2026-08-31",
        source: "https://storage.googleapis.com/amplify-etfs-data-feed.firebasestorage.app/tax-documents/IDVO/ICI_Primary_2025.pdf",
        note: None,
        state: StateData::NONE,
    },
    FundEntry {
        symbol: "SCHD",
        name: "Schwab U.S. Dividend Equity ETF",
        // 98.48% of 2025 dividends were qualified; no ROC, no capital gains.
        mix: pct_mix(2, 98, 0, 0, 0),
        indicative_yield: millionths(30_000), // 3.00% distribution yield (TTM)
        as_of: CHARACTER_YEAR_END,
        yield_as_of: "2026-08-31",
        source: "https://www.schwabassetmanagement.com/resource/schwab-etfs-qualified-dividend-income-qdi-2025",
        note: None,
        state: StateData::NONE,
    },
    FundEntry {
        symbol: "VOO",
        name: "Vanguard S&P 500 ETF",
        // 97.16% of 2025 dividends were qualified.
        mix: pct_mix(3, 97, 0, 0, 0),
        indicative_yield: millionths(10_600), // 1.06% — trailing 4 payouts over price, from Vanguard's distribution data
        as_of: CHARACTER_YEAR_END,
        yield_as_of: "2026-09-28",
        source: "https://investor.vanguard.com/investor-resources-education/taxes/qdi-yearend-qualified-dividend-income",
        note: None,
        state: StateData::NONE,
    },
    FundEntry {
        symbol: "SPY",
        name: "SPDR S&P 500 ETF Trust",
        // Every 2025 row has box 1b = box 1a; no ROC, no capital gains.
        mix: pct_mix(0, 100, 0, 0, 0),
        indicative_yield: millionths(9_900), // 0.99% fund distribution yield
        as_of: CHARACTER_YEAR_END,
        yield_as_of: "2026-09-28",
        source: "https://www.ssga.com/library-content/products/fund-docs/etfs/us/tax-documents/SPDR_ICI_Tax_Summary_Primary.xlsx",
        note: None,
        state: StateData::NONE,
    },
    FundEntry {
        symbol: "QQQ",
        name: "Invesco QQQ Trust",
        // Every 2025 row has box 1b = box 1a; no ROC, no capital gains.
        mix: pct_mix(0, 100, 0, 0, 0),
        indicative_yield: millionths(4_200), // 0.42% 12-month distribution rate
        as_of: CHARACTER_YEAR_END,
        yield_as_of: "2026-09-29",
        source: "https://www.invesco.com/content/dam/invesco/us/en/documents/tax-documents/ICI-Primary-and-Secondary-and-NRA-File-IVZ-ETF-2025.xlsx",
        note: None,
        state: StateData::NONE,
    },
    FundEntry {
        symbol: "SPXL",
        name: "Direxion Daily S&P 500 Bull 3X Shares",
        // Distributions are dominated by collateral/swap interest (ordinary):
        // 12.10% of 2025 ordinary dividends were qualified.
        mix: pct_mix(88, 12, 0, 0, 0),
        indicative_yield: millionths(5_100), // 0.51% — trailing 4 payouts over NAV, from Direxion's distribution table
        as_of: CHARACTER_YEAR_END,
        yield_as_of: "2026-09-28",
        source: "https://www.direxion.com/uploads/2025-ICI-Primary-Direxion-ETF.xlsx",
        note: Some(
            "its distributions are small and irregular (a leveraged fund) — the \
             indicative yield is especially soft",
        ),
        state: StateData::NONE,
    },
];

/// One fund's private-activity share for the AMT: the share of its
/// exempt-interest dividends (1099-DIV box 12) earned on specified private
/// activity bonds, which § 57(a)(5) makes a preference item (1099-DIV box
/// 13, Form 6251 line 2g). Issuers publish it each January for the year
/// just closed, as their "AMT percentage".
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PrivateActivityShare {
    pub symbol: &'static str,
    /// The share of box 12, in millionths at the issuer's precision
    /// (hundredths of a percent).
    pub share: i64,
    /// The last day of the year the share covers: [`CHARACTER_YEAR_END`],
    /// refreshed with the rest of the catalog.
    pub as_of: &'static str,
    /// The issuer document the share was read from.
    pub source: &'static str,
}

/// Each fund's published private-activity share. A fund is listed only with
/// a share read from its issuer's own document, named in `source`: a fund
/// that is not listed has an UNKNOWN share, never a zero one, and the AMT
/// layer names it wherever it paid exempt interest. A share applies to every
/// share class of the fund (both issuers say so), and stands for the next
/// year's distributions too until the refresh: that year's own figure is the
/// 1099-DIV's box 13, which a filed form's figure replaces.
pub const PRIVATE_ACTIVITY: &[PrivateActivityShare] = &[
    PrivateActivityShare {
        symbol: "VTEB",
        // Vanguard, "2025 Alternative minimum tax—Tax-preference dividends
        // by fund": Tax-Exempt Bond Index (all share classes), 0.00% of
        // tax-exempt dividends derived from private activity bonds.
        share: 0,
        as_of: CHARACTER_YEAR_END,
        source: "https://investor.vanguard.com/content/dam/retail/us/en/pdfs/taxes/fasamt-012026.pdf",
    },
    PrivateActivityShare {
        symbol: "MUB",
        // iShares 2025 distributions year-end tax supplement, column 19,
        // "Alternative minimum tax percentage, % of (col 12)": 0.00%.
        share: 0,
        as_of: CHARACTER_YEAR_END,
        source: "https://www.ishares.com/us/literature/tax-information/2025-ishares-distribution-summary-stamped.pdf",
    },
];

/// The curated comparable-fund map: held symbol → catalog peers worth an
/// after-tax comparison. Curation is the judgment (owner-reviewed pairs, not
/// a similarity model); the FIGURES in every comparison are computed. An
/// integrity test keeps every reference resolvable in [`CATALOG`].
pub const COMPARABLES: &[(&str, &[&str])] = &[
    ("MINT", &["VTEB"]),
    ("SGOV", &["BIL", "USFR", "TFLO"]),
    ("BIL", &["SGOV", "USFR", "TFLO"]),
    ("USFR", &["SGOV", "BIL", "TFLO"]),
    ("TFLO", &["SGOV", "BIL", "USFR"]),
    ("JEPQ", &["DIVO", "IDVO"]),
    ("JEPI", &["DIVO", "JEPQ"]),
    ("SCHD", &["DIVO"]),
    ("SPY", &["VOO"]),
    ("VOO", &["SPY"]),
    ("MUB", &["VTEB"]),
    ("VTEB", &["MUB"]),
];

#[cfg(test)]
mod tests {
    use super::*;

    /// Every mix sums to exactly 100% — a mix that doesn't would silently
    /// mis-scale every after-tax figure computed from it.
    #[test]
    fn every_mix_sums_to_one() {
        for e in CATALOG {
            assert_eq!(
                e.mix.total(),
                1_000_000,
                "{}'s character mix must sum to 1_000_000",
                e.symbol
            );
        }
    }

    /// The character year, read off [`CHARACTER_YEAR_END`].
    fn character_year() -> u16 {
        CHARACTER_YEAR_END[..4].parse().expect("a four-digit year")
    }

    /// Every entry is refreshed together — its `as_of` is
    /// [`CHARACTER_YEAR_END`], a December 31 — its yield stamp is not older
    /// than the character data, and it cites an issuer page.
    #[test]
    fn stamps_are_consistent_and_every_entry_is_cited() {
        let year_end = format!("{}-12-31", character_year());
        assert_eq!(CHARACTER_YEAR_END, year_end);
        let year_end_days = crate::core::time::iso_days(&year_end).unwrap();
        for e in CATALOG {
            assert_eq!(
                e.as_of, year_end,
                "{} was not refreshed with the rest of the catalog",
                e.symbol
            );
            let y = crate::core::time::iso_days(e.yield_as_of)
                .unwrap_or_else(|| panic!("{}'s yield_as_of is not an ISO date", e.symbol));
            assert!(
                y >= year_end_days,
                "{}'s yield stamp {} predates its character data",
                e.symbol,
                e.yield_as_of
            );
            assert!(
                e.source.starts_with("https://") && !e.source.contains("example."),
                "{} must cite the issuer page its mix was read from",
                e.symbol
            );
        }
    }

    /// The refresh cadence, enforced: when a new tax year's parameters land
    /// (params/ty<Y>.json, each October), the catalog must already carry
    /// character data no older than Y − 2 — the year whose 1099-DIVs were
    /// issued that January. Adding ty2028 with a 2025 catalog fails here.
    #[test]
    fn the_catalog_keeps_pace_with_the_newest_tax_year() {
        let newest = crate::estimate::params::supported_years()
            .into_iter()
            .max()
            .expect("at least one params year");
        assert!(
            character_year() + 2 >= newest,
            "the fund catalog carries {} character data but params reach \
             TY{newest} — run the yearly refresh (docs/forms/fund-catalog.md)",
            character_year()
        );
    }

    #[test]
    fn symbols_are_unique_and_stamps_parse() {
        for (i, e) in CATALOG.iter().enumerate() {
            assert!(
                !CATALOG[i + 1..].iter().any(|o| o.symbol == e.symbol),
                "duplicate catalog symbol {}",
                e.symbol
            );
            assert!(
                crate::core::time::iso_days(e.as_of).is_some(),
                "{}'s as_of `{}` must be a real ISO date",
                e.symbol,
                e.as_of
            );
            // Indicative yields are sanity-bounded: a fat-fingered figure
            // (500% instead of 5%) must fail here, not flow into sentences.
            let y = e.indicative_yield.millionths();
            assert!(
                y > 0 && y < 200_000,
                "{}'s indicative yield {} is outside (0%, 20%)",
                e.symbol,
                y
            );
        }
    }

    /// The state figures are shares in range, cited, and keyed by states the
    /// state layer has rules for; by-state muni shares belong to funds that
    /// pay exempt interest and never sum past the whole.
    #[test]
    fn state_data_is_in_range_cited_and_keyed_by_modeled_states() {
        use crate::estimate::state_character;
        for e in CATALOG {
            let s = &e.state;
            assert!(
                (0..=1_000_000).contains(&s.us_government),
                "{}'s U.S.-obligation share is out of range",
                e.symbol
            );
            let by_state: i64 = s.exempt_by_state.iter().map(|(_, v)| v).sum();
            assert!(
                by_state <= 1_000_000,
                "{}'s by-state shares exceed 100%",
                e.symbol
            );
            assert!(
                s.exempt_by_state.is_empty() || e.mix.exempt > 0,
                "{} carries by-state muni shares but pays no exempt interest",
                e.symbol
            );
            for (code, share) in s.exempt_by_state {
                assert!(
                    state_character::rule(code).is_some(),
                    "{}: no state rule reads {code}",
                    e.symbol
                );
                assert!(*share > 0, "{}: a zero {code} share is noise", e.symbol);
            }
            let has_data = s.us_government > 0 || !s.exempt_by_state.is_empty();
            match s.source {
                Some(src) => assert!(
                    has_data && src.starts_with("https://") && !src.contains("example."),
                    "{}: a state source must be an issuer page and back a figure",
                    e.symbol
                ),
                None => assert!(!has_data, "{}'s state figures cite no source", e.symbol),
            }
        }
    }

    /// The capital-gain share by state (M.G.L. c. 62 § 2(a)(2)(J)) is
    /// recorded for every fund that holds tax-exempt state obligations:
    /// read from the issuer's notice, or marked unknown, never left to read
    /// as zero. A fund that holds none says so, and a notice share is in
    /// range, keyed by a modeled state, cited, and belongs to a fund whose
    /// mix pays capital gain dividends.
    #[test]
    fn muni_gain_shares_are_recorded_for_every_fund_holding_state_obligations() {
        use crate::estimate::state_character;
        for e in CATALOG {
            let holds_munis = e.mix.exempt > 0 || !e.state.exempt_by_state.is_empty();
            match e.state.muni_gains {
                MuniGains::NotHeld => assert!(
                    !holds_munis,
                    "{} holds state obligations: record its capital-gain share or mark it \
                     unknown",
                    e.symbol
                ),
                MuniGains::Unknown => assert!(
                    holds_munis,
                    "{} holds no state obligations, so its share is NotHeld, not unknown",
                    e.symbol
                ),
                MuniGains::Notice { by_state, source } => {
                    assert!(holds_munis && e.mix.capital_gain > 0, "{}", e.symbol);
                    assert!(
                        source.starts_with("https://") && !source.contains("example."),
                        "{} must cite the notice its share was read from",
                        e.symbol
                    );
                    for (code, share) in by_state {
                        assert!(state_character::rule(code).is_some(), "{code}");
                        assert!((1..=1_000_000).contains(share), "{}: {code}", e.symbol);
                    }
                }
            }
        }
        // Unknown is not zero.
        let vteb = CATALOG.iter().find(|e| e.symbol == "VTEB").unwrap();
        assert_eq!(vteb.state.muni_gains.share("MA"), None);
        assert_eq!(StateData::NONE.muni_gains.share("MA"), Some(0));
        let notice = MuniGains::Notice {
            by_state: &[("MA", 250_000)],
            source: "https://example.com/notice",
        };
        assert_eq!(
            (notice.share("MA"), notice.share("NY")),
            (Some(250_000), Some(0))
        );
    }

    /// Every private-activity share is in range, cited, refreshed with the
    /// catalog and listed once; a fund the main catalog carries must pay
    /// exempt interest there to carry one.
    #[test]
    fn private_activity_shares_are_in_range_cited_and_unique() {
        for (i, p) in PRIVATE_ACTIVITY.iter().enumerate() {
            assert!(
                (0..=1_000_000).contains(&p.share),
                "{}'s private-activity share is out of range",
                p.symbol
            );
            assert_eq!(
                p.as_of, CHARACTER_YEAR_END,
                "{} was not refreshed",
                p.symbol
            );
            assert!(
                p.source.starts_with("https://") && !p.source.contains("example."),
                "{} must cite the issuer document its share was read from",
                p.symbol
            );
            assert!(
                !PRIVATE_ACTIVITY[i + 1..]
                    .iter()
                    .any(|o| o.symbol == p.symbol),
                "duplicate private-activity symbol {}",
                p.symbol
            );
            if let Some(e) = CATALOG.iter().find(|e| e.symbol == p.symbol) {
                assert!(e.mix.exempt > 0, "{} pays no exempt interest", p.symbol);
            }
        }
        let listed = |symbol: &str| PRIVATE_ACTIVITY.iter().any(|p| p.symbol == symbol);
        assert!(listed("VTEB") && listed("MUB"));
        assert!(!listed("SGOV"), "absent means unknown");
    }

    /// The comparable map only ever points at catalog entries — a dangling
    /// reference would make the analysis skip a promised comparison.
    #[test]
    fn comparables_resolve_and_never_self_reference() {
        let known = |s: &str| CATALOG.iter().any(|e| e.symbol == s);
        for (held, peers) in COMPARABLES {
            assert!(known(held), "comparable key {held} is not in the catalog");
            assert!(!peers.is_empty(), "{held} maps to no peers");
            for p in *peers {
                assert!(known(p), "{held}'s comparable {p} is not in the catalog");
                assert_ne!(held, p, "{held} compares to itself");
            }
        }
    }
}
