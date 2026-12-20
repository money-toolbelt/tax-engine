//! The year's realized figure taken apart: by the month of each sale
//! ([`by_month`]) and by book and symbol ([`breakdown`]). Both are read
//! from [`RealizedYtd::pairs`] and add up to the figure exactly: the
//! months' and the books' short-term and long-term gains sum to
//! [`RealizedYtd::short_term`] and [`RealizedYtd::long_term`], and their
//! wash-sale disallowances to the pairs' own.
//!
//! A § 1256 contract's net is split 60% long and 40% short for the whole
//! year ([`section_1256_long_part`]), rounded once. Each part here takes the
//! long share of the running net through it, less the long share of the
//! running net before it, so the parts' long shares sum to the year's
//! rounded one and never drift by a cent.

use super::*;

/// One month's realized gain, by the month the sales closed in.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MonthFigure {
    /// `YYYY-MM`.
    pub month: String,
    /// The month's short-term gain, with the 40% of its § 1256 net.
    pub short_term: Amount,
    /// The month's long-term gain, with the 60% of its § 1256 net.
    pub long_term: Amount,
    /// The loss § 1091 disallowed on the month's sales.
    pub wash_disallowed: Amount,
}

/// Every month of `year`, January first, each with the sales that closed
/// in it; a month with none is all zeros. A sale whose date does not name
/// a month of `year` counts in December, so the months still add up to
/// the year's figure.
pub fn by_month(r: &RealizedYtd, year: u16) -> Vec<MonthFigure> {
    let mut months: Vec<MonthFigure> = (1..=12)
        .map(|m| MonthFigure {
            month: format!("{year}-{m:02}"),
            short_term: Amount::ZERO,
            long_term: Amount::ZERO,
            wash_disallowed: Amount::ZERO,
        })
        .collect();
    let prefix = format!("{year}-");
    let index = |closed: &str| {
        closed
            .strip_prefix(&prefix)
            .and_then(|rest| rest.get(..2))
            .and_then(|m| m.parse::<usize>().ok())
            .filter(|m| (1..=12).contains(m))
            .map_or(11, |m| m - 1)
    };
    let mut s1256 = vec![Amount::ZERO; 12];
    for pair in &r.pairs {
        let month = &mut months[index(&pair.closed)];
        month.wash_disallowed += pair.wash_disallowed;
        match (pair.section_1256, pair.term) {
            (Some(_), _) => s1256[index(&pair.closed)] += pair.gain(),
            (None, Term::Long) => month.long_term += pair.gain(),
            (None, _) => month.short_term += pair.gain(),
        }
    }
    let mut split = Split1256::default();
    for (month, net) in months.iter_mut().zip(s1256) {
        let (short, long) = split.next(net);
        month.short_term += short;
        month.long_term += long;
    }
    months
}

/// The running 60/40 split of § 1256 nets taken in order.
#[derive(Default)]
struct Split1256 {
    net: Amount,
    long: Amount,
}

impl Split1256 {
    /// `(short, long)` of the next part's net.
    fn next(&mut self, net: Amount) -> (Amount, Amount) {
        self.net += net;
        let through = section_1256_long_part(self.net);
        let long = through - self.long;
        self.long = through;
        (net - long, long)
    }
}

/// What a set of sales came to.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Sales {
    /// Form 8949 column (d): what the sales brought in (a short sale's is
    /// its opening sale's).
    pub proceeds: Amount,
    /// Column (e): what the shares cost, a loss deferred into them
    /// (`loss_deferred`) included.
    pub cost_basis: Amount,
    /// Column (h): `proceeds − cost_basis + wash_disallowed`.
    pub gain: Amount,
    /// Column (g): the loss § 1091 disallowed on these sales.
    pub wash_disallowed: Amount,
    /// Loss disallowed on earlier sales and carried into these shares'
    /// basis as their replacement (part of `cost_basis`).
    pub loss_deferred: Amount,
}

impl Sales {
    fn add(&mut self, pair: &Pair) {
        let (proceeds, cost) = if pair.short_sale {
            (pair.open_cash, -pair.close_cash)
        } else {
            (pair.close_cash, -pair.open_cash)
        };
        self.proceeds += proceeds;
        self.cost_basis += cost + pair.wash_basis;
        self.gain += pair.gain();
        self.wash_disallowed += pair.wash_disallowed;
        self.loss_deferred += pair.wash_basis;
    }

    fn absorb(&mut self, other: &Sales) {
        self.proceeds += other.proceeds;
        self.cost_basis += other.cost_basis;
        self.gain += other.gain;
        self.wash_disallowed += other.wash_disallowed;
        self.loss_deferred += other.loss_deferred;
    }
}

/// The sales on § 1256 contracts (Form 6781): their totals, and the 60/40
/// split of their gain that the figure takes.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Section1256Sales {
    pub sales: Sales,
    /// The 40% of `sales.gain` in the short-term figure.
    pub short_term_gain: Amount,
    /// The 60% in the long-term figure.
    pub long_term_gain: Amount,
}

impl Section1256Sales {
    fn absorb(&mut self, other: &Section1256Sales) {
        self.sales.absorb(&other.sales);
        self.short_term_gain += other.short_term_gain;
        self.long_term_gain += other.long_term_gain;
    }
}

/// A part of the year's sales by character: the Form 8949 sales by
/// holding period (an unknown one counts as short, as the figure does)
/// and the § 1256 sales.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ByTerm {
    pub short_term: Sales,
    pub long_term: Sales,
    /// `None` when there were none.
    pub section_1256: Option<Section1256Sales>,
}

impl ByTerm {
    /// The part's short-term gain, as the figure counts it.
    pub fn short_term_gain(&self) -> Amount {
        self.short_term.gain
            + self
                .section_1256
                .as_ref()
                .map_or(Amount::ZERO, |s| s.short_term_gain)
    }

    /// The part's long-term gain, as the figure counts it.
    pub fn long_term_gain(&self) -> Amount {
        self.long_term.gain
            + self
                .section_1256
                .as_ref()
                .map_or(Amount::ZERO, |s| s.long_term_gain)
    }

    fn absorb(&mut self, other: &ByTerm) {
        self.short_term.absorb(&other.short_term);
        self.long_term.absorb(&other.long_term);
        if let Some(s) = &other.section_1256 {
            self.section_1256
                .get_or_insert_with(Default::default)
                .absorb(s);
        }
    }
}

/// One symbol's sales in a book.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SymbolSales {
    pub symbol: String,
    pub sales: ByTerm,
}

/// One book's sales: its totals, and each symbol's, in symbol order.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BookSales {
    /// The book id ([`RealizedYtd::providers`]).
    pub book: String,
    pub totals: ByTerm,
    pub symbols: Vec<SymbolSales>,
}

/// The year's sales by book, then by symbol, both in name order; only
/// books with a sale in the year appear. The books' totals add up to the
/// figure.
pub fn breakdown(r: &RealizedYtd) -> Vec<BookSales> {
    let mut by: BTreeMap<&str, BTreeMap<&str, (ByTerm, Amount)>> = BTreeMap::new();
    for pair in &r.pairs {
        let (part, s1256_net) = by
            .entry(&pair.provider)
            .or_default()
            .entry(&pair.symbol)
            .or_default();
        match (pair.section_1256, pair.term) {
            (Some(_), _) => {
                part.section_1256
                    .get_or_insert_with(Default::default)
                    .sales
                    .add(pair);
                *s1256_net += pair.gain();
            }
            (None, Term::Long) => part.long_term.add(pair),
            (None, _) => part.short_term.add(pair),
        }
    }
    let mut split = Split1256::default();
    by.into_iter()
        .map(|(book, symbols)| {
            let mut totals = ByTerm::default();
            let symbols = symbols
                .into_iter()
                .map(|(symbol, (mut sales, net))| {
                    if let Some(s) = &mut sales.section_1256 {
                        (s.short_term_gain, s.long_term_gain) = split.next(net);
                    }
                    totals.absorb(&sales);
                    SymbolSales {
                        symbol: symbol.to_string(),
                        sales,
                    }
                })
                .collect();
            BookSales {
                book: book.to_string(),
                totals,
                symbols,
            }
        })
        .collect()
}

#[cfg(test)]
#[path = "breakdown_tests.rs"]
pub(crate) mod tests;
