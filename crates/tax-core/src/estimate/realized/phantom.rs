//! The lot history a provider's replay starts from, the holdings it is
//! checked against, and the lots the replay holds that the broker does not
//! (phantom lots), by class.

use super::*;

/// A year whose capture predates feeds the provider registers: rows only
/// those feeds record (an option event, a transfer in kind) are not in the
/// replay for that year.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FeedGap {
    pub year: u16,
    /// The missing feeds' schemas, sorted.
    pub feeds: Vec<String>,
}

/// A provider's captures around the tax year: what the engine replays to
/// find the lots `trades` close (IRC § 1222) and the washes that cross the
/// year boundary (§ 1091, § 1223(3)).
#[derive(Debug, Clone)]
pub struct LotHistory {
    /// The tax year the provider's `trades` belong to. It bounds the
    /// year-end reading of the open lots and how far into `later` a
    /// replacement can sit.
    pub year: u16,
    /// The trades of the captures of the years before `year`,
    /// chronological, contiguous back to `gap`. Replayed for their lots and
    /// wash deferrals; their sales are not this year's.
    pub earlier: Vec<Trade>,
    /// Where `earlier` stops: the latest prior year with no readable capture.
    pub gap: HistoryGap,
    /// The trades of the next year's capture. Only openings within the wash
    /// window of the year end are read, as replacements.
    pub later: Vec<Trade>,
    /// The [`ProviderTrades::wash_only`] trades of the captures `earlier`
    /// comes from, chronological: an earlier year's retirement purchase
    /// replaces a loss sold in the first days of the year, and the earlier
    /// years' own washes use it up in order.
    pub earlier_wash_only: Vec<WashOnlyTrade>,
    /// The next year's [`ProviderTrades::wash_only`] trades. Only
    /// purchases within the wash window of the year end are read.
    pub later_wash_only: Vec<WashOnlyTrade>,
    /// Whether the next year's capture was read.
    pub next_year: NextYear,
    /// What the provider's positions capture says it held: the evidence the
    /// lots carried in from `earlier` are reconciled against.
    pub holdings: Holdings,
    /// The years read (the earlier ones and `year` itself) whose capture
    /// predates a feed the provider registers, oldest first. A lot the
    /// replay still holds across such a year may have left by a row only
    /// the missing feed records, so the phantom warnings name them.
    pub feed_gaps: Vec<FeedGap>,
}

/// The holdings evidence for one provider's carried lots, as the reader
/// found it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Holdings {
    /// A positions capture the trades cover: between the year start and its
    /// day, every trade of the provider is in a capture the engine reads.
    Snapshot(HeldBook),
    /// No usable capture, and why. The carried lots are kept as they are,
    /// and named as unverified.
    Unverified(UnverifiedReason),
}

/// Why carried lots could not be checked against holdings.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub enum UnverifiedReason {
    /// The provider has no positions capture.
    NoCapture,
    /// No capture falls where the trades captures cover every trade
    /// between it and the year start.
    OutsideCoverage,
    /// The capture has no per-symbol holdings feed (account totals only).
    NoPerSymbolFeed { as_of: String },
    /// The capture's per-symbol feed was page-capped: an unlisted symbol
    /// would read as sold.
    PageCapped { as_of: String },
    /// The capture file does not parse, or is not a tagged snapshot.
    Unreadable { as_of: String },
    /// The capture carries no option positions.
    NoOptionFeed { as_of: String },
    /// An option row has no contract identity, so it could be any carried
    /// contract.
    UnkeyedOptionRow { as_of: String },
    /// A holding's quantity does not parse.
    UnparsedQuantity { as_of: String },
    /// A trade of the symbol is undated, so the quantity between the
    /// capture and the year start is unknown.
    UndatedTrade,
    /// The capture does not tag its rows with their accounts, so it cannot
    /// say what one account other than the default held.
    NoAccountTags { as_of: String },
}

impl UnverifiedReason {
    pub fn label(&self) -> &'static str {
        match self {
            UnverifiedReason::NoCapture => "no_capture",
            UnverifiedReason::OutsideCoverage => "outside_coverage",
            UnverifiedReason::NoPerSymbolFeed { .. } => "no_per_symbol_feed",
            UnverifiedReason::PageCapped { .. } => "page_capped",
            UnverifiedReason::Unreadable { .. } => "unreadable",
            UnverifiedReason::NoOptionFeed { .. } => "no_option_feed",
            UnverifiedReason::UnkeyedOptionRow { .. } => "unkeyed_option_row",
            UnverifiedReason::UnparsedQuantity { .. } => "unparsed_quantity",
            UnverifiedReason::UndatedTrade => "undated_trade",
            UnverifiedReason::NoAccountTags { .. } => "no_account_tags",
        }
    }
}

impl std::fmt::Display for UnverifiedReason {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            UnverifiedReason::NoCapture => write!(f, "no positions capture"),
            UnverifiedReason::OutsideCoverage => write!(
                f,
                "no positions capture falls where the trades captures cover every trade \
                 between it and the year start"
            ),
            UnverifiedReason::NoPerSymbolFeed { as_of } => write!(
                f,
                "the positions capture of {as_of} has no per-symbol holdings feed"
            ),
            UnverifiedReason::PageCapped { as_of } => write!(
                f,
                "the positions capture of {as_of} has a page-capped per-symbol feed"
            ),
            UnverifiedReason::Unreadable { as_of } => {
                write!(f, "the positions capture of {as_of} is unreadable")
            }
            UnverifiedReason::NoOptionFeed { as_of } => write!(
                f,
                "the positions capture of {as_of} has no option positions, so carried \
                 option lots are not checked"
            ),
            UnverifiedReason::UnkeyedOptionRow { as_of } => write!(
                f,
                "the positions capture of {as_of} has an option row with no contract \
                 identity, so carried option lots are not checked"
            ),
            UnverifiedReason::UnparsedQuantity { as_of } => write!(
                f,
                "the positions capture of {as_of} lists a quantity that does not parse"
            ),
            UnverifiedReason::UndatedTrade => write!(
                f,
                "an undated trade leaves the quantity between the capture and the year \
                 start unknown"
            ),
            UnverifiedReason::NoAccountTags { as_of } => write!(
                f,
                "the positions capture of {as_of} does not tag its rows with their accounts"
            ),
        }
    }
}

/// What one positions capture held, per symbol.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HeldBook {
    /// The capture's day, ISO `YYYY-MM-DD`.
    pub as_of: String,
    /// Equity symbol → signed quantity in millionths (a short reads
    /// negative). A symbol the capture does not list was held at zero.
    pub equities: BTreeMap<String, i64>,
    /// Option contract key (the key the trades lifts give the contract) →
    /// signed contracts in millionths, or why the capture cannot check
    /// option lots (they are then not reconciled).
    pub options: Result<BTreeMap<String, i64>, UnverifiedReason>,
    /// Symbols the capture lists with a quantity that does not parse: held,
    /// but by how much is unknown, so they are not reconciled.
    pub unknown: BTreeSet<String>,
    /// The other accounts of the provider's login the capture tags its rows
    /// with, each its own book (the engine keeps one FIFO book per account,
    /// [`Trade::account`]). Empty for a capture that reads one account.
    pub accounts: BTreeMap<String, HeldBook>,
    /// The capture tags its rows with their accounts. An untagged capture
    /// cannot bound a non-default account's lots.
    pub tagged: bool,
    /// The numbers its rows mark as the login's default account: a
    /// trades row naming one of them belongs to the default book.
    pub default_accounts: BTreeSet<String>,
}

/// A lot carried in from an earlier year that was gone by the year start.
/// Either the holdings evidence ruled it out — closed at the boundary as an
/// unknown disposition: not a sale (no gain or loss, no Form 8949 row) and
/// not replacement capacity for a wash — or it is an option that expired
/// before the year with no closing row, listed as it is
/// ([`PhantomClass::ExpiredBefore`]): its own year's to resolve, so the
/// replay leaves it alone.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PhantomLot {
    pub provider: String,
    pub symbol: String,
    /// Opened by a sell (a short sale or a written option).
    pub short: bool,
    /// The opening trade's date.
    pub opened: String,
    /// Positive millionths.
    pub quantity: i64,
    /// The cash outlay the shares carried: positive for a long lot's cost,
    /// negative for a short's proceeds.
    pub basis: Amount,
    pub expires: Option<String>,
    /// What the lot's dates say about how it left.
    pub class: PhantomClass,
    /// The years it could have left in whose capture predates a feed the
    /// provider registers ([`LotHistory::feed_gaps`]): a row only that feed
    /// records may be its disposition. Empty when every such capture
    /// carries every feed.
    pub feed_gap_years: Vec<u16>,
}

/// How a phantom lot most likely left, read from its expiry against the
/// year. [`PhantomClass::ExpiresInYear`] and [`PhantomClass::Unrecorded`]
/// leave a question the captures cannot answer ([`PhantomClass::asks`]);
/// [`PhantomClass::ExpiredBefore`] is information.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum PhantomClass {
    /// An option expiring during the year that the positions capture rules
    /// out, with no expiration, exercise or assignment row before the
    /// capture. It expired, or was exercised or assigned, and if that
    /// happened in the year its premium is realized on this year's return.
    ExpiresInYear,
    /// Shares, or an option expiring after the year, that the positions
    /// capture rules out. A long left by a route the order feed does not
    /// record (a transfer out, a corporate action, an exercise or
    /// assignment that delivered the shares). A short is a sale the replay
    /// booked as opening one, because the shares it sold arrived by such a
    /// route or before the lot history starts.
    Unrecorded,
    /// An option that expired before the year with no closing row. It left
    /// by expiry, or by an exercise or assignment at it, in an earlier
    /// year, whose return its premium belonged to; it moves no figure of
    /// this year.
    ExpiredBefore,
}

impl PhantomClass {
    /// The class of a lot carried into `year`, from its option expiry.
    pub fn of(expires: Option<&str>, year: u16) -> PhantomClass {
        let year_start = format!("{year}-01-01");
        let year_end = format!("{year}-12-31");
        match expires.filter(|e| !e.is_empty()) {
            Some(e) if e < year_start.as_str() => PhantomClass::ExpiredBefore,
            Some(e) if e <= year_end.as_str() => PhantomClass::ExpiresInYear,
            _ => PhantomClass::Unrecorded,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            PhantomClass::ExpiresInYear => "expires_in_year",
            PhantomClass::Unrecorded => "unrecorded_route",
            PhantomClass::ExpiredBefore => "expired_before_year",
        }
    }

    /// Whether the lot leaves a question the captures cannot answer: how
    /// and when it left.
    pub fn asks(self) -> bool {
        self != PhantomClass::ExpiredBefore
    }

    /// What the class's lots are, after their count: the class line of the
    /// text view.
    pub fn summary(self) -> &'static str {
        match self {
            PhantomClass::ExpiresInYear => {
                "option lot(s) expiring in the year with no event row (can change the figure)"
            }
            PhantomClass::Unrecorded => {
                "lot(s) that left, or a short's shares that arrived, by a route the order feed \
                 does not record"
            }
            PhantomClass::ExpiredBefore => {
                "option lot(s) that expired before the year (no figure moves)"
            }
        }
    }
}

/// One symbol's phantom lots of one direction and class, across the books
/// that carried it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PhantomGroup {
    pub symbol: String,
    pub short: bool,
    pub class: PhantomClass,
    pub lots: usize,
    /// Positive millionths.
    pub quantity: i64,
    /// Σ [`PhantomLot::basis`].
    pub basis: Amount,
    /// The book ids, sorted.
    pub books: Vec<String>,
    /// The earliest and latest opening dates.
    pub opened_from: String,
    pub opened_to: String,
    pub expires: Option<String>,
}

/// The phantom lots grouped by symbol, direction and class, the largest
/// basis first (by magnitude: a short's basis is its proceeds, negative),
/// ties by symbol.
pub fn phantom_groups<'a>(lots: impl IntoIterator<Item = &'a PhantomLot>) -> Vec<PhantomGroup> {
    let mut by: BTreeMap<(&str, bool, PhantomClass), PhantomGroup> = BTreeMap::new();
    for lot in lots {
        let g = by
            .entry((lot.symbol.as_str(), lot.short, lot.class))
            .or_insert_with(|| PhantomGroup {
                symbol: lot.symbol.clone(),
                short: lot.short,
                class: lot.class,
                lots: 0,
                quantity: 0,
                basis: Amount::ZERO,
                books: Vec::new(),
                opened_from: lot.opened.clone(),
                opened_to: lot.opened.clone(),
                expires: lot.expires.clone(),
            });
        g.lots += 1;
        g.quantity += lot.quantity;
        g.basis += lot.basis;
        if let Err(at) = g.books.binary_search(&lot.provider) {
            g.books.insert(at, lot.provider.clone());
        }
        if lot.opened < g.opened_from {
            g.opened_from = lot.opened.clone();
        }
        if lot.opened > g.opened_to {
            g.opened_to = lot.opened.clone();
        }
    }
    let mut groups: Vec<PhantomGroup> = by.into_values().collect();
    groups.sort_by(|a, b| {
        b.basis
            .abs()
            .cmp(&a.basis.abs())
            .then_with(|| a.symbol.cmp(&b.symbol))
            .then_with(|| a.short.cmp(&b.short))
    });
    groups
}

/// Phantom lots totalled: one class's, or one book's.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct PhantomSum {
    pub lots: usize,
    /// Distinct symbols.
    pub symbols: usize,
    /// Positive millionths.
    pub quantity: i64,
    /// The long lots' cost (positive) and the short lots' proceeds
    /// (negative), apart: netting them would hide both.
    pub long_basis: Amount,
    pub short_basis: Amount,
}

impl PhantomSum {
    pub fn of<'a>(lots: impl IntoIterator<Item = &'a PhantomLot>) -> PhantomSum {
        let mut sum = PhantomSum::default();
        let mut symbols: BTreeSet<&str> = BTreeSet::new();
        for lot in lots {
            sum.lots += 1;
            sum.quantity += lot.quantity;
            if lot.short {
                sum.short_basis += lot.basis;
            } else {
                sum.long_basis += lot.basis;
            }
            symbols.insert(lot.symbol.as_str());
        }
        sum.symbols = symbols.len();
        sum
    }
}

/// Each class present among `lots` with its totals, in [`PhantomClass`]
/// order.
pub fn phantom_classes(lots: &[PhantomLot]) -> Vec<(PhantomClass, PhantomSum)> {
    let classes: BTreeSet<PhantomClass> = lots.iter().map(|l| l.class).collect();
    classes
        .into_iter()
        .map(|c| (c, PhantomSum::of(lots.iter().filter(|l| l.class == c))))
        .collect()
}
