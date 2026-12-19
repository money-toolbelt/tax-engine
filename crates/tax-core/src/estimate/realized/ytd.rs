//! The year's realized-gains analysis the engine returns: the matched
//! pairs, the lots still open, the history read and the cash checks.

use super::*;

/// The year's realized-gains analysis over every captured provider.
#[derive(Debug, Clone)]
pub struct RealizedYtd {
    /// Realized P/L of the matched pairs whose [`Pair::term`] is not
    /// Long (an Unknown holding period counts here), plus the 40% of the
    /// § 1256 net ([`Section1256::short_term`]).
    pub short_term: Amount,
    /// Realized P/L of the matched pairs held more than a year (§ 1222),
    /// counting lots opened in earlier years' captures, plus the 60% of the
    /// § 1256 net ([`Section1256::long_term`]).
    pub long_term: Amount,
    /// VALID TRADE rows considered across providers.
    pub trades: usize,
    /// Closing↔lot match events (a close consuming two lots counts twice).
    pub matched_pairs: usize,
    /// CLOSING rows with any portion no OPENING could be matched to.
    pub unmatched_closes: usize,
    /// Closing cash flow excluded from the P/L because it could not be paired
    /// (unmatched closes' unmatched share + sign-violating closes).
    pub excluded_cash_flow: Amount,
    /// The unmatched closes' share of `excluded_cash_flow`, which the
    /// unmatched-closes warning names; the rest is the sign violations'.
    pub unmatched_cash: Amount,
    /// Remaining net cash outlay of lots still open at the end of the capture
    /// (a long lot contributes its unreturned cost positively; an open short's
    /// proceeds contribute negatively). Carried, not taxed.
    pub open_cost_basis: Amount,
    /// Net premium cash of option lots past their expiration that the
    /// capture cannot resolve (no closing order and no expiration, exercise
    /// or assignment event visible — worthless expiry cannot be told apart
    /// from assignment). Equals the would-be P/L under the worthless-expiry
    /// reading; deliberately NOT in `short_term`, and named in `warnings[]`.
    /// A multi-leg order is apportioned between its legs and is not here.
    pub unresolved_options: Amount,
    /// The expired, unresolved option lots behind that figure.
    pub unresolved_option_lots: usize,
    /// Rows skipped for a non-VALID status.
    pub skipped_invalid: usize,
    /// Rows excluded by the sign/shape validation (same-sign quantity and
    /// cash, or a zero quantity).
    pub sign_violations: usize,
    /// The books the figure is computed from (its scope): one per provider,
    /// and one per further account of a provider that tags its rows.
    pub providers: Vec<String>,
    /// How each book is shown (`crate::books`): book id → label.
    pub labels: BTreeMap<String, String>,
    /// The § 1091 wash-sale analysis over the whole household book (all
    /// providers and accounts the capture sees, their retirement accounts'
    /// purchases included) — `short_term` and `long_term` above are ALREADY
    /// adjusted by `deferred_into_open_basis` and `disallowed_by_retirement`,
    /// each disallowance in the term of the sale it was disallowed on.
    pub wash_sales: WashSales,
    /// The § 1256 contracts (Form 6781) and their 60/40 split, stated in
    /// the `realized_section_1256` warning when anything is found.
    pub section_1256: Section1256,
    /// Every matched slice: one lot (or the part of it) closed by one
    /// trade, with its § 1091 adjustments and its holding period. Σ
    /// [`Pair::gain`] over the pairs is `short_term + long_term`. The Form
    /// 8949 export (`crate::export::rows`) writes one row per pair outside
    /// § 1256; the § 1256 pairs go on Form 6781, so the rows plus
    /// `section_1256.matched_pl` equal the figure. The year's sales only.
    pub pairs: Vec<Pair>,
    /// The lots open at the end of the year, one entry per run of shares
    /// with one basis and one holding period. Σ ([`OpenLot::cost`] +
    /// [`OpenLot::wash_basis`]) is `open_cost_basis`.
    pub open_lots: Vec<OpenLot>,
    /// Lots carried in from earlier years that were gone by the year start:
    /// those the holdings evidence ruled out, closed at the boundary as an
    /// unknown disposition, and the options that expired before the year
    /// with no closing row. In no figure and no row; each carries its
    /// [`PhantomClass`], and the warnings name them by symbol
    /// (`realized_phantom_lots` for the classes that ask,
    /// `realized_phantom_lots_expired` for the expired options).
    pub phantom_lots: Vec<PhantomLot>,
    /// Shares moved between accounts in kind (ACATS), one entry per transfer
    /// out: where the lots went and how the receiving side was found. No
    /// transfer is a sale; an unmatched one is named, never booked.
    pub transfers: Vec<TransferRecord>,
    /// Incoming transfers no sending side was found for: their shares have
    /// no basis here.
    pub unmatched_incoming: Vec<TransferRecord>,
    /// The splits and reverse splits the books' rows carried, as applied
    /// (the `split` submodule). One with any problem is named in the
    /// `realized_splits` warning.
    pub splits: Vec<SplitRecord>,
    /// Every provider's transfer fees ([`ProviderTrades::transfer_fees`]).
    pub transfer_fees: Vec<TransferFee>,
    /// Rows left out because their account is tax-advantaged, per account
    /// kind, across providers.
    pub sheltered_rows: BTreeMap<String, usize>,
    /// Rows left out because their account is registered to someone other
    /// than the household, per account kind, across providers.
    pub other_registration_rows: BTreeMap<String, usize>,
    /// Rows left out because their account is a 529 education account, per
    /// account kind, across providers.
    pub education_rows: BTreeMap<String, usize>,
    /// Rows left out because their account-tax stamp is incomplete, per
    /// account kind, across providers.
    pub unstamped_rows: BTreeMap<String, usize>,
    /// The lot history each provider's figure was computed with.
    pub history: Vec<ProviderHistory>,
    pub warnings: Vec<Warning>,
}

/// Shares of one lot open at the end of the year, with one basis and one
/// holding period: what the next year's sale of them starts from.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OpenLot {
    pub provider: String,
    pub symbol: String,
    /// Opened by a sell (a short sale or a written option).
    pub short: bool,
    /// The opening trade's date.
    pub opened: String,
    /// Positive millionths.
    pub quantity: i64,
    /// The cash outlay these shares still carry: positive for a long lot's
    /// cost, negative for an open short's proceeds.
    pub cost: Amount,
    /// Loss disallowed on a washed sale and deferred into these shares
    /// (§ 1091(d)), from this year or an earlier one.
    pub wash_basis: Amount,
    /// Days of holding period taken on from the washed shares (§ 1223(3)).
    pub wash_tacked_days: i64,
    /// The option's expiration, when it is one.
    pub expires: Option<String>,
}

impl OpenLot {
    /// The date the holding period runs from: `opened`, moved back by the
    /// tacked days. A short position has none until it is covered.
    pub fn acquired(&self) -> Option<String> {
        if self.short {
            return None;
        }
        iso_days(&self.opened)
            .and_then(|day| iso_from_days(day - self.wash_tacked_days))
            .or_else(|| Some(self.opened.clone()))
    }

    /// The last day a sale is still short-term (the first anniversary of
    /// [`OpenLot::acquired`]); a sale after it is long-term (§ 1222).
    pub fn short_term_through(&self) -> Option<String> {
        anniversary(&self.acquired()?)
    }
}

/// One provider's lot history: which years the engine replayed, where it
/// stopped, and how many of the year's sales still found no lot.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProviderHistory {
    pub provider: String,
    /// The earliest year whose capture was replayed (`None`: no earlier
    /// capture).
    pub from_year: Option<u16>,
    /// Where the history stops (`None` when no history was looked up).
    pub gap: Option<HistoryGap>,
    /// The year's sales closing a lot from an earlier year's capture.
    pub prior_lots_closed: usize,
    /// The year's closes with no matched opening.
    pub unmatched_closes: usize,
    /// The provider's trades in the next year's capture that the engine read
    /// as replacements.
    pub later_openings: usize,
    /// The next year's capture (`None` when no history was looked up).
    pub next_year: Option<NextYear>,
    /// The tax year the history was read around (`None`: no history).
    pub year: Option<u16>,
    /// The day of the positions capture the carried lots were reconciled
    /// against (`None`: no usable capture, or nothing carried).
    pub holdings_as_of: Option<String>,
    /// The carried shares closed as an unknown disposition (the options
    /// that expired before the year, listed but not closed, are not in it).
    pub phantom: PhantomTotals,
    /// The read years whose capture predates a feed the provider
    /// registers ([`LotHistory::feed_gaps`]; empty with no history).
    pub feed_gaps: Vec<FeedGap>,
    /// Carried symbols the evidence could not check, and why (`None`: every
    /// carried symbol was checked, or nothing was carried).
    pub unverified: Option<Unverified>,
    /// The adapter's sentence on what its feed does not record (the
    /// provider's [`ProviderTrades::caveat`]), for the phantom warning.
    pub caveat: Option<String>,
    /// Instruments whose year's trades net to zero, with no lot carried
    /// into the year, that the book still holds lots on at the year end.
    pub flat_with_open_lots: usize,
    /// The cash check (`None` when no lot history was read).
    pub cash_check: Option<CashCheck>,
}

/// A provider's year realizes the cash its trades moved, adjusted for the
/// lots at either end: its cash P/L equals its net trading cash, less the
/// basis of the lots it carried into the year and closed, plus the cash in
/// the lots it opened and still holds at the engine's clock, plus the lot
/// cash transfers moved in, net of what they moved out. An account flat at
/// both ends with no transfer (no lot carried in once the phantom guard has
/// run, none held at the clock) has none of these adjustments. The figures side by side, and
/// what the book could not resolve.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CashCheck {
    /// The year's matched pairs' cash P/L, before § 1091 (a wash
    /// adjustment moves P/L between sales; it moves no cash).
    pub realized: Amount,
    /// The signed cash of every trade row of the year, an exercise or
    /// assignment's share leg included.
    pub net_cash: Amount,
    /// The signed cash the year drew out of the lots carried into it: what
    /// they held entering the year less what they still hold at the clock
    /// (a long's basis is negative cash). A carried option that expired
    /// unresolved this year counts as drawn, as a year-opened one does.
    pub carried: Amount,
    /// The signed cash still in the lots the year opened and holds at the
    /// clock (a long's cost is negative cash).
    pub held: Amount,
    /// The signed lot cash the year's transfers in kind moved into the
    /// account, less what they moved out (a long's basis is negative cash):
    /// lots that arrive realize their basis when sold, and lots that leave
    /// take their cost with them, with no trading cash either way.
    pub transferred: Amount,
    /// No lot carried in, none held at the clock and none transferred:
    /// `carried`, `held` and `transferred` are zero, and the warning keeps
    /// the flat account's wording.
    pub flat: bool,
    /// Option lots past expiry the book could not resolve.
    pub unresolved_lots: usize,
    /// Their remaining premium (signed cash).
    pub unresolved_cash: Amount,
    /// Closes no lot was found for.
    pub unmatched_closes: usize,
    /// The cash of those closes' unmatched shares.
    pub unmatched_cash: Amount,
}

impl CashCheck {
    /// The gap past which the check fires: rounding across a year of
    /// pro-rata slices stays far below it, and a missed trade does not.
    pub const TOLERANCE: Amount = Amount::from_cents(5_000);

    /// What the year should have realized: net trading cash, plus the cash
    /// drawn from carried lots, less the cash still in the year's own, plus
    /// the lot cash transfers moved in (net of what they moved out).
    pub fn expected(&self) -> Amount {
        self.net_cash + self.carried - self.held + self.transferred
    }

    /// Realized less expected (less net cash, for a flat account).
    pub fn difference(&self) -> Amount {
        self.realized - self.expected()
    }

    pub fn fires(&self) -> bool {
        self.difference().abs() > Self::TOLERANCE
    }
}

/// One provider's carried shares closed as an unknown disposition.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct PhantomTotals {
    /// Symbols with any phantom shares.
    pub symbols: usize,
    /// Shares and contracts together, in millionths.
    pub quantity: i64,
    /// The cash outlay they carried ([`PhantomLot::basis`]).
    pub basis: Amount,
}

/// Carried symbols left unreconciled.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Unverified {
    pub symbols: usize,
    /// Each cause once, sorted.
    pub reasons: Vec<UnverifiedReason>,
}

/// One matched slice: `quantity` of one opening lot closed by one trade.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Pair {
    pub provider: String,
    pub symbol: String,
    /// The opening trade's date.
    pub opened: String,
    /// The closing trade's date.
    pub closed: String,
    /// Positive millionths.
    pub quantity: i64,
    /// The opening trade's cash for this slice (signed, net of fees).
    pub open_cash: Amount,
    /// The closing trade's cash for this slice (signed, net of fees).
    pub close_cash: Amount,
    /// The lot was opened by a sell (a short sale or a written option).
    pub short_sale: bool,
    /// The holding period, from [`Pair::acquired`] to `closed`.
    pub term: Term,
    /// The instrument is a § 1256 contract (Form 6781, not Form 8949).
    pub section_1256: Option<Section1256Kind>,
    /// The loss on this slice that § 1091 disallows (zero or positive).
    pub wash_disallowed: Amount,
    /// Loss disallowed on an EARLIER sale and deferred into this slice's
    /// lot as a replacement: it raises this slice's basis (zero or positive).
    pub wash_basis: Amount,
    /// Days of holding period this slice takes on from the washed shares
    /// whose loss it absorbed (IRC § 1223(3); Pub 550, "Wash Sales": the
    /// new shares' holding period includes the old ones'). Zero unless
    /// `wash_basis` came from a long-side wash. A chain adds up: the washed
    /// shares' own tacked days ride along.
    pub wash_tacked_days: i64,
    /// The capture the closing trade came from. Only [`Span::Year`] pairs
    /// leave the engine; the earlier years' are replayed for their washes.
    pub span: Span,
    /// The slice was closed by an option exercise or assignment: no sale,
    /// no gain or loss — its premium moved into the share leg. Kept in the
    /// lot's share order for the wash pass, which never reads it as
    /// replacement capacity; it never leaves the engine.
    pub transfer: bool,
    /// The splits since the closing trade, when the replay restated its
    /// quantity in the instrument's newer shares ([`Trade::restated`]):
    /// `quantity` is in those shares, [`Pair::traded_quantity`] what was
    /// sold.
    pub restated: Option<Ratio>,
}

impl Pair {
    /// The acquisition date the holding period runs from. A short sale's
    /// property is acquired when the position is covered, so the closing
    /// date (the Form 8949 instructions for short sales). A replacement
    /// slice's date moves back by its [`Pair::wash_tacked_days`] (§ 1223(3)),
    /// so Form 8949 column (b) agrees with the row's box.
    pub fn acquired(&self) -> String {
        if self.short_sale {
            return self.closed.clone();
        }
        iso_days(&self.opened)
            .filter(|_| self.wash_tacked_days > 0)
            .and_then(|day| iso_from_days(day - self.wash_tacked_days))
            .unwrap_or_else(|| self.opened.clone())
    }

    /// Splits the slice at `at` shares (0 < at < quantity): `self` keeps
    /// the first `at`, the returned pair holds the rest. Every amount is
    /// prorated by quantity with the remainder on the second part, so the
    /// two always sum to the original exactly. Only valid while the shares
    /// are uniform (one basis, one holding period), which the wash pass
    /// guarantees by splitting a replacement where each deferral lands.
    pub(super) fn split_off(&mut self, at: i64) -> Pair {
        let whole = self.quantity;
        let mut rest = self.clone();
        let part = |field: &mut Amount, other: &mut Amount| {
            let first = prorate(*field, at, whole);
            *other = *field - first;
            *field = first;
        };
        part(&mut self.open_cash, &mut rest.open_cash);
        part(&mut self.close_cash, &mut rest.close_cash);
        part(&mut self.wash_basis, &mut rest.wash_basis);
        part(&mut self.wash_disallowed, &mut rest.wash_disallowed);
        self.quantity = at;
        rest.quantity = whole - at;
        rest
    }

    /// The shares the slice's sale traded, in the units it traded them
    /// (`quantity` itself is in the newer shares of any split since).
    pub fn traded_quantity(&self) -> i64 {
        self.restated
            .map_or(self.quantity, |r| r.undo(self.quantity))
    }

    /// The slice's cash P/L, before any § 1091 adjustment.
    pub fn pl(&self) -> Amount {
        self.open_cash + self.close_cash
    }

    /// The slice's realized gain after § 1091: a disallowed loss added
    /// back, a deferred loss from an earlier sale subtracted.
    pub fn gain(&self) -> Amount {
        self.pl() + self.wash_disallowed - self.wash_basis
    }
}

/// A pair's holding period.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Term {
    Short,
    Long,
    /// A date does not parse, so the holding period cannot be known.
    Unknown,
}

impl Term {
    /// Held more than one year: sold after the first anniversary of the
    /// acquisition date (Pub 550, "Holding Period"). A lot bought on Feb 29
    /// reaches its anniversary on Feb 28 of the next year. Both dates must
    /// pass [`iso_days`], or the term is Unknown.
    pub fn of(acquired: &str, sold: &str) -> Term {
        let Some(anniversary) = anniversary(acquired) else {
            return Term::Unknown;
        };
        if iso_days(sold).is_none() {
            return Term::Unknown;
        }
        if &sold[..10] > anniversary.as_str() {
            Term::Long
        } else {
            Term::Short
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Term::Short => "short",
            Term::Long => "long",
            Term::Unknown => "unknown",
        }
    }
}

/// The first anniversary of an acquisition date, the last day a sale is
/// still short-term (Pub 550, "Holding Period"). Feb 29 reaches it on Feb 28.
/// `None` when the date does not pass [`iso_days`].
pub(super) fn anniversary(acquired: &str) -> Option<String> {
    iso_days(acquired)?;
    let year: u16 = acquired[..4].parse().ok()?;
    let rest = &acquired[4..10];
    Some(if rest == "-02-29" {
        format!("{}-02-28", year + 1)
    } else {
        format!("{}{rest}", year + 1)
    })
}

/// The first day a sale of a lot acquired on `acquired` is long-term: the
/// day after its first anniversary ([`Term::of`]).
pub fn long_term_from(acquired: &str) -> Option<String> {
    crate::core::time::iso_from_days(iso_days(&anniversary(acquired)?)? + 1)
}

/// Parse a signed decimal quantity string (`"400"`, `"-400"`, `"0.5"`) into
/// millionths. Exact integer arithmetic, at most six fraction digits — the
/// same discipline as [`Amount::parse`], scaled for share/contract counts.
pub fn parse_qty(raw: &str) -> Option<i64> {
    let s = raw.trim();
    let (negative, rest) = match s.strip_prefix('-') {
        Some(r) => (true, r),
        None => (false, s.strip_prefix('+').unwrap_or(s)),
    };
    let (whole, frac) = match rest.split_once('.') {
        Some((w, f)) => (w, f),
        None => (rest, ""),
    };
    if (whole.is_empty() && frac.is_empty())
        || !whole.chars().all(|c| c.is_ascii_digit())
        || !frac.chars().all(|c| c.is_ascii_digit())
        || frac.len() > 6
    {
        return None;
    }
    let whole: i64 = if whole.is_empty() {
        0
    } else {
        whole.parse().ok()?
    };
    let mut millionths = whole.checked_mul(1_000_000)?;
    if !frac.is_empty() {
        let scale = 10i64.pow(6 - frac.len() as u32);
        millionths = millionths.checked_add(frac.parse::<i64>().ok()? * scale)?;
    }
    Some(if negative { -millionths } else { millionths })
}

/// Millionths → the shortest signed decimal string (`2_500_000` → `"2.5"`,
/// `-500_000` → `"-0.5"`) — the inverse of [`parse_qty`].
pub fn fmt_qty(millionths: i64) -> String {
    let sign = if millionths < 0 { "-" } else { "" };
    let abs = millionths.unsigned_abs();
    let (whole, frac) = (abs / 1_000_000, abs % 1_000_000);
    if frac == 0 {
        return format!("{sign}{whole}");
    }
    let digits = format!("{frac:06}");
    format!("{sign}{whole}.{}", digits.trim_end_matches('0'))
}

impl RealizedYtd {
    /// How a book is shown ([`RealizedYtd::labels`]); a book not among them
    /// by [`crate::accounts::fallback_label`].
    pub fn label(&self, book: &str) -> String {
        shown(&self.labels, book)
    }

    /// Engine-side consistency rail: when the scenario's `short_term_gains`
    /// or `long_term_gains` differs numerically from the trades-computed
    /// figure, say so — the derived pull fills never clobber an existing
    /// figure, so a stale or hand-entered value can silently diverge from the
    /// captured trades. The long-term side is checked only when the trades
    /// hold a long-term figure: `long_term_gains` also carries gains the
    /// captures never see (a fund's distributions, another brokerage), and
    /// the pull fills it only when there is a figure to fill.
    pub fn note_scenario_figure(
        &mut self,
        scenario_short_term: Amount,
        scenario_long_term: Amount,
    ) {
        let checks = [
            (
                "short_term_gains",
                scenario_short_term,
                self.short_term,
                true,
            ),
            (
                "long_term_gains",
                scenario_long_term,
                self.long_term,
                !self.long_term.is_zero(),
            ),
        ];
        for (field, scenario, computed, applies) in checks {
            if applies && scenario != computed {
                self.warnings.push(Warning {
                    code: "realized_scenario_divergence".into(),
                    message: format!(
                        "the scenario's {field} ({}) differs from the figure computed from \
                         captured trades ({}) — the estimate above uses the scenario's; \
                         update it by hand, or clear it to 0 and re-run `tax pull` to \
                         refresh the derived fill",
                        scenario.money(),
                        computed.money()
                    ),
                });
            }
        }
    }

    /// The year's gains realized on a closing date in `[start, end]` (ISO
    /// dates, inclusive), split `(short-term, long-term)` the same way as
    /// the year's figures ([`split_by_character`]): a pair whose holding
    /// period is not Long counts as short-term, and the window's § 1256 net
    /// is split 60/40. Each pair's § 1091 adjustments ride with it, so the
    /// two windows either side of a date add up to the year's figures
    /// exactly, except that each window rounds its own § 1256 60% to the
    /// cent (a cent at most between the two). The MA part-year fill slices
    /// the residency period with this.
    pub fn closed_within(&self, start: &str, end: &str) -> (Amount, Amount) {
        let inside = |p: &&Pair| crate::core::time::date_within(&p.closed, start, end);
        split_by_character(self.pairs.iter().filter(inside))
    }
}
