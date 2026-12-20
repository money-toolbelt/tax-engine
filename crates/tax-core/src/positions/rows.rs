//! The rows of a snapshot: per-symbol equity and option positions, the
//! accounts they sit in, and the book a provider holds at a date.

use super::*;

/// Where a feed's row carries its cost: an average price per share (times
/// the quantity), the position's total cost basis, or the total where the
/// row carries one and the average price where it does not (the brokerage
/// profile: etrd and fid publish the total, schw only the average).
#[derive(Debug, Clone, Copy)]
pub enum CostKey {
    AveragePrice(&'static str),
    Total(&'static str),
    TotalElseAverage {
        total: &'static str,
        average: &'static str,
    },
}

impl CostKey {
    /// The key of the row's total cost basis, when the feed publishes one —
    /// the only cost an option row is read with (its multiplier is in it).
    pub(super) fn total(self) -> Option<&'static str> {
        match self {
            CostKey::Total(key) | CostKey::TotalElseAverage { total: key, .. } => Some(key),
            CostKey::AveragePrice(_) => None,
        }
    }

    /// The key of the row's average price per share, when the feed
    /// publishes one.
    pub(super) fn average(self) -> Option<&'static str> {
        match self {
            CostKey::AveragePrice(key) | CostKey::TotalElseAverage { average: key, .. } => {
                Some(key)
            }
            CostKey::Total(_) => None,
        }
    }
}

/// One provider's per-symbol cost keys: where the row carries its cost, and
/// the key holding the provider's own unrealized P/L (`None` when the feed
/// publishes none).
#[derive(Debug, Clone, Copy)]
pub struct CostKeys {
    pub cost: CostKey,
    pub unrealized: Option<&'static str>,
    /// How the feed marks an option row — whose average price is per
    /// underlying share while its value carries the contract multiplier, so
    /// its basis is never derived from quantity × price.
    pub options: OptionMarker,
}

/// How a per-symbol feed marks its option rows.
#[derive(Debug, Clone, Copy)]
pub enum OptionMarker {
    /// The row's `key` field contains `contains` (case-insensitive).
    Field {
        key: &'static str,
        contains: &'static str,
    },
    /// The feed serves no option rows.
    NotPublished,
}

impl OptionMarker {
    pub(super) fn marks(&self, row: &Value) -> bool {
        match self {
            OptionMarker::Field { key, contains } => row
                .get(*key)
                .and_then(Value::as_str)
                .is_some_and(|v| v.to_ascii_lowercase().contains(contains)),
            OptionMarker::NotPublished => false,
        }
    }
}

/// A snapshot's per-symbol rows as typed positions — `None` when the
/// snapshot carries no `position-list/v1` source at all (a net-worth-only
/// provider: the holdings join's "uncovered" case). The payload shape
/// knowledge (family rows lead symbol + quantity/qty; `market_value` is a
/// Money object where served; `CURRENCY_USD` is cash, not a holding) lives
/// HERE with the store's other shapes, so the command layer never reaches
/// into snapshot internals. A stamping provider's account-tax fields are
/// read by its adapter in `crate::stamps`, via the registry.
///
/// Cost and unrealized P/L, per provider shape (the registry's [`CostKeys`]): the average
/// price arrives as `average_entry_price` (alp), `average_buy_price` (rhd) or
/// `average_price` (schw, a bare decimal string), m1f publishes the total
/// `cost_basis` itself, and the provider's own unrealized figure arrives as
/// `unrealized_pl` (alp) or `open_pl` (schw). The provider figure wins; a row
/// without one derives `market_value − cost basis`. An option row never
/// derives: its average price is per underlying share while its value
/// carries the contract multiplier, so quantity × price would be off by that
/// multiplier. Only a provider-published figure is trusted there.
pub fn per_symbol_rows(snap: &Value) -> Option<Vec<crate::estimate::holdings::SymbolPosition>> {
    match (equity_rows(snap), option_rows(snap)) {
        (None, None) => None,
        (equities, options) => Some(
            equities
                .unwrap_or_default()
                .into_iter()
                .chain(options.unwrap_or_default())
                .collect(),
        ),
    }
}

/// What the reader decided about a per-symbol row beyond its position.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum RowKind {
    Equity,
    /// `canonical`: keyed by the contract identity the trades lifts give
    /// the same contract. A row without one is keyed so it never matches.
    Option {
        canonical: bool,
    },
}

pub(super) type ReadRow = (
    crate::estimate::holdings::SymbolPosition,
    RowKind,
    Option<crate::stamps::AccountTag>,
);

/// The account tag of a provider's row, through its registry reader
/// ([`PositionSource::account`]); `None` for a provider that tags none.
pub(super) fn account_of(provider: &str, row: &Value) -> Option<crate::stamps::AccountTag> {
    source_for(provider)
        .and_then(|s| s.account)
        .and_then(|stamp| stamp.tag_of(row))
}

/// What a snapshot says of the provider's accounts, by number: its account
/// list (`account-list/v1`: kind, nickname, default, opening day) and the
/// account tags on its per-symbol rows. Labels the realized-gains books
/// (`crate::books`).
pub fn account_facts(snap: &Value) -> BTreeMap<String, crate::accounts::AccountFacts> {
    let provider = snap.get("provider").and_then(Value::as_str).unwrap_or("?");
    let sources = snap.get("sources");
    let mut out = sources
        .and_then(|s| s.get(crate::accounts::ACCOUNT_LIST_SCHEMA))
        .map(crate::accounts::account_list_facts)
        .unwrap_or_default();
    for schema in ["position-list/v1", OPTION_POSITIONS_SCHEMA] {
        let rows = sources
            .and_then(|s| s.get(schema))
            .and_then(|d| d.get("items"))
            .and_then(Value::as_array);
        for tag in rows
            .into_iter()
            .flatten()
            .filter_map(|r| account_of(provider, r))
        {
            if let Some(number) = tag.number {
                out.entry(number)
                    .or_default()
                    .merge(&crate::accounts::AccountFacts {
                        kind: Some(tag.kind),
                        default: tag.default,
                        ..Default::default()
                    });
            }
        }
    }
    out
}

/// The `position-list/v1` half of [`per_symbol_rows`].
pub(super) fn equity_rows(snap: &Value) -> Option<Vec<crate::estimate::holdings::SymbolPosition>> {
    Some(read_equity_rows(snap)?.into_iter().map(|r| r.0).collect())
}

/// [`equity_rows`] with each row's [`RowKind`]. An option row there
/// (schw/alp mark theirs) is keyed by the canonical contract identity
/// ([`crate::contract::normalize_occ_symbol`]) — the key the trades lifts give
/// the same contract, so a held lot and a recent buy of it match. A short
/// reads negative: a feed that states the side apart (alp's `side: short`)
/// has it signed here.
pub(super) fn read_equity_rows(snap: &Value) -> Option<Vec<ReadRow>> {
    let provider = snap.get("provider").and_then(Value::as_str).unwrap_or("?");
    let source = source_for(provider);
    let cost_keys = source.and_then(|s| s.cost);
    let stamp = source.and_then(|s| s.account).map(|s| s.tax);
    let feed = snap
        .get("sources")
        .and_then(|s| s.get("position-list/v1"))?;
    let items = feed.get("items").and_then(Value::as_array)?;
    // A feed that dates itself serves a stored snapshot (fid's imported
    // export), not a live read at the pull.
    let feed_as_of = feed
        .get("as_of")
        .and_then(Value::as_str)
        .filter(|d| !d.is_empty())
        .map(str::to_string);
    Some(
        items
            .iter()
            .filter_map(|row| {
                let symbol = row.get("symbol").and_then(Value::as_str)?;
                if symbol.is_empty() || symbol == "CURRENCY_USD" {
                    return None;
                }
                let short = row.get("side").and_then(Value::as_str) == Some("short");
                let quantity = row
                    .get("quantity")
                    .or_else(|| row.get("qty"))
                    .and_then(Value::as_str)
                    .map(|q| {
                        if short && !q.starts_with('-') {
                            format!("-{}", q.trim_start_matches('+'))
                        } else {
                            q.to_string()
                        }
                    });
                // A provider valuation may carry sub-cent precision (alp's
                // do): parsed at its own precision and rounded once to cents
                // — a cents-only parse dropped the value and mis-named the
                // provider value-less.
                let market_value = row
                    .pointer("/market_value/amount")
                    .and_then(Value::as_str)
                    .and_then(|s| Amount::parse_valuation(s).ok());
                let is_option = cost_keys.is_some_and(|k| k.options.marks(row));
                let (symbol, kind) = if is_option {
                    let (key, expiry) = crate::contract::normalize_occ_symbol(symbol);
                    let canonical = expiry.is_some();
                    (key, RowKind::Option { canonical })
                } else {
                    (symbol.to_string(), RowKind::Equity)
                };
                // The provider holds no basis for the position (etrd's
                // `basis_known: false`): no cost, no gain, never a zero
                // cost read as all gain.
                let basis_known = row.get("basis_known").and_then(Value::as_bool) != Some(false);
                let cost = cost_keys.map(|k| k.cost).filter(|_| basis_known);
                let total = cost
                    .and_then(CostKey::total)
                    .and_then(|key| money_str(row, key))
                    .and_then(|total| Amount::parse_valuation(total).ok());
                let cost_basis = if is_option {
                    // An option's average price is per underlying share while
                    // its value carries the multiplier: only a total reads.
                    total
                } else {
                    total.or_else(|| {
                        cost.and_then(CostKey::average)
                            .and_then(|key| money_str(row, key))
                            .and_then(|price| Amount::parse_micro_dollars(price).ok())
                            .zip(
                                quantity
                                    .as_deref()
                                    .and_then(crate::estimate::realized::parse_qty),
                            )
                            .and_then(|(price, qty)| {
                                Amount::from_micro_times_millionths(price, qty)
                            })
                    })
                };
                // A cash-equivalent row with neither a quantity nor a cost is
                // the account's core cash sweep (fid's `HELD IN MONEY
                // MARKET`): cash, whose basis is its value, so it carries no
                // gain or loss rather than reading as one without a basis.
                let core_cash = quantity.is_none()
                    && cost_basis.is_none()
                    && row.get("asset_type").and_then(Value::as_str) == Some("CASH_EQUIVALENT");
                let cost_basis = if core_cash { market_value } else { cost_basis };
                let unrealized = cost_keys
                    .and_then(|k| k.unrealized)
                    .filter(|_| basis_known)
                    .and_then(|k| money_str(row, k))
                    .and_then(|s| Amount::parse_valuation(s).ok())
                    .or_else(|| Some(market_value? - cost_basis?));
                let position = crate::estimate::holdings::SymbolPosition {
                    provider: provider.to_string(),
                    symbol,
                    quantity,
                    market_value,
                    cost_basis,
                    unrealized,
                    basis_known,
                    lots: if basis_known {
                        tax_lots(row)
                    } else {
                        Vec::new()
                    },
                    as_of: feed_as_of.clone(),
                    account: stamp.map_or(AccountTax::Unreported, |read| read(row)),
                };
                Some((position, kind, account_of(provider, row)))
            })
            .collect(),
    )
}

/// The schema an open-option-positions feed answers (rhd, robinhood-cli
/// docs/api.md §3.9).
pub const OPTION_POSITIONS_SCHEMA: &str = "option-position-list/v1";

/// A snapshot's open option lots (`option-position-list/v1`) as typed
/// positions — `None` when the snapshot carries no such source.
///
/// Every figure is the provider's own, valued at the mark: `cost_basis`
/// (the clearing firm's FIFO remaining-lot basis), `market_value` (mark ×
/// multiplier × contracts) and `unrealized_pl`, all signed by position — a
/// short carries negative basis and value, so its P/L still reads
/// value − basis. Nothing is derived from a per-share price here (the
/// multiplier trap [`per_symbol_rows`] names); a row without the provider's
/// P/L derives it only from the two provider totals. The symbol is the
/// canonical contract identity (`ROOT YYYY-MM-DD call|put STRIKE`,
/// [`crate::contract::contract_key`]) — the key the trades lifts give the
/// same contract — falling back to the OCC symbol, normalized the same way.
/// A short lot's quantity reads negative.
pub fn option_rows(snap: &Value) -> Option<Vec<crate::estimate::holdings::SymbolPosition>> {
    Some(read_option_rows(snap)?.into_iter().map(|r| r.0).collect())
}

/// [`option_rows`] with each row's [`RowKind`].
pub(super) fn read_option_rows(snap: &Value) -> Option<Vec<ReadRow>> {
    let provider = snap.get("provider").and_then(Value::as_str).unwrap_or("?");
    let stamp = source_for(provider).and_then(|s| s.account).map(|s| s.tax);
    let items = snap
        .get("sources")
        .and_then(|s| s.get(OPTION_POSITIONS_SCHEMA))
        .and_then(|d| d.get("items"))
        .and_then(Value::as_array)?;
    Some(
        items
            .iter()
            .enumerate()
            .filter_map(|(i, row)| {
                let str_of = |k: &str| row.get(k).and_then(Value::as_str);
                let root = str_of("symbol")?;
                let (symbol, canonical) = match (
                    str_of("expiration_date"),
                    str_of("option_type"),
                    money_str(row, "strike_price"),
                ) {
                    (Some(exp), Some(t), Some(strike)) => {
                        (crate::contract::contract_key(root, exp, t, strike), true)
                    }
                    _ => match str_of("occ_symbol").map(crate::contract::normalize_occ_symbol) {
                        Some((key, Some(_))) => (key, true),
                        // No contract identity at all: still screened, but
                        // never under the bare ticker (that would match the
                        // stock's trades as if they were this lot's), and
                        // never under a key another unresolved lot shares
                        // (the holdings join folds equal symbols into one
                        // row) — the provider's option id, else the row's
                        // place in the feed, keeps each lot its own.
                        _ => match str_of("option_id") {
                            Some(id) => (format!("{root} option {id}"), false),
                            None => (format!("{root} option #{}", i + 1), false),
                        },
                    },
                };
                let quantity = str_of("quantity").map(|q| {
                    if str_of("position_type") == Some("short") {
                        format!("-{q}")
                    } else {
                        q.to_string()
                    }
                });
                let money =
                    |k: &str| money_str(row, k).and_then(|s| Amount::parse_valuation(s).ok());
                let market_value = money("market_value");
                let cost_basis = money("cost_basis");
                let unrealized =
                    money("unrealized_pl").or_else(|| Some(market_value? - cost_basis?));
                let position = crate::estimate::holdings::SymbolPosition {
                    provider: provider.to_string(),
                    symbol,
                    quantity,
                    market_value,
                    cost_basis,
                    unrealized,
                    basis_known: true,
                    lots: Vec::new(),
                    as_of: None,
                    account: stamp.map_or(AccountTax::Unreported, |read| read(row)),
                };
                Some((
                    position,
                    RowKind::Option { canonical },
                    account_of(provider, row),
                ))
            })
            .collect(),
    )
}

/// What a snapshot's per-symbol feeds held, per symbol: the evidence the
/// realized engine reconciles the lots carried in from earlier years
/// against ([`crate::estimate::realized::HeldBook`]). Equities and options
/// are told apart as the feeds' readers decide ([`RowKind`]). Options
/// count as covered only when the capture carries them (the
/// option-positions feed was captured, or the per-symbol feed marks option
/// rows, [`OptionMarker::Field`]) and every option row is keyed by its
/// contract identity: a row without one could be any carried contract, so
/// the capture then checks no option lot. A symbol listed more than once
/// (one row per account) sums. Rows tagged with a non-default account
/// (read by the registry's [`PositionSource::account`]) go to that account's own book in `accounts`,
/// because the engine keeps one FIFO book per account; the rest are the
/// default account's. `Err` says why the snapshot cannot bound the
/// carried lots: no per-symbol feed, or a page-capped one (an unlisted
/// symbol would read as sold).
pub fn held_book(
    snap: &Value,
    as_of: &str,
) -> Result<crate::estimate::realized::HeldBook, crate::estimate::realized::UnverifiedReason> {
    use crate::estimate::realized::UnverifiedReason;
    let as_of = as_of.to_string();
    if per_symbol_capped(snap) {
        return Err(UnverifiedReason::PageCapped { as_of });
    }
    let Some(equities) = read_equity_rows(snap) else {
        return Err(UnverifiedReason::NoPerSymbolFeed { as_of });
    };
    let provider = snap.get("provider").and_then(Value::as_str).unwrap_or("?");
    let options = read_option_rows(snap);
    let marks_options = source_for(provider)
        .and_then(|s| s.cost)
        .is_some_and(|k| matches!(k.options, OptionMarker::Field { .. }));
    let covered = options.is_some() || marks_options;
    let rows: Vec<ReadRow> = equities
        .into_iter()
        .chain(options.unwrap_or_default())
        .collect();
    let unkeyed = rows
        .iter()
        .any(|(_, kind, _)| *kind == RowKind::Option { canonical: false });
    let empty = || crate::estimate::realized::HeldBook {
        as_of: as_of.clone(),
        options: if unkeyed {
            Err(UnverifiedReason::UnkeyedOptionRow {
                as_of: as_of.clone(),
            })
        } else if covered {
            Ok(BTreeMap::new())
        } else {
            Err(UnverifiedReason::NoOptionFeed {
                as_of: as_of.clone(),
            })
        },
        equities: BTreeMap::new(),
        unknown: Default::default(),
        accounts: BTreeMap::new(),
        tagged: false,
        default_accounts: Default::default(),
    };
    let mut main = empty();
    main.tagged = rows.iter().any(|(_, _, account)| account.is_some());
    for (row, kind, account) in rows {
        if let Some(number) = account
            .as_ref()
            .filter(|t| t.default)
            .and_then(|t| t.number.clone())
        {
            main.default_accounts.insert(number);
        }
        let book = match account.and_then(|tag| tag.book()) {
            Some(number) => main.accounts.entry(number).or_insert_with(empty),
            None => &mut main,
        };
        let Some(qty) = row
            .quantity
            .as_deref()
            .and_then(crate::estimate::realized::parse_qty)
        else {
            book.unknown.insert(row.symbol);
            continue;
        };
        let held = match kind {
            RowKind::Equity => book.equities.entry(row.symbol).or_insert(0),
            RowKind::Option { .. } => match book.options.as_mut() {
                Ok(options) => options.entry(row.symbol).or_insert(0),
                Err(_) => continue,
            },
        };
        *held += qty;
    }
    Ok(main)
}

/// The per-symbol positions from the latest snapshot per provider.
#[derive(Debug, Default)]
pub struct SymbolPositions {
    pub positions: Vec<crate::estimate::holdings::SymbolPosition>,
    /// Holdings no per-symbol feed shows: a provider with account totals
    /// only, a feed its capture skipped, or a provider whose newest capture
    /// was left out (see
    /// [`crate::estimate::holdings::Uncovered`]).
    pub uncovered: Vec<crate::estimate::holdings::Uncovered>,
    /// Providers whose per-symbol feed was page-capped (`truncated: true`).
    pub capped: Vec<String>,
    /// The position and account feeds whose CLI warned they may be
    /// incomplete (`crate::feed_warning`), as stored with the capture.
    pub warned: Vec<crate::feed_warning::Warned>,
}

/// Read the latest per-symbol positions — by `tax holdings` and by
/// `tax next`'s loss-harvest rung.
pub fn symbol_positions(store: &Store) -> Result<SymbolPositions, CliError> {
    let mut out = SymbolPositions::default();
    let latest = read_latest_snapshots(store, None)?;
    // An asset provider whose newest capture was left out holds positions
    // no row here shows (a loan servicer holds none).
    let debt = |p: &str| source_for(p).is_some_and(|s| s.kind == PositionKind::Debt);
    out.uncovered.extend(
        latest
            .left_out
            .into_iter()
            .filter(|l| !debt(&l.provider))
            .map(|l| crate::estimate::holdings::Uncovered::CaptureLeftOut {
                provider: l.provider,
                why: l.why.reason(),
                remedy: l.why.remedy(),
            }),
    );
    for snap in latest.snapshots {
        if snap.get("kind").and_then(Value::as_str) != Some("asset") {
            continue; // debts have no symbols
        }
        let provider = snap
            .get("provider")
            .and_then(Value::as_str)
            .unwrap_or("?")
            .to_string();
        if per_symbol_capped(&snap) {
            out.capped.push(provider.clone());
        }
        out.warned.extend(crate::feed_warning::of_capture(&snap));
        // A supplementary feed the capture skipped hides that slice of the
        // provider's holdings: typed as not-captured, so every screen voices
        // the gap with its cause.
        out.uncovered.extend(skipped_feeds(&snap, &provider));
        match per_symbol_rows(&snap) {
            Some(rows) => out.positions.extend(rows),
            None => out
                .uncovered
                .push(crate::estimate::holdings::Uncovered::NoPerSymbolFeed(
                    provider,
                )),
        }
    }
    Ok(out)
}

/// The per-symbol slices a snapshot's capture skipped (its `skipped`
/// schemas — a supplementary command the installed CLI lacked), typed so
/// every screen names the cause: `options` for the option-positions feed,
/// the schema itself for anything else. A feed the registry says lists no
/// holdings ([`PositionCommand::holdings`]) uncovers none; a schema the
/// registry no longer declares is counted as one that did.
pub(super) fn skipped_feeds(
    snap: &Value,
    provider: &str,
) -> Vec<crate::estimate::holdings::Uncovered> {
    let lists_holdings = |schema: &str| {
        source_for(provider)
            .and_then(|s| s.commands.iter().find(|c| c.schema == schema))
            .is_none_or(|c| c.holdings)
    };
    snap.get("skipped")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .filter(|schema| lists_holdings(schema))
        .map(
            |schema| crate::estimate::holdings::Uncovered::FeedNotCaptured {
                provider: provider.to_string(),
                feed: match schema {
                    OPTION_POSITIONS_SCHEMA => "options".to_string(),
                    other => other.to_string(),
                },
            },
        )
        .collect()
}

/// A row's money field as its decimal string, whether served as a family
/// Money object (`{"amount": "…"}`) or a bare string (schw's `average_price`).
pub(super) fn money_str<'a>(row: &'a Value, key: &str) -> Option<&'a str> {
    let v = row.get(key)?;
    v.get("amount")
        .and_then(Value::as_str)
        .or_else(|| v.as_str())
}

/// A brokerage-profile row's tax lots (etrd's `lots`, oldest first:
/// `acquired`, signed `quantity`, `cost_basis`, `market_value`, `gain`), as
/// typed lots — empty when the row carries none. A lot's gain is the
/// provider's own figure, else market value − cost basis.
pub(super) fn tax_lots(row: &Value) -> Vec<crate::estimate::holdings::TaxLot> {
    let money =
        |lot: &Value, key: &str| money_str(lot, key).and_then(|s| Amount::parse_valuation(s).ok());
    row.get("lots")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .map(|lot| {
            let text = |key: &str| {
                lot.get(key)
                    .and_then(Value::as_str)
                    .filter(|s| !s.is_empty())
                    .map(str::to_string)
            };
            let cost_basis = money(lot, "cost_basis");
            let market_value = money(lot, "market_value");
            crate::estimate::holdings::TaxLot {
                acquired: text("acquired"),
                quantity: text("quantity"),
                cost_basis,
                market_value,
                unrealized: money(lot, "gain").or_else(|| Some(market_value? - cost_basis?)),
            }
        })
        .collect()
}

/// Whether a snapshot's per-symbol feed says it was page-capped
/// (`truncated: true`), so the holdings view can name the gap.
pub fn per_symbol_capped(snap: &Value) -> bool {
    snap.pointer("/sources/position-list~1v1/truncated")
        .and_then(Value::as_bool)
        == Some(true)
}
