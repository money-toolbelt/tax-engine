//! The engine at scale: a synthetic eight-year household book of invented
//! size — about 25,000 rows, 2019 through 2026, the same
//! contracts and tickers churned all day — through the whole realized
//! computation: the lot history, one book per account, transfers in kind
//! (one recorded by both brokers, one by the sender only), option
//! expirations, exercises and assignments, § 1256 contracts, the phantom-lot
//! guard, and the § 1091 pass under both readings, chained cascades
//! included.
//!
//! Two guards ride on it. The engine's whole result is pinned by digest, so
//! a change made for speed provably changes no figure, pair, lot or warning.
//! And the full-size book must compute in seconds: the § 1091 pass once
//! scanned every opening in each loss's window and rebuilt every candidate
//! lot's free shares, which took over a minute, optimized, on this book.
//!
//! Synthetic only: invented tickers and prices from a seeded generator.

use std::collections::BTreeMap;
use std::sync::OnceLock;
use std::time::Duration;

use super::*;
use crate::core::time::{iso_days, iso_from_days, utc_instant, weekday};

/// xorshift64: deterministic, no dependency.
struct Rng(u64);

impl Rng {
    fn below(&mut self, n: u64) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0 % n
    }

    fn chance(&mut self, percent: u64) -> bool {
        self.below(100) < percent
    }

    fn pick<'a, T>(&mut self, xs: &'a [T]) -> &'a T {
        &xs[self.below(xs.len() as u64) as usize]
    }
}

/// Rows per year across the invented household: an even ramp, invented
/// for the scale the test needs (about 25,000 rows over eight years).
const YEAR_ROWS: [(u16, usize); 8] = [
    (2019, 1_000),
    (2020, 1_500),
    (2021, 2_000),
    (2022, 2_500),
    (2023, 3_000),
    (2024, 4_000),
    (2025, 5_000),
    (2026, 6_000),
];

/// The tax year the book is computed for, and the engine's clock.
const YEAR: u16 = 2026;
const AS_OF: &str = "2026-10-30";
/// The day of the positions captures the carried lots are checked against.
const SNAPSHOT: &str = "2026-06-30";

/// Invented tickers; the first four carry option chains.
const TICKERS: [&str; 12] = [
    "ALFA", "BRVO", "CHRL", "DLTA", "ECHO", "FXTR", "GOLF", "HTEL", "INDG", "JLTT", "KILO", "LIMA",
];
const ROOTS: [&str; 4] = ["ALFA", "BRVO", "CHRL", "DLTA"];
/// A broad-based index option root (§ 1256).
const INDEX_ROOT: &str = "XSP";
/// The holding the positions captures leave out, so the guard closes the
/// lots carried on it as phantom.
const UNSEEN: &str = "ECHO";
/// The second account of the rhd login.
const SECOND: &str = "SYNTH0002";

const SHARE: i64 = 1_000_000;

/// `quantity` (millionths) at `cents` a unit, in cents.
fn cash(quantity: i64, cents: i64) -> i64 {
    quantity * cents / SHARE
}

/// One account's book as the generator writes it.
struct Book {
    account: Option<&'static str>,
    /// Rows carry execution instants (rhd, alp); schw's are date-only.
    timed: bool,
    /// Equity orders declare their effect (schw); rhd and alp's do not.
    declared: bool,
    signing: CashSigning,
    /// Symbol → signed quantity held (millionths).
    held: BTreeMap<String, i64>,
    /// Option contract → (expiry day, strike in cents a share, call).
    contracts: BTreeMap<String, (i64, i64, bool)>,
    /// Per year, the order rows, the option-event rows and the transfer
    /// rows: the capture's feeds, in that order.
    feeds: BTreeMap<u16, [Vec<Trade>; 3]>,
    /// Seconds past the open of the next timed row today.
    clock: i64,
    /// What it held on [`SNAPSHOT`].
    snapshot: BTreeMap<String, i64>,
}

const ORDERS: usize = 0;
const EVENTS: usize = 1;
const TRANSFERS: usize = 2;

impl Book {
    fn new(account: Option<&'static str>, schw: bool) -> Book {
        Book {
            account,
            timed: !schw,
            declared: schw,
            signing: if schw {
                CashSigning::Raw
            } else {
                CashSigning::DerivedAtLift
            },
            held: BTreeMap::new(),
            contracts: BTreeMap::new(),
            feeds: BTreeMap::new(),
            clock: 0,
            snapshot: BTreeMap::new(),
        }
    }

    fn rows(&self) -> usize {
        self.feeds.values().flatten().map(Vec::len).sum()
    }

    fn row(&mut self, rng: &mut Rng, day: i64, symbol: &str, quantity: i64, cents: i64) -> Trade {
        let date = iso_from_days(day).expect("a day after the epoch");
        let time = self.timed.then(|| {
            self.clock += 1 + rng.below(90) as i64;
            let s = (14 * 3600 + 30 * 60 + self.clock).min(86_399);
            utc_instant(&format!(
                "{date}T{:02}:{:02}:{:02}Z",
                s / 3600,
                s % 3600 / 60,
                s % 60
            ))
            .expect("a well-formed instant")
        });
        Trade {
            date,
            time,
            symbol: symbol.to_string(),
            quantity,
            net_amount: Amount::from_cents(cents),
            effect: Effect::Infer,
            valid: true,
            expires: None,
            signing: self.signing,
            delivery: None,
            account: self.account.map(str::to_string),
            transfer: None,
            split: None,
            restated: None,
            lot: None,
        }
    }

    fn push(&mut self, feed: usize, trade: Trade) {
        let year: u16 = trade.date[..4].parse().expect("a year");
        let moved = match trade.effect {
            Effect::Expiration => -self.held.get(&trade.symbol).copied().unwrap_or(0),
            _ => trade.quantity,
        };
        *self.held.entry(trade.symbol.clone()).or_default() += moved;
        if let Some(d) = &trade.delivery {
            *self.held.entry(d.symbol.clone()).or_default() += d.quantity;
        }
        self.feeds.entry(year).or_default()[feed].push(trade);
    }

    fn equity(&mut self, rng: &mut Rng, day: i64, ticker: &str, quantity: i64, cents: i64) {
        let mut t = self.row(rng, day, ticker, quantity, cents);
        if self.declared {
            t.effect = if quantity > 0 {
                Effect::Opening
            } else {
                Effect::Closing
            };
        }
        self.push(ORDERS, t);
    }

    fn option(&mut self, rng: &mut Rng, day: i64, contract: &str, quantity: i64, cents: i64) {
        let held = self.held.get(contract).copied().unwrap_or(0);
        let mut t = self.row(rng, day, contract, quantity, cents);
        t.expires = iso_from_days(self.contracts[contract].0);
        // Toward zero is a close; away from it (or from flat) an opening.
        t.effect = if held != 0 && held.signum() != quantity.signum() {
            Effect::Closing
        } else {
            Effect::Opening
        };
        self.push(ORDERS, t);
    }

    /// The day's expiring contracts settle: most expire, some are exercised
    /// or assigned into shares of the root.
    fn settle(&mut self, rng: &mut Rng, day: i64) {
        let expiring: Vec<(String, i64, bool)> = self
            .contracts
            .iter()
            .filter(|(c, (expiry, _, _))| {
                *expiry == day && self.held.get(*c).copied().unwrap_or(0) != 0
            })
            .map(|(c, &(_, strike, call))| (c.clone(), strike, call))
            .collect();
        for (contract, strike, call) in expiring {
            let held = self.held[&contract];
            let root = contract.split_whitespace().next().unwrap_or("").to_string();
            let shares = held.abs() * 100;
            let have = self.held.get(&root).copied().unwrap_or(0);
            // A long call exercised or a short put assigned takes shares in;
            // a short call assigned delivers shares held.
            let delivers = match (held > 0, call) {
                (true, true) | (false, false) => Some(shares),
                (false, true) if have >= shares => Some(-shares),
                _ => None,
            };
            let mut t = self.row(rng, day, &contract, held.abs(), 0);
            t.time = None;
            t.expires = iso_from_days(day);
            match delivers.filter(|_| root != INDEX_ROOT && rng.chance(15)) {
                Some(quantity) => {
                    t.effect = Effect::Closing;
                    t.quantity = -held;
                    t.delivery = Some(Delivery {
                        symbol: root,
                        quantity,
                        net_amount: Amount::from_cents(-cash(quantity, strike)),
                    });
                }
                None => t.effect = Effect::Expiration,
            }
            self.push(EVENTS, t);
        }
    }

    fn transfer(&mut self, rng: &mut Rng, day: i64, ticker: &str, quantity: i64, leg: TransferLeg) {
        let mut t = self.row(rng, day, ticker, quantity, 0);
        t.time = None;
        t.effect = Effect::Transfer;
        t.transfer = Some(leg);
        self.push(TRANSFERS, t);
    }

    /// Equities held, at least `floor` of each.
    fn holdings(&self, floor: i64) -> Vec<(String, i64)> {
        self.held
            .iter()
            .filter(|(s, q)| **q >= floor && !s.contains(' '))
            .map(|(s, q)| (s.clone(), *q))
            .collect()
    }
}

/// A ticker's price on a day, in cents a share: a deterministic wander.
fn price(ticker: &str, day: i64) -> i64 {
    let base: i64 = ticker.bytes().map(i64::from).sum::<i64>() * 40;
    let wave = (day * 37 + base) % 900 - 450;
    (base + wave * base / 3_000).max(500)
}

/// One trading session on `book`: a burst of rows. Returns the rows written.
fn session(rng: &mut Rng, book: &mut Book, day: i64) -> usize {
    let before = book.rows();
    match rng.below(100) {
        // Option churn: the same contract bought and sold again and again,
        // mostly at a loss — the wash-sale cascade.
        0..=54 => {
            let root = *rng.pick(&ROOTS);
            churn_options(rng, book, day, root);
        }
        // Index options (§ 1256), churned the same way.
        55..=59 => churn_options(rng, book, day, INDEX_ROOT),
        // Equity day trades, FIFO against whatever the book holds.
        60..=84 => {
            let ticker = *rng.pick(&TICKERS);
            for _ in 0..1 + rng.below(4) {
                let px = price(ticker, day) + rng.below(200) as i64;
                let q = (1 + rng.below(100) as i64) * SHARE;
                book.equity(rng, day, ticker, q, -cash(q, px));
                let held = book.held[ticker];
                let sell = if rng.chance(20) { q / 2 } else { q }.min(held);
                let out = px * (93 + rng.below(10) as i64) / 100;
                if sell > 0 {
                    book.equity(rng, day, ticker, -sell, cash(sell, out));
                }
            }
        }
        // Buy and hold, fractional shares too: lots that sit for years.
        85..=92 => {
            let ticker = *rng.pick(&TICKERS);
            let mut q = (1 + rng.below(40) as i64) * SHARE;
            if rng.chance(20) {
                q += rng.below(SHARE as u64) as i64;
            }
            book.equity(rng, day, ticker, q, -cash(q, price(ticker, day)));
        }
        // Selling down a holding, often long-term.
        _ => {
            let held = book.holdings(SHARE);
            if !held.is_empty() {
                let (ticker, q) = rng.pick(&held).clone();
                let sell = (q * (1 + rng.below(10) as i64) / 10).max(SHARE);
                book.equity(rng, day, &ticker, -sell, cash(sell, price(&ticker, day)));
            }
        }
    }
    book.rows() - before
}

fn churn_options(rng: &mut Rng, book: &mut Book, day: i64, root: &str) {
    // This week's Friday or one of the next three.
    let friday = day + (5 + 7 - i64::from(weekday(day))) % 7 + 7 * rng.below(4) as i64;
    let call = rng.chance(60);
    let strike = (20 + 5 * rng.below(12) as i64) * 100;
    let contract = format!(
        "{root} {} {} {}.00",
        iso_from_days(friday).expect("a date"),
        if call { "call" } else { "put" },
        strike / 100
    );
    book.contracts
        .insert(contract.clone(), (friday, strike, call));
    // Written or bought; a contract already held keeps its side.
    let held = book.held.get(&contract).copied().unwrap_or(0);
    let side: i64 = match held.signum() {
        0 if rng.chance(15) => -1,
        0 => 1,
        s => s,
    };
    // Premium in cents a share; a contract is 100 shares.
    let mut premium = 20 + rng.below(600) as i64;
    for trip in 0..1 + rng.below(5) {
        let q = (1 + rng.below(10) as i64) * SHARE;
        book.option(
            rng,
            day,
            &contract,
            side * q,
            -side * cash(q, premium * 100),
        );
        // Most trips close the same day, mostly at a loss; the last may
        // stay open to expire or be closed by a later session.
        if trip > 0 && rng.chance(15) {
            break;
        }
        let moved = if side > 0 {
            60 + rng.below(70)
        } else {
            75 + rng.below(70)
        } as i64;
        let back = (premium * moved / 100).max(1);
        book.option(rng, day, &contract, -side * q, side * cash(q, back * 100));
        premium = back.max(5);
    }
}

/// The household's books — rhd's default account, its second account,
/// schw, alp — generated day by day through [`AS_OF`], each year's rows
/// [`YEAR_ROWS`] over `divisor`.
fn generate(seed: u64, divisor: usize) -> [Book; 4] {
    let mut rng = Rng(seed);
    let mut books = [
        Book::new(None, false),
        Book::new(Some(SECOND), false),
        Book::new(None, true),
        Book::new(None, false),
    ];
    let first = iso_days("2019-01-01").expect("a date");
    let last = iso_days(AS_OF).expect("a date");
    let mut budget = 0.0f64;
    for day in first..=last {
        if !(1..=5).contains(&weekday(day)) {
            continue;
        }
        let date = iso_from_days(day).expect("a date");
        let year: u16 = date[..4].parse().expect("a year");
        let rows = YEAR_ROWS
            .iter()
            .find(|(y, _)| *y == year)
            .map_or(0, |r| r.1);
        // Weekdays in the year, through the clock for the tax year.
        let days = if year == YEAR { 217.0 } else { 261.0 };
        budget += rows as f64 / divisor as f64 / days;
        for b in &mut books {
            b.clock = 0;
        }
        while budget > 0.0 {
            let b = match rng.below(100) {
                0..=9 if year >= 2023 => 1,
                10..=19 => 2,
                20..=24 if year >= 2024 => 3,
                _ => 0,
            };
            budget -= session(&mut rng, &mut books[b], day) as f64;
        }
        for b in &mut books {
            b.settle(&mut rng, day);
        }
        // An ACATS from schw into rhd, recorded on both sides.
        if date == "2023-06-15" {
            for (i, (ticker, q)) in books[2].holdings(2 * SHARE).into_iter().enumerate() {
                let leg = TransferLeg {
                    reference: Some(format!("SYNTH-ACATS-{i}")),
                    ..TransferLeg::default()
                };
                let q = q / 2;
                books[2].transfer(&mut rng, day, &ticker, -q, leg.clone());
                books[0].transfer(&mut rng, day + 4, &ticker, q, leg);
            }
        }
        // Shares moved from rhd to alp that only rhd records: alp's sale of
        // them is what the receipt is inferred from.
        if date == "2024-03-01" {
            if let Some((ticker, _)) = books[0].holdings(10 * SHARE).first().cloned() {
                books[0].transfer(&mut rng, day, &ticker, -10 * SHARE, TransferLeg::default());
                let out = cash(10 * SHARE, price(&ticker, day + 7));
                books[3].equity(&mut rng, day + 7, &ticker, -10 * SHARE, out);
            }
        }
        if date == SNAPSHOT {
            for b in &mut books {
                b.snapshot = b.held.clone();
            }
        }
    }
    books
}

/// A book's positions capture: what it held on [`SNAPSHOT`], less
/// [`UNSEEN`].
fn held_book(book: &Book, options: bool) -> HeldBook {
    let (contracts, equities): (Vec<_>, Vec<_>) = book
        .snapshot
        .iter()
        .filter(|(s, q)| **q != 0 && s.as_str() != UNSEEN)
        .map(|(s, q)| (s.clone(), *q))
        .partition(|(s, _)| s.contains(' '));
    HeldBook {
        as_of: SNAPSHOT.into(),
        equities: equities.into_iter().collect(),
        options: if options {
            Ok(contracts.into_iter().collect())
        } else {
            Err(UnverifiedReason::NoOptionFeed {
                as_of: SNAPSHOT.into(),
            })
        },
        unknown: Default::default(),
        accounts: BTreeMap::new(),
        tagged: options,
        default_accounts: Default::default(),
    }
}

/// One provider's capture of `year`: its books' rows, feed by feed.
fn capture(books: &[&Book], year: u16) -> Vec<Trade> {
    (0..3)
        .flat_map(|feed| {
            books.iter().flat_map(move |b| {
                b.feeds
                    .get(&year)
                    .map_or(&[][..], |f| f[feed].as_slice())
                    .iter()
                    .cloned()
            })
        })
        .collect()
}

/// The household's providers for [`YEAR`], each with its lot history
/// attached the way `crate::trades::attach_history` attaches it: rhd and
/// schw back to 2019, alp from its first year, 2024.
fn household(seed: u64, divisor: usize) -> Vec<ProviderTrades> {
    let [rhd, second, schw, alp] = generate(seed, divisor);
    let mut rhd_held = held_book(&rhd, true);
    rhd_held
        .accounts
        .insert(SECOND.into(), held_book(&second, true));
    let providers = [
        (
            "alp",
            vec![&alp],
            2023,
            Holdings::Unverified(UnverifiedReason::NoCapture),
        ),
        (
            "rhd",
            vec![&rhd, &second],
            2018,
            Holdings::Snapshot(rhd_held),
        ),
        (
            "schw",
            vec![&schw],
            2018,
            Holdings::Snapshot(held_book(&schw, false)),
        ),
    ];
    providers
        .into_iter()
        .map(|(provider, books, gap, holdings)| ProviderTrades {
            provider: provider.into(),
            trades: capture(&books, YEAR),
            as_of: Some(AS_OF.into()),
            history: Some(LotHistory {
                year: YEAR,
                earlier: (gap + 1..YEAR).flat_map(|y| capture(&books, y)).collect(),
                gap: HistoryGap {
                    year: gap,
                    cause: GapCause::Missing,
                },
                later: Vec::new(),
                next_year: NextYear::Missing,
                holdings,
                feed_gaps: Vec::new(),
                earlier_wash_only: Vec::new(),
                later_wash_only: Vec::new(),
            }),
            ..ProviderTrades::default()
        })
        .collect()
}

/// The full-size book, built once for every test here.
fn heavy() -> &'static [ProviderTrades] {
    static BOOK: OnceLock<Vec<ProviderTrades>> = OnceLock::new();
    BOOK.get_or_init(|| household(HEAVY_SEED, 1))
}

/// The full-size book's figure under the default reading, computed once.
fn heavy_figure() -> &'static RealizedYtd {
    static FIGURE: OnceLock<RealizedYtd> = OnceLock::new();
    FIGURE.get_or_init(|| compute(heavy(), AS_OF))
}

const HEAVY_SEED: u64 = 0x5eed_cafe;

/// Every row of the household, by year.
fn rows_per_year(sources: &[ProviderTrades]) -> BTreeMap<u16, usize> {
    let mut rows = BTreeMap::new();
    for s in sources {
        let h = s.history.as_ref().expect("attached");
        for t in h.earlier.iter().chain(&s.trades) {
            *rows
                .entry(t.date[..4].parse::<u16>().expect("a year"))
                .or_default() += 1;
        }
    }
    rows
}

/// SHA-256 of everything the engine returns, as `{:#?}` prints it: the
/// figures, every pair, open and phantom lot, the wash, § 1256, transfer and
/// history blocks, and every warning's text.
fn digest(r: &RealizedYtd) -> String {
    use sha2::{Digest, Sha256};
    format!("{:x}", Sha256::digest(format!("{r:#?}").as_bytes()))
}

#[test]
fn the_heavy_book_is_the_size_and_shape_it_stands_for() {
    let sources = heavy();
    let rows = rows_per_year(sources);
    for (year, want) in YEAR_ROWS {
        let got = rows[&year];
        assert!(
            got.abs_diff(want) * 10 <= want,
            "{year}: {got} rows for {want}"
        );
    }
    let r = heavy_figure();
    assert!(
        r.wash_sales.pairs_affected > 400,
        "{}",
        r.wash_sales.pairs_affected
    );
    assert!(r.wash_sales.chained_disallowed.is_positive());
    assert!(r.wash_sales.carried_in.is_positive());
    assert!(r.long_term != Amount::ZERO, "lots carried across years");
    assert!(r.section_1256.pairs > 0);
    assert!(!r.phantom_lots.is_empty());
    assert!(r.history.iter().any(|h| h.prior_lots_closed > 0));
    let all = sources.iter().flat_map(|s| {
        s.trades
            .iter()
            .chain(&s.history.as_ref().expect("attached").earlier)
    });
    let (mut expirations, mut deliveries, mut transfers) = (0, 0, 0);
    for t in all {
        expirations += usize::from(t.effect == Effect::Expiration);
        deliveries += usize::from(t.delivery.is_some());
        transfers += usize::from(t.effect == Effect::Transfer);
    }
    assert!(expirations > 100 && deliveries > 10 && transfers > 2);
    assert!(
        r.providers.len() == 4,
        "rhd's second account is its own book"
    );
}

/// The engine's result, pinned: `(seed, divisor, reading, digest)`. The
/// digests pin the engine's result, so a change made for speed provably
/// moves no figure. A change that means to move the engine's output
/// records the new digests the failure prints, and says why in its PR. They
/// were last recorded when `realized_missing_history` came to be worded by
/// gap cause (the heavy book's two readings carry it; hashed with the
/// earlier wording in its place, the digests are the earlier ones). Before
/// that, they were recorded when a history gap's flag became a cause
/// (`HistoryGap::cause`): the only line that changed is each gap's
/// `cause: Missing` (hashed with `unreadable: false` in its place, the
/// digests are the earlier ones). Before that, the result gained the
/// one-purchase sales (`wash_sales.same_purchase`): these books name no
/// lot, and the only line their result gained is that empty list (hashed
/// without it, the digests are the earlier ones, from the even ramp of yearly row counts,
/// [`YEAR_ROWS`], every book here is scaled from).
const GOLDEN: [(u64, usize, WashIdentity, &str); 6] = [
    (
        HEAVY_SEED,
        1,
        WashIdentity::Exact,
        "9893728ff851e5e4093a5860af3e71dea79a067eedd83ce3d32d0208e0a4cbaf",
    ),
    (
        HEAVY_SEED,
        1,
        WashIdentity::Broad,
        "50d86dec427ac5dbecbf13ee24c67dc5569cee9799707cc14be25f275863740d",
    ),
    (
        0x0001,
        10,
        WashIdentity::Exact,
        "486686f2bac2fddf519bddcb6f0608f3bfe4d60ecddbe2db14c7a73eaf4e07de",
    ),
    (
        0x0001,
        10,
        WashIdentity::Broad,
        "d1d1ce1698a0b4aee0b94fd9c5092658b190bd862e32beb266539b35eb286a7b",
    ),
    (
        0x0002,
        10,
        WashIdentity::Exact,
        "3b21070dd7b40c4121c8b7e213ff418d3b58162ea94e04a4854281ae447ac3f3",
    ),
    (
        0x0003,
        10,
        WashIdentity::Broad,
        "f907638889a3a45e686d8daba949369f7bd32b3341a18751015b1dbbd0b8a1f2",
    ),
];

#[test]
fn the_engine_returns_exactly_the_recorded_result() {
    let mut moved = Vec::new();
    for (seed, divisor, identity, want) in GOLDEN {
        let got = match (divisor, identity) {
            (1, WashIdentity::Exact) => digest(heavy_figure()),
            (1, _) => digest(&compute_with(heavy(), AS_OF, identity)),
            _ => digest(&compute_with(&household(seed, divisor), AS_OF, identity)),
        };
        if got != want {
            moved.push(format!(
                "({seed:#06x}, {divisor}, WashIdentity::{identity:?}, \"{got}\")"
            ));
        }
    }
    assert!(
        moved.is_empty(),
        "the engine's result moved:\n{}",
        moved.join(",\n")
    );
}

/// The full-size book computes in seconds: about 2 s of CPU in a debug build,
/// against more than a minute, optimized, for the pass that scanned every
/// opening in each loss's window and rebuilt each candidate lot's free shares
/// claim by claim. The bound leaves a slow runner ten times the room and still
/// fails that pass by far. It counts the CPU time of this test's thread (the
/// engine runs on the caller's thread), not wall time: under a load average
/// of 30 to 100 the same computation took 29 s of wall time while its CPU time
/// did not move.
#[cfg(unix)]
#[test]
fn the_heavy_book_computes_in_seconds() {
    let sources = heavy();
    let started = thread_cpu_time();
    let r = compute(sources, AS_OF);
    let took = thread_cpu_time() - started;
    assert!(r.wash_sales.pairs_affected > 0);
    assert!(took < Duration::from_secs(20), "took {took:?} of CPU");
}

/// The CPU time this thread has used so far.
#[cfg(unix)]
fn thread_cpu_time() -> Duration {
    let mut ts = libc::timespec {
        tv_sec: 0,
        tv_nsec: 0,
    };
    // SAFETY: `ts` is a valid, writable timespec; CLOCK_THREAD_CPUTIME_ID is
    // supported on Linux and on macOS 10.12+.
    let rc = unsafe { libc::clock_gettime(libc::CLOCK_THREAD_CPUTIME_ID, &mut ts) };
    assert_eq!(rc, 0, "clock_gettime(CLOCK_THREAD_CPUTIME_ID) failed");
    Duration::new(ts.tv_sec as u64, ts.tv_nsec as u32)
}

/// The months and the books add up to the figure on every book here, the
/// full-size one under both readings included.
#[test]
fn the_months_and_books_add_up_to_the_figure() {
    use super::breakdown::tests::assert_reconciles;
    assert_reconciles(heavy_figure(), YEAR);
    let disallowed: Amount = heavy_figure().pairs.iter().map(|p| p.wash_disallowed).sum();
    assert_eq!(disallowed, heavy_figure().wash_sales.disallowed_total);
    assert_reconciles(&compute_with(heavy(), AS_OF, WashIdentity::Broad), YEAR);
    for seed in [0x0001, 0x0002, 0x0003] {
        assert_reconciles(
            &compute_with(&household(seed, 10), AS_OF, WashIdentity::Exact),
            YEAR,
        );
    }
}
