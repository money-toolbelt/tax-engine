//! Section 1256 contracts: which instruments are, and the 60/40 split of
//! their net gain or loss.

use super::*;

/// The state of the next year's capture, as the reader found it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NextYear {
    Read,
    /// No capture yet: the year has not started, or was never pulled.
    Missing,
    /// The capture exists but cannot be read; a December loss replaced in
    /// January goes unseen, and a warning names the file.
    Unreadable,
}

impl NextYear {
    pub fn label(self) -> &'static str {
        match self {
            NextYear::Read => "read",
            NextYear::Missing => "missing",
            NextYear::Unreadable => "unreadable",
        }
    }
}

/// An instrument as the adapter lifted it: the symbol (the canonical option
/// contract key for options) and whether it is an option.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Instrument {
    pub symbol: String,
    pub is_option: bool,
}

/// Why an instrument is a § 1256 contract (IRC § 1256(b)(1)).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Section1256Kind {
    /// A nonequity option on a broad-based index (§ 1256(g)(3)).
    IndexOption,
    /// A regulated futures contract (§ 1256(g)(1)).
    Future,
    /// An option on a futures contract — also a nonequity option.
    FutureOption,
}

impl Section1256Kind {
    pub fn label(self) -> &'static str {
        match self {
            Section1256Kind::IndexOption => "broad-based index option",
            Section1256Kind::Future => "futures contract",
            Section1256Kind::FutureOption => "futures option",
        }
    }
}

/// Option roots of cash-settled broad-based index options: Cboe S&P 500
/// (with weeklies, PM-settled and the mini XSP), Nasdaq-100 (with the
/// reduced-value XND), Russell 2000 (with the mini MRUT), VIX, the Dow, the
/// S&P 100, MSCI EAFE/EM. A recognizer, not the statute: an unlisted index
/// product reads as an equity option, so the list grows when a new product
/// shows up. ETF options (SPY, QQQ, IWM) and leveraged-ETF options (SPXL,
/// UVIX) are EQUITY options, not § 1256, and are deliberately absent. Not
/// year-specific: § 1256 is statute, not an annual parameter.
pub(super) const BROAD_INDEX_OPTION_ROOTS: &[&str] = &[
    "SPX", "SPXW", "SPXPM", "XSP", "NDX", "NDXP", "XND", "RUT", "RUTW", "MRUT", "VIX", "VIXW",
    "DJX", "OEX", "XEO", "MXEA", "MXEF",
];

/// Classify an instrument as a § 1256 contract from its lifted symbol. The
/// root is the symbol's first token: the chain of an option contract key
/// (`SPX 2026-12-18 call 5000.00`) or of a strategy key (`SPX [..]`), the
/// ticker of an equity. A leading `/` is the futures convention (`/ESZ26`;
/// `./` prefixes a futures option), and every such instrument is § 1256.
/// Index roots count only for OPTIONS: an index itself is not tradable, and
/// a same-named equity ticker must not be misread.
pub fn section_1256_kind(symbol: &str, is_option: bool) -> Option<Section1256Kind> {
    let root = symbol.split_whitespace().next().unwrap_or("");
    if root.strip_prefix("./").is_some_and(|r| !r.is_empty()) {
        return Some(Section1256Kind::FutureOption);
    }
    if root.strip_prefix('/').is_some_and(|r| !r.is_empty()) {
        return Some(if is_option {
            Section1256Kind::FutureOption
        } else {
            Section1256Kind::Future
        });
    }
    let upper = root.to_ascii_uppercase();
    (is_option && BROAD_INDEX_OPTION_ROOTS.contains(&upper.as_str()))
        .then_some(Section1256Kind::IndexOption)
}

/// The § 1256 contracts in the year's captures and how the figure treats
/// them. Their net P/L on the year's closes (expiries, cash settlements and
/// offsetting trades alike, § 1256(c)(1)) leaves the holding-period split
/// and is 60% long-term / 40% short-term (§ 1256(a)(3)); they are outside
/// the § 1091 scan (§ 1256(f)(5)). Lots still open at the year end are not
/// marked to market (§ 1256(a)(1)): no capture holds their Dec 31 value.
#[derive(Debug, Clone, Default)]
pub struct Section1256 {
    /// One entry per (provider, root, kind), sorted.
    pub instruments: Vec<Section1256Instrument>,
    /// Valid trade rows on § 1256 instruments.
    pub trade_rows: usize,
    /// Non-trade rows (expirations/assignments) on § 1256 instruments.
    pub non_trade_rows: usize,
    /// Net P/L of the year's closed § 1256 slices (Form 6781 line 3): Σ
    /// [`Pair::gain`] over the pairs whose `section_1256` is set. No § 1091
    /// adjustment rides them, so it is also their cash P/L.
    pub matched_pl: Amount,
    /// The 60% of `matched_pl` in `long_term` (Form 6781 line 9), rounded
    /// half away from zero to the cent.
    pub long_term: Amount,
    /// The rest of `matched_pl`, in `short_term` (Form 6781 line 8).
    pub short_term: Amount,
    /// Closed § 1256 slices of the year.
    pub pairs: usize,
    /// Of those, the slices whose lot was opened before the year. A lot
    /// open at an earlier year's end was marked to market then
    /// (§ 1256(a)(1)), and § 1256(a)(2) adjusts this year's gain by that
    /// mark; the captures hold no mark, so their P/L runs from the cost.
    pub carried_pairs: usize,
    /// The P/L of `carried_pairs`, inside `matched_pl`.
    pub carried_pl: Amount,
    /// § 1256 lots still open (not past expiry) at capture end. § 1256(a)(1)
    /// marks them to market at the year's last business day; with no value
    /// for that day the engine carries them as untaxed basis.
    pub open_lots: usize,
    /// The cash those open lots carry, inside `open_cost_basis` (positive
    /// for a long's cost, negative for a written option's premium).
    pub open_basis: Amount,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Section1256Instrument {
    pub provider: String,
    /// The symbol's root (`SPX`, `/ESZ26`).
    pub root: String,
    pub kind: Section1256Kind,
    pub trade_rows: usize,
    pub non_trade_rows: usize,
    /// The year's closed slices on this instrument.
    pub pairs: usize,
    /// Their net P/L, inside [`Section1256::matched_pl`].
    pub pl: Amount,
}

/// The 60% long-term part of a net § 1256 gain or loss (§ 1256(a)(3)),
/// rounded half away from zero to the cent; the caller's 40% is the rest,
/// so the two always sum to the net. Statute, not a yearly parameter.
pub fn section_1256_long_part(net: Amount) -> Amount {
    prorate(net, 60, 100)
}

/// The realized gain of the pairs NOT on a § 1256 contract, by holding
/// period: (short-term, long-term), an Unknown term counting as short.
pub(super) fn holding_period_sums<'a>(
    pairs: impl IntoIterator<Item = &'a Pair>,
) -> (Amount, Amount) {
    let (mut short, mut long) = (Amount::ZERO, Amount::ZERO);
    for pair in pairs.into_iter().filter(|p| p.section_1256.is_none()) {
        if pair.term == Term::Long {
            long += pair.gain();
        } else {
            short += pair.gain();
        }
    }
    (short, long)
}

/// The realized figure by character over a subset of the year's pairs (a
/// date window): (short-term, long-term). A pair on a § 1256 contract
/// leaves the holding-period split: those pairs' net is split 60% long /
/// 40% short (§ 1256(a)(3), Form 6781 lines 7–9). Every other pair goes by
/// its [`Pair::term`] (an Unknown term counts as short). The year's own
/// figure takes its § 1256 part from [`RealizedYtd::section_1256`] instead,
/// where that net is computed once.
pub fn split_by_character<'a>(pairs: impl IntoIterator<Item = &'a Pair>) -> (Amount, Amount) {
    let pairs: Vec<&Pair> = pairs.into_iter().collect();
    let (short, long) = holding_period_sums(pairs.iter().copied());
    let s1256: Amount = pairs
        .iter()
        .filter(|p| p.section_1256.is_some())
        .map(|p| p.gain())
        .sum();
    let s1256_long = section_1256_long_part(s1256);
    (short + s1256 - s1256_long, long + s1256_long)
}

/// (trade rows, non-trade rows, closed slices, their P/L) per (provider,
/// root, kind), folded into [`Section1256::instruments`] at the end.
pub(super) type Section1256Tally =
    std::collections::BTreeMap<(String, String, Section1256Kind), (usize, usize, usize, Amount)>;

pub(super) fn root_of(symbol: &str) -> String {
    symbol.split_whitespace().next().unwrap_or("").to_string()
}
