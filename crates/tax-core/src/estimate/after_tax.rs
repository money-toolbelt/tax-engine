//! The **after-tax yield** layer: what each holding's distribution dollar is
//! actually worth to the household, and what a comparable fund's would be.
//!
//! The arithmetic is one multiplication, deliberately: a fund's distribution
//! dollar splits by tax CHARACTER (the committed [`fund_catalog`]) and each
//! character share is priced at the household's **next-dollar marginal rate
//! for that character** — the finite-differenced rates from the ACTUAL engine
//! run, so NIIT, phaseouts, and capital-loss netting all participate. This
//! module never re-derives a rate; it only multiplies:
//!
//! > keep-rate = Σ over characters (share × (1 − marginal rate))
//!
//! Return of capital is kept in full **now** — deferred, not exempt (it
//! reduces basis and is taxed as gain at sale) — and the analysis says so in
//! an engine-owned note whenever a ROC-heavy fund participates.
//!
//! **The state side.** With a residence state ([`StateTax`]), the keep-rate
//! also takes the state's tax on the fund's state-taxable share
//! ([`super::state_character::shares`]): a Treasury fund's U.S.-obligation
//! interest and the in-state share of a muni fund are exempt, other states'
//! muni interest is taxed. The state rate is added to the federal ones; the
//! federal itemized deduction for state tax, which would offset part of it
//! for an itemizer under the SALT cap, is not netted.
//!
//! The honesty contract, same as the rest of the estimate stack:
//! - a held symbol absent from the catalog is NAMED, never guessed;
//! - catalog figures are indicative year-old public data — said once,
//!   engine-owned;
//! - a stamp older than [`STALE_AFTER_DAYS`] at analysis time produces a
//!   computed staleness warning (the analysis date is passed in — no clock
//!   reads in pure code);
//! - every sentence a surface renders is written HERE; commands and the GUI
//!   lay figures out, they never phrase tax.

use super::amount::{percent, Amount, Rate};
use super::fund_catalog::{CharacterMix, FundEntry, PROVENANCE, REFRESH_HINT};
use super::holdings::HoldingRow;
use super::next_dollar::NextDollarAnalysis;
use super::params::Params;
use super::retirement::RetirementHeadroom;
use super::state_character::{self, Residence, StateShares};
use super::state_ma;
use crate::core::time::iso_days;

/// A catalog stamp more than this many days behind the analysis date warns.
/// ~400 days: fund tax character is an ANNUAL classification (the issuer's
/// year-end data), so a stamp should never trail by much more than a year.
pub const STALE_AFTER_DAYS: i64 = 400;
/// An indicative-yield stamp more than this many days behind the analysis
/// date is named. Yields drift monthly while character moves yearly, so the
/// yield goes soft first — about half a year after the February refresh.
pub const YIELD_STALE_AFTER_DAYS: i64 = 180;

/// The three marginal rates a distribution dollar can price at, pulled from
/// the next-dollar analysis by machine id (never by label prose). ROC needs
/// no rate — it is kept in full by construction.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DistributionRates {
    /// `taxable_interest` — non-qualified/ordinary distributions.
    pub ordinary: Rate,
    /// `qualified_dividend`.
    pub qualified: Rate,
    /// `tax_exempt` — usually zero, but the engine decides.
    pub exempt: Rate,
}

impl DistributionRates {
    /// `None` when the analysis is missing a character — impossible from the
    /// real probe set, but a caller must degrade loudly rather than price a
    /// character at a made-up rate.
    pub fn from_next_dollar(nd: &NextDollarAnalysis) -> Option<DistributionRates> {
        let rate = |c: &str| nd.rates.iter().find(|r| r.character == c).map(|r| r.rate);
        Some(DistributionRates {
            ordinary: rate("taxable_interest")?,
            qualified: rate("qualified_dividend")?,
            exempt: rate("tax_exempt")?,
        })
    }
}

/// The household's residence state for the keep-rates: which state's rules
/// split the distribution, and its marginal rate on interest and dividends.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StateTax {
    pub residence: Residence,
    /// The state's marginal rate on interest and dividends. `None` when this
    /// build carries no rate for the state: the exempt shares are still
    /// computed and shown, but the keep-rates stay federal.
    pub rate: Option<Rate>,
    /// Where the rate came from, for the state note (e.g. "the MA Part A
    /// rate in the TY2026 parameters").
    pub rate_source: String,
    /// How the residence was established, for the state note (e.g. "move
    /// fact `move-x`", "--state").
    pub basis: String,
}

impl StateTax {
    /// The residence's state side, with the rate this build carries for the
    /// state: MA's from the year's parameters (`state_ma::distribution_rate`,
    /// with the surtax when the year's MA estimate says it binds); no rate
    /// for any other state. `basis` says how the residence was established.
    pub fn for_residence(
        residence: Residence,
        basis: String,
        params: &Params,
        ma_surtax: bool,
    ) -> StateTax {
        let (rate, rate_source) = match &residence {
            Residence::Taxing(rule) if rule.code == "MA" => {
                let (rate, source) =
                    state_ma::distribution_rate(&params.ma.value, ma_surtax, params.tax_year);
                (Some(rate), source)
            }
            _ => (None, String::new()),
        };
        StateTax {
            residence,
            rate,
            rate_source,
            basis,
        }
    }

    /// The state rule and rate, when the state both has modeled rules and a
    /// known rate.
    fn priced(&self) -> Option<(&'static state_character::StateRule, Rate)> {
        match (&self.residence, self.rate) {
            (Residence::Taxing(rule), Some(rate)) => Some((rule, rate)),
            _ => None,
        }
    }
}

/// The fund's state split for the residence, when the state has rules.
fn state_shares(e: &FundEntry, state: Option<&StateTax>) -> Option<StateShares> {
    match state.map(|s| &s.residence) {
        Some(Residence::Taxing(rule)) => Some(state_character::shares(e, rule)),
        _ => None,
    }
}

/// The state tax on one distribution dollar: the taxable share × the
/// state's rate. Zero without a priced taxing state.
fn state_take(e: &FundEntry, state: Option<&StateTax>) -> Rate {
    match state.and_then(StateTax::priced) {
        Some((rule, rate)) => {
            Rate::from_millionths(state_character::shares(e, rule).taxable).times(rate)
        }
        None => Rate::from_millionths(0),
    }
}

/// The keep-rate after federal AND state tax.
fn keep_with_state(e: &FundEntry, rates: &DistributionRates, state: Option<&StateTax>) -> Rate {
    let federal = keep_rate(&e.mix, rates);
    Rate::from_millionths(federal.millionths() - state_take(e, state).millionths())
}

/// One held symbol's after-tax figures (only symbols with a catalog entry
/// get one — absence is named in the notes, never guessed around).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AfterTaxRow {
    pub symbol: String,
    /// Σ share × (1 − rate) less the state's tax on the state-taxable share:
    /// the fraction of a distribution dollar the household keeps after
    /// federal tax and, with a priced residence state, state tax.
    pub keep_rate: Rate,
    /// The federal-only keep-rate.
    pub federal_keep_rate: Rate,
    /// The share of the distribution dollar the residence state exempts
    /// (U.S.-obligation interest, in-state muni interest). `None` without a
    /// residence state that has modeled rules.
    pub state_exempt_share: Option<Rate>,
    /// The state tax on one distribution dollar. `None` unless the residence
    /// state's rate is known.
    pub state_tax: Option<Rate>,
    /// The keep-rate on one dollar, engine-formatted (`"~64¢"`) — the ONE
    /// rendering of the cents-per-distribution-dollar figure.
    pub keeps_per_dollar: String,
    /// `realized_yield × keep_rate` — only where the join produced an honest
    /// realized yield.
    pub after_tax_yield: Option<Rate>,
    /// Engine-owned ROC caveat when the fund's mix carries return of capital.
    pub roc_note: Option<String>,
}

/// One engine-written comparable-fund sentence; every figure in it computed.
/// The full fund names ride beside the tickers so a surface can expand the
/// bare symbols (the GUI's InfoTip legend) without reaching into the catalog.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Comparison {
    pub held: String,
    pub held_name: String,
    pub comparable: String,
    pub comparable_name: String,
    pub sentence: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AfterTaxAnalysis {
    /// Engine-owned method prose for surfaces to quote (the InfoTip text).
    pub method: &'static str,
    pub rows: Vec<AfterTaxRow>,
    pub comparisons: Vec<Comparison>,
    /// The engine-owned caveats: the indicative-data reading (once), stale
    /// stamps, per-fund catalog notes, and every held symbol the catalog
    /// cannot price.
    pub notes: Vec<String>,
    /// The residence state the keep-rates were figured for, and whether its
    /// rate entered them. `None` when no residence state is known.
    pub state: Option<(String, bool)>,
}

/// The fraction of a distribution dollar kept after tax:
/// `1 − Σ share × rate` with ROC taxed at zero (kept now, deferred via
/// basis). This module owns the TAX judgment — which character prices at
/// which marginal rate — while [`Rate::weighted`] owns the rounding (one
/// i128 sum, so the character shares never accumulate per-term error).
pub fn keep_rate(mix: &CharacterMix, rates: &DistributionRates) -> Rate {
    let taxed = Rate::weighted(&[
        (mix.ordinary, rates.ordinary),
        (mix.qualified, rates.qualified),
        (mix.exempt, rates.exempt),
        // A capital-gain distribution (box 2a) is long-term gain whatever the
        // holding period — it rides the same preferential ladder as a
        // qualified dividend, so the qualified probe prices it.
        (mix.capital_gain, rates.qualified),
        // mix.roc × zero: return of capital is kept in full today.
    ]);
    Rate::from_millionths(1_000_000 - taxed.millionths())
}

/// The engine-owned degrade sentence for when the marginal rates themselves
/// are unavailable (no scenario to run the estimate on). The command passes
/// the machine reason; the phrasing lives here with the rest of the layer's
/// prose.
pub fn rates_unavailable_note(reason: &str) -> String {
    format!(
        "after-tax yields are not computed — they need the household's next-dollar \
         marginal rates from the year's estimate ({reason}); the pre-tax figures \
         are unaffected"
    )
}

/// Decorate the holdings rows with after-tax figures and comparable-fund
/// sentences. Pure: `today` is the analysis date the caller already knows
/// (staleness is computed against it, never against a clock read here);
/// `catalog`/`comparables` are the committed data, parameterized so the
/// tests can exercise every rail without coupling to real fund figures.
pub fn analyze(
    holdings: &[HoldingRow],
    rates: &DistributionRates,
    state: Option<&StateTax>,
    catalog: &[FundEntry],
    comparables: &[(&str, &[&str])],
    today: &str,
) -> AfterTaxAnalysis {
    let entry = |symbol: &str| catalog.iter().find(|e| e.symbol == symbol);
    let today_days = iso_days(today);

    let mut rows: Vec<AfterTaxRow> = Vec::new();
    let mut comparisons: Vec<Comparison> = Vec::new();
    let mut missing: Vec<String> = Vec::new();
    // Notes about the entries that PARTICIPATED, deduped by symbol (an entry
    // can appear as a holding and as several comparables).
    let mut stale: Vec<String> = Vec::new();
    let mut fund_notes: Vec<String> = Vec::new();
    let mut seen: Vec<&str> = Vec::new();
    // The indicative yield is read only by the comparison arithmetic, so its
    // stamp is checked only for the funds a comparison actually quoted.
    let mut yields_quoted: Vec<&str> = Vec::new();
    let mut mark_yield_quoted = |e: &FundEntry, stale: &mut Vec<String>| {
        if yields_quoted.contains(&e.symbol) {
            return;
        }
        yields_quoted.push(e.symbol);
        stale.extend(yield_stale_note(e, today_days, "comparison"));
    };
    let mut mark_used = |e: &FundEntry, stale: &mut Vec<String>, fund_notes: &mut Vec<String>| {
        if seen.contains(&e.symbol) {
            return;
        }
        seen.push(e.symbol);
        match (today_days, iso_days(e.as_of)) {
            (Some(t), Some(stamped)) if t - stamped > STALE_AFTER_DAYS => stale.push(format!(
                "{}'s tax-character data is as of {} — more than {STALE_AFTER_DAYS} days \
                 before this analysis ({today}); fund character moves slowly, but \
                 {REFRESH_HINT}",
                e.symbol, e.as_of
            )),
            (_, None) => stale.push(format!(
                "{}'s tax-character stamp `{}` is not a readable date — treat its \
                 after-tax figures as stale",
                e.symbol, e.as_of
            )),
            _ => {}
        }
        if let Some(note) = e.note {
            fund_notes.push(format!("{}: {}", e.symbol, note));
        }
    };

    for h in holdings {
        let Some(e) = entry(&h.symbol) else {
            // Only a symbol with something to price is a hole worth naming —
            // a non-distributing equity has no distribution dollar to keep.
            if h.ytd_distributions.is_positive() {
                missing.push(h.symbol.clone());
            }
            continue;
        };
        mark_used(e, &mut stale, &mut fund_notes);
        let keep = keep_with_state(e, rates, state);
        let split = state_shares(e, state);
        rows.push(AfterTaxRow {
            symbol: h.symbol.clone(),
            keep_rate: keep,
            federal_keep_rate: keep_rate(&e.mix, rates),
            state_exempt_share: split.as_ref().map(|s| Rate::from_millionths(s.exempt())),
            state_tax: state
                .and_then(StateTax::priced)
                .map(|_| state_take(e, state)),
            keeps_per_dollar: keeps_cents(keep),
            after_tax_yield: h.realized_yield.map(|y| y.times(keep)),
            roc_note: (e.mix.roc > 0).then(|| {
                format!(
                    "{} of {}'s distributions are classified as return of capital — kept \
                     in full today, but deferred rather than tax-free: ROC reduces the \
                     position's basis and is taxed as gain at sale",
                    percent(Rate::from_millionths(e.mix.roc)),
                    h.symbol
                )
            }),
        });

        // The comparable-fund sentences, held symbol → curated peers.
        let Some((_, peers)) = comparables.iter().find(|(s, _)| *s == h.symbol) else {
            continue;
        };
        for peer in *peers {
            let Some(c) = entry(peer) else {
                // Referential integrity is test-enforced on the real data;
                // if a foreign map ever dangles, the skip is named.
                missing.push(format!("{peer} (comparable for {})", h.symbol));
                continue;
            };
            mark_used(c, &mut stale, &mut fund_notes);
            mark_yield_quoted(e, &mut stale);
            mark_yield_quoted(c, &mut stale);
            let held_keep = keep_with_state(e, rates, state);
            let peer_keep = keep_with_state(c, rates, state);
            let sentence = format!(
                "{held} keeps {hk} of every distribution dollar after {scope} at your \
                 marginal rates; {peer} keeps {pk} — at {peer}'s indicative {py} yield that \
                 is {pa} after tax, vs {held}'s indicative {hy} → {ha} after tax",
                scope = tax_scope(state, "tax"),
                held = h.symbol,
                hk = keeps_cents(held_keep),
                peer = c.symbol,
                pk = keeps_cents(peer_keep),
                py = percent(c.indicative_yield),
                pa = percent(c.indicative_yield.times(peer_keep)),
                hy = percent(e.indicative_yield),
                ha = percent(e.indicative_yield.times(held_keep)),
            );
            comparisons.push(Comparison {
                held: h.symbol.clone(),
                held_name: e.name.to_string(),
                comparable: c.symbol.to_string(),
                comparable_name: c.name.to_string(),
                sentence,
            });
        }
    }

    let mut notes: Vec<String> = Vec::new();
    if !rows.is_empty() || !comparisons.is_empty() {
        notes.push(format!(
            "fund tax-character mixes and the comparison yields are INDICATIVE — committed \
             public data ({PROVENANCE}), typically up to a year old, not quotes; your own \
             year-end 1099 decides actual character"
        ));
    }
    if today_days.is_none() {
        notes.push(format!(
            "analysis date `{today}` is not a readable ISO date — catalog staleness was \
             not checked"
        ));
    }
    notes.extend(stale);
    notes.extend(fund_notes);
    let used: Vec<&FundEntry> = seen.iter().filter_map(|s| entry(s)).collect();
    notes.extend(state_notes(state, &used));
    if !missing.is_empty() {
        notes.push(format!(
            "no tax-character data for {} — after-tax yield not computed (never guessed)",
            missing.join(", ")
        ));
    }

    AfterTaxAnalysis {
        state: state.map(|s| (s.residence.code().to_string(), s.priced().is_some())),
        method: "after-tax figures multiply each fund's distribution tax-character mix \
                 (the committed public catalog) by the household's next-dollar marginal \
                 rates from the live estimate — qualified and capital-gain-distribution \
                 shares at the qualified-dividend rate, ordinary/non-qualified shares at the taxable-interest rate, exempt \
                 shares at the engine's tax-exempt rate, and return-of-capital shares kept \
                 in full (deferred via basis reduction, not exempt); with a residence state \
                 whose rate is known, its tax on the state-taxable share (U.S.-obligation \
                 interest and in-state muni interest exempt, other states' muni interest \
                 taxed) is taken too; after-tax yield = realized YTD yield × the keep-rate",
        rows,
        comparisons,
        notes,
    }
}

/// What a figure's tax covers: `federal and <state> tax` with a priced
/// residence state, `unpriced` otherwise.
fn tax_scope(state: Option<&StateTax>, unpriced: &str) -> String {
    match state.and_then(StateTax::priced) {
        Some((rule, _)) => format!("federal and {} tax", rule.code),
        None => unpriced.to_string(),
    }
}

/// The state layer's sentences for the catalog funds that took part.
fn state_notes(state: Option<&StateTax>, used: &[&FundEntry]) -> Vec<String> {
    let mut notes = Vec::new();
    let Some(st) = state else {
        let relevant: Vec<&str> = used
            .iter()
            .filter(|e| e.state.us_government > 0 || e.mix.exempt > 0)
            .map(|e| e.symbol)
            .collect();
        if !relevant.is_empty() {
            notes.push(format!(
                "no residence state is known, so these keep-rates are federal only; {} pay \
                 U.S.-obligation or municipal interest whose state tax depends on the state \
                 (record the move with `tax facts add move`, or pass --state)",
                relevant.join(", ")
            ));
        }
        return notes;
    };
    let basis = &st.basis;
    match &st.residence {
        Residence::NoIncomeTax(code) => notes.push(format!(
            "residence {code} ({basis}) levies no income tax on interest or dividends: the \
             keep-rates are federal only, and a Treasury fund's state exemption is worth \
             nothing there"
        )),
        Residence::Unmodeled(code) => notes.push(format!(
            "residence {code} ({basis}) taxes income, but this analysis carries no rules for \
             its treatment of fund distributions: the keep-rates are federal only"
        )),
        Residence::Taxing(rule) => {
            let code = rule.code;
            notes.push(match st.rate {
                Some(rate) => format!(
                    "state layer: residence {code} ({basis}). The keep-rates take {code} tax \
                     at {} ({}) on each fund's {code}-taxable share, added to the federal \
                     rates; the federal itemized deduction for state tax is not netted. \
                     Rules: {}",
                    percent(rate),
                    st.rate_source,
                    rule.citation
                ),
                None => format!(
                    "state layer: residence {code} ({basis}). This build carries no {code} \
                     rate, so the keep-rates stay federal; the {code}-exempt shares are \
                     computed. Rules: {}",
                    rule.citation
                ),
            });
            for e in used {
                let s = state_character::shares(e, rule);
                if s.exempt() > 0 {
                    let mut parts = Vec::new();
                    if s.us_obligation_exempt > 0 {
                        parts.push(format!(
                            "U.S.-obligation interest {}",
                            percent(Rate::from_millionths(s.us_obligation_exempt))
                        ));
                    }
                    if s.in_state_muni_exempt > 0 {
                        parts.push(format!(
                            "{code} muni interest {}",
                            percent(Rate::from_millionths(s.in_state_muni_exempt))
                        ));
                    }
                    notes.push(format!(
                        "{}: {} of its distribution is exempt from {code} tax ({})",
                        e.symbol,
                        percent(Rate::from_millionths(s.exempt())),
                        parts.join(", ")
                    ));
                }
                if s.muni_taxed > 0 {
                    notes.push(format!(
                        "{}: {} of its distribution is muni interest that is federally exempt \
                         but taxed by {code}",
                        e.symbol,
                        percent(Rate::from_millionths(s.muni_taxed))
                    ));
                }
                notes.extend(s.withheld);
            }
        }
    }
    notes
}

/// One priced holding's yearly tax drag if held in a taxable account.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LocationRow {
    pub symbol: String,
    pub market_value: Amount,
    /// `indicative_yield × (1 − keep_rate)`: the share of the position's value
    /// lost to tax on its distributions each year: federal, plus the residence
    /// state's when its rate is known.
    pub drag_rate: Rate,
    /// `drag_rate × market_value`.
    pub annual_drag: Amount,
}

/// The **asset-location** reading: which holdings cost the most tax to hold
/// in a taxable account, so they are the first to hold inside tax-advantaged
/// room. Informs, does not advise; every figure computed, every sentence
/// written here.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AssetLocation {
    /// Largest annual drag first.
    pub rows: Vec<LocationRow>,
    pub total_drag: Amount,
    /// The year's remaining tax-advantaged contribution room (the
    /// contribution-headroom analysis), echoed so a surface can show it.
    pub shelter_room: Amount,
    pub summary: Option<String>,
    pub method: &'static str,
    pub notes: Vec<String>,
}

/// The note for an indicative-yield stamp older than
/// [`YIELD_STALE_AFTER_DAYS`] at `today_days` (or unreadable) — `None` when
/// fresh or when the analysis date itself is unreadable (that is named once,
/// elsewhere). `figures` names what the yield fed ("comparison", "tax-drag").
fn yield_stale_note(e: &FundEntry, today_days: Option<i64>, figures: &str) -> Option<String> {
    match (today_days, iso_days(e.yield_as_of)) {
        (Some(t), Some(stamped)) if t - stamped > YIELD_STALE_AFTER_DAYS => Some(format!(
            "{}'s indicative yield is as of {} — more than {YIELD_STALE_AFTER_DAYS} days \
             before this analysis; yields drift monthly, so its {figures} arithmetic is soft",
            e.symbol, e.yield_as_of
        )),
        (_, None) => Some(format!(
            "{}'s yield stamp `{}` is not a readable date — treat its {figures} arithmetic \
             as stale",
            e.symbol, e.yield_as_of
        )),
        _ => None,
    }
}

/// Rank the cataloged holdings by the tax their distributions cost
/// each year in a taxable account. `shelter` is the year's contribution
/// headroom: its remaining room is quoted, and its own coverage note says
/// which accounts that room counts.
pub fn asset_location(
    holdings: &[HoldingRow],
    rates: &DistributionRates,
    state: Option<&StateTax>,
    catalog: &[FundEntry],
    shelter: &RetirementHeadroom,
    today: &str,
) -> AssetLocation {
    let shelter_room = shelter.total_remaining;
    let today_days = iso_days(today);
    let mut rows: Vec<LocationRow> = Vec::new();
    let mut unvalued: Vec<&str> = Vec::new();
    let mut stale_yields: Vec<String> = Vec::new();
    for h in holdings {
        let Some(e) = catalog.iter().find(|e| e.symbol == h.symbol) else {
            continue; // the after-tax layer already names uncataloged symbols
        };
        let value = match h.market_value {
            Some(v) if h.value_complete && v.is_positive() => v,
            _ => {
                unvalued.push(&h.symbol);
                continue;
            }
        };
        let taxed =
            Rate::from_millionths(1_000_000 - keep_with_state(e, rates, state).millionths());
        let drag_rate = e.indicative_yield.times(taxed);
        stale_yields.extend(yield_stale_note(e, today_days, "tax-drag"));
        rows.push(LocationRow {
            symbol: h.symbol.clone(),
            market_value: value,
            drag_rate,
            annual_drag: drag_rate.apply(value),
        });
    }
    rows.sort_by(|a, b| {
        b.annual_drag
            .cmp(&a.annual_drag)
            .then_with(|| a.symbol.cmp(&b.symbol))
    });
    let total_drag: Amount = rows.iter().map(|r| r.annual_drag).sum();

    let scope = tax_scope(state, "federal tax");
    let summary = rows.first().map(|top| {
        let mut s = format!(
            "At indicative yields, the {} priced holding(s) cost about {} a year in {} \
             on their distributions in a taxable account. {} carries the most ({} a \
             year, {} of its value) — the least tax-efficient, first in line for \
             tax-advantaged space",
            rows.len(),
            total_drag.money(),
            scope,
            top.symbol,
            top.annual_drag.money(),
            percent(top.drag_rate),
        );
        if let Some(bottom) = rows.last().filter(|_| rows.len() > 1) {
            s.push_str(&format!(
                "; {} costs the least ({} of its value) and is the one to keep in the \
                 taxable account",
                bottom.symbol,
                percent(bottom.drag_rate)
            ));
        }
        s.push('.');
        if shelter_room.is_positive() {
            s.push_str(&format!(
                " This year's remaining tax-advantaged contribution room is {}: new \
                 contributions can buy the high-drag fund inside the account, and the \
                 taxable position need not be sold (a sale realizes its gain or loss).",
                shelter_room.money()
            ));
        } else {
            s.push_str(
                " No tax-advantaged contribution room is left this year as modeled; the \
                 ranking orders what to hold there with next year's room.",
            );
        }
        s
    });

    let mut notes: Vec<String> = Vec::new();
    if !rows.is_empty() {
        notes.push(shelter.coverage_note());
    }
    if !unvalued.is_empty() {
        notes.push(format!(
            "{} carry no complete market value — their annual tax drag is not computed",
            unvalued.join(", ")
        ));
    }
    notes.extend(stale_yields);

    AssetLocation {
        rows,
        total_drag,
        shelter_room,
        summary,
        method: "annual tax drag = market value × the fund's indicative yield × (1 − its \
                 keep-rate), the keep-rate being the distribution tax-character mix priced \
                 at the household's next-dollar marginal rates, plus the residence state's \
                 tax on the state-taxable share when its rate is known (the notes say \
                 which); return of capital counts as kept (its tax is deferred to \
                 the sale through basis). Holdings are read as taxable-account positions",
        notes,
    }
}

/// The keep-rate on one distribution dollar as engine-formatted cents
/// (`"~64¢"`). The `~` is honest: the figure is rounded to the cent and the
/// mix behind it is an annual classification.
fn keeps_cents(keep: Rate) -> String {
    format!("~{}¢", keep.apply(Amount::from_cents(100)).cents())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::estimate::fund_catalog::StateData;

    /// Synthetic catalog — the tests must not couple to real fund figures,
    /// which get refreshed from public data.
    fn catalog() -> Vec<FundEntry> {
        vec![
            FundEntry {
                symbol: "ORDX",
                name: "All-Ordinary Test Fund",
                mix: CharacterMix {
                    ordinary: 1_000_000,
                    qualified: 0,
                    exempt: 0,
                    roc: 0,
                    capital_gain: 0,
                },
                indicative_yield: Rate::from_millionths(50_000), // 5%
                as_of: "2026-01-01",
                yield_as_of: "2026-08-01",
                source: "https://example.com/test-fund",
                note: None,
                state: StateData::NONE,
            },
            FundEntry {
                symbol: "EXMX",
                name: "All-Exempt Test Fund",
                mix: CharacterMix {
                    ordinary: 0,
                    qualified: 0,
                    exempt: 1_000_000,
                    roc: 0,
                    capital_gain: 0,
                },
                indicative_yield: Rate::from_millionths(30_000), // 3%
                as_of: "2026-01-01",
                yield_as_of: "2026-08-01",
                source: "https://example.com/test-fund",
                note: None,
                state: StateData::NONE,
            },
            FundEntry {
                symbol: "ROCX",
                name: "ROC-Heavy Test Fund",
                mix: CharacterMix {
                    ordinary: 250_000,
                    qualified: 500_000,
                    exempt: 0,
                    roc: 250_000,
                    capital_gain: 0,
                },
                indicative_yield: Rate::from_millionths(40_000), // 4%
                as_of: "2026-01-01",
                yield_as_of: "2026-08-01",
                source: "https://example.com/test-fund",
                note: None,
                state: StateData::NONE,
            },
            FundEntry {
                symbol: "OLDX",
                name: "Stale-Stamp Test Fund",
                mix: CharacterMix {
                    ordinary: 1_000_000,
                    qualified: 0,
                    exempt: 0,
                    roc: 0,
                    capital_gain: 0,
                },
                indicative_yield: Rate::from_millionths(20_000),
                as_of: "2025-01-01", // 608 days before the test's today
                yield_as_of: "2025-01-01",
                source: "https://example.com/test-fund",
                note: None,
                state: StateData::NONE,
            },
        ]
    }

    /// Ordinary 30%, qualified 15%, exempt 0%.
    fn rates() -> DistributionRates {
        DistributionRates {
            ordinary: Rate::from_millionths(300_000),
            qualified: Rate::from_millionths(150_000),
            exempt: Rate::from_millionths(0),
        }
    }

    fn held(symbol: &str, yield_millionths: Option<i64>, dividends_cents: i64) -> HoldingRow {
        HoldingRow {
            symbol: symbol.into(),
            providers: vec!["alp".into()],
            market_value: Some(Amount::from_cents(1_000_000)),
            value_complete: true,
            ytd_dividends: Amount::from_cents(dividends_cents),
            ytd_distributions: Amount::from_cents(dividends_cents),
            realized_yield: yield_millionths.map(Rate::from_millionths),
            cost_basis: None,
            unrealized: None,
            as_of: None,
        }
    }

    const TODAY: &str = "2026-09-01";

    /// A 401(k) headroom with `dollars` of room left.
    fn room(dollars: i64) -> RetirementHeadroom {
        use crate::estimate::retirement::{Account, AccountHeadroom};
        RetirementHeadroom {
            accounts: vec![AccountHeadroom {
                account: Account::Traditional401k,
                limit: Amount::from_dollars(24_500),
                contributed: Amount::from_dollars(24_500 - dollars),
                remaining: Amount::from_dollars(dollars),
                deductible_remaining: Amount::from_dollars(dollars),
                tax_saving_if_maxed: Amount::ZERO,
                note: None,
            }],
            total_remaining: Amount::from_dollars(dollars),
            total_tax_saving: Amount::ZERO,
        }
    }

    #[test]
    fn asset_location_ranks_holdings_by_annual_tax_drag() {
        let cat = catalog();
        let mut unvalued = held("OLDX", None, 0);
        unvalued.value_complete = false;
        let holdings = vec![
            held("EXMX", None, 0),
            held("ROCX", None, 0),
            held("ORDX", None, 0),
            held("MYST", None, 0), // uncataloged: left to the after-tax notes
            unvalued,
        ];
        let loc = asset_location(&holdings, &rates(), None, &cat, &room(7_000), TODAY);
        let order: Vec<&str> = loc.rows.iter().map(|r| r.symbol.as_str()).collect();
        assert_eq!(order, vec!["ORDX", "ROCX", "EXMX"]);
        // $10,000 each. ORDX: 5% yield × 30% taxed = 1.5% → $150 a year.
        assert_eq!(loc.rows[0].drag_rate, Rate::from_millionths(15_000));
        assert_eq!(loc.rows[0].annual_drag, Amount::from_dollars(150));
        // ROCX: 4% × 15% taxed (ROC counts as kept) = 0.6% → $60.
        assert_eq!(loc.rows[1].annual_drag, Amount::from_dollars(60));
        // EXMX: exempt, no drag.
        assert_eq!(loc.rows[2].annual_drag, Amount::ZERO);
        assert_eq!(loc.total_drag, Amount::from_dollars(210));
        let s = loc.summary.as_deref().unwrap();
        assert!(s.contains("about $210.00 a year"), "{s}");
        assert!(
            s.contains("ORDX carries the most ($150.00 a year, 1.5% of its value)"),
            "{s}"
        );
        assert!(s.contains("EXMX costs the least (0%"), "{s}");
        assert!(s.contains("room is $7000.00"), "{s}");
        let notes = loc.notes.join(" | ");
        assert!(
            notes.contains("OLDX carry no complete market value"),
            "{notes}"
        );
        assert!(
            notes.contains("contribution room counts the 401(k) the scenario marks"),
            "{notes}"
        );

        // No room left: the summary says so instead of quoting a figure.
        let loc = asset_location(&holdings[..1], &rates(), None, &cat, &room(0), TODAY);
        let s = loc.summary.as_deref().unwrap();
        assert!(
            s.contains("No tax-advantaged contribution room is left"),
            "{s}"
        );
        assert!(!s.contains("costs the least"), "one row has no bottom: {s}");
        // Nothing cataloged: no rows, no summary, no notes.
        let loc = asset_location(
            &[held("MYST", None, 0)],
            &rates(),
            None,
            &cat,
            &room(0),
            TODAY,
        );
        assert!(loc.rows.is_empty() && loc.summary.is_none() && loc.notes.is_empty());
    }

    #[test]
    fn keep_rate_prices_each_character_at_its_marginal_rate() {
        let cat = catalog();
        let r = rates();
        // 100% ordinary at 30% → keep 70%.
        assert_eq!(keep_rate(&cat[0].mix, &r), Rate::from_millionths(700_000));
        // 100% exempt at 0% → keep 100%.
        assert_eq!(keep_rate(&cat[1].mix, &r), Rate::from_millionths(1_000_000));
        // 25% ord × 30% + 50% qual × 15% = 15% taxed; ROC kept → keep 85%.
        assert_eq!(keep_rate(&cat[2].mix, &r), Rate::from_millionths(850_000));
    }

    /// A capital-gain distribution is long-term gain regardless of how long
    /// the shares were held, so it prices at the qualified rate — never the
    /// ordinary one, and never kept untaxed like ROC.
    #[test]
    fn a_capital_gain_distribution_prices_at_the_qualified_rate() {
        let mix = CharacterMix {
            ordinary: 500_000,
            qualified: 0,
            exempt: 0,
            roc: 0,
            capital_gain: 500_000,
        };
        // 50% × 30% + 50% × 15% = 22.5% taxed → keep 77.5%.
        assert_eq!(keep_rate(&mix, &rates()), Rate::from_millionths(775_000));
    }

    #[test]
    fn after_tax_yield_multiplies_the_realized_yield_by_the_keep_rate() {
        let cat = catalog();
        // ORDX realized 4% YTD, keeps 70% → 2.8% after tax, "~70¢" per dollar.
        let a = analyze(
            &[held("ORDX", Some(40_000), 40_000)],
            &rates(),
            None,
            &cat,
            &[],
            TODAY,
        );
        assert_eq!(a.rows.len(), 1);
        let row = &a.rows[0];
        assert_eq!(row.keep_rate, Rate::from_millionths(700_000));
        assert_eq!(row.after_tax_yield, Some(Rate::from_millionths(28_000)));
        assert_eq!(row.keeps_per_dollar, "~70¢");
        assert!(row.roc_note.is_none());
        // The indicative caveat rides exactly once.
        assert_eq!(
            a.notes.iter().filter(|n| n.contains("INDICATIVE")).count(),
            1
        );
    }

    #[test]
    fn exempt_distributions_keep_the_full_dollar() {
        let cat = catalog();
        let a = analyze(
            &[held("EXMX", Some(30_000), 30_000)],
            &rates(),
            None,
            &cat,
            &[],
            TODAY,
        );
        let row = &a.rows[0];
        assert_eq!(row.keeps_per_dollar, "~100¢");
        // After-tax yield IS the realized yield: nothing was taken.
        assert_eq!(row.after_tax_yield, Some(Rate::from_millionths(30_000)));
    }

    #[test]
    fn roc_is_kept_now_and_named_as_deferred_not_exempt() {
        let cat = catalog();
        let a = analyze(
            &[held("ROCX", Some(40_000), 40_000)],
            &rates(),
            None,
            &cat,
            &[],
            TODAY,
        );
        let row = &a.rows[0];
        assert_eq!(row.keep_rate, Rate::from_millionths(850_000));
        let note = row.roc_note.as_ref().expect("ROC must be named");
        assert!(note.contains("25%"), "{note}");
        assert!(note.contains("reduces the position's basis"), "{note}");
    }

    #[test]
    fn a_symbol_without_catalog_data_is_named_never_guessed() {
        let cat = catalog();
        let a = analyze(
            &[held("MYST", Some(20_000), 5_000), held("ORDX", None, 0)],
            &rates(),
            None,
            &cat,
            &[],
            TODAY,
        );
        // MYST gets NO row; ORDX gets one even without a realized yield
        // (its keep-rate is still an honest, useful figure).
        assert_eq!(a.rows.len(), 1);
        assert_eq!(a.rows[0].symbol, "ORDX");
        assert_eq!(a.rows[0].after_tax_yield, None);
        let missing = a
            .notes
            .iter()
            .find(|n| n.contains("no tax-character data"))
            .expect("the hole is named");
        assert!(missing.contains("MYST"), "{missing}");
        // A held symbol paying nothing is not a hole — nothing to price.
        let a = analyze(&[held("NODIV", None, 0)], &rates(), None, &cat, &[], TODAY);
        assert!(a.rows.is_empty());
        assert!(
            !a.notes.iter().any(|n| n.contains("no tax-character data")),
            "{:?}",
            a.notes
        );
    }

    #[test]
    fn a_stale_stamp_warns_computed_from_the_analysis_date() {
        let cat = catalog();
        let a = analyze(
            &[held("OLDX", Some(10_000), 10_000)],
            &rates(),
            None,
            &cat,
            &[],
            TODAY,
        );
        let stale = a
            .notes
            .iter()
            .find(|n| n.contains("as of 2025-01-01"))
            .expect("staleness must be computed and named");
        assert!(stale.contains("OLDX"), "{stale}");
        assert!(stale.contains("400 days"), "{stale}");
        // The same stamp is FRESH from an earlier analysis date — the
        // warning is a computation, not an annotation.
        let a = analyze(
            &[held("OLDX", Some(10_000), 10_000)],
            &rates(),
            None,
            &cat,
            &[],
            "2025-06-01",
        );
        assert!(
            !a.notes.iter().any(|n| n.contains("as of 2025-01-01")),
            "{:?}",
            a.notes
        );
    }

    /// The yield stamp has its own, shorter threshold, and is checked only
    /// where the indicative yield is read: a comparison quoting the fund.
    #[test]
    fn a_stale_yield_stamp_is_named_where_a_comparison_quotes_it() {
        let mut cat = catalog();
        cat[0].yield_as_of = "2026-01-01"; // 243 days before TODAY
        let map: Vec<(&str, &[&str])> = vec![("ORDX", &["EXMX"])];
        let a = analyze(
            &[held("ORDX", Some(10_000), 10_000)],
            &rates(),
            None,
            &cat,
            &map,
            TODAY,
        );
        let note = a
            .notes
            .iter()
            .find(|n| n.contains("indicative yield is as of 2026-01-01"))
            .expect("a stale yield stamp must be named");
        assert!(note.contains("ORDX") && note.contains("180 days"), "{note}");
        assert!(note.contains("comparison arithmetic"), "{note}");
        assert!(
            !a.notes
                .iter()
                .any(|n| n.contains("tax-character data is as of")),
            "the character stamp is fresh: {:?}",
            a.notes
        );
        // No comparison quotes ORDX's yield (its row uses the realized
        // yield), so nothing is said.
        let a = analyze(
            &[held("ORDX", Some(10_000), 10_000)],
            &rates(),
            None,
            &cat,
            &[],
            TODAY,
        );
        assert!(
            !a.notes
                .iter()
                .any(|n| n.contains("indicative yield is as of")),
            "{:?}",
            a.notes
        );
        // Inside the threshold, nothing is said either.
        cat[0].yield_as_of = "2026-06-01";
        let a = analyze(
            &[held("ORDX", Some(10_000), 10_000)],
            &rates(),
            None,
            &cat,
            &map,
            TODAY,
        );
        assert!(
            !a.notes
                .iter()
                .any(|n| n.contains("indicative yield is as of")),
            "{:?}",
            a.notes
        );
    }

    /// Asset location's drag is indicative yield × tax, so a stale yield
    /// stamp is named there too.
    #[test]
    fn asset_location_names_a_stale_yield_stamp() {
        let mut cat = catalog();
        cat[0].yield_as_of = "2026-01-01";
        let loc = asset_location(
            &[held("ORDX", Some(10_000), 10_000)],
            &rates(),
            None,
            &cat,
            &room(0),
            TODAY,
        );
        assert!(
            loc.notes.iter().any(
                |n| n.contains("ORDX's indicative yield is as of 2026-01-01")
                    && n.contains("tax-drag arithmetic")
            ),
            "{:?}",
            loc.notes
        );
        cat[0].yield_as_of = "2026-06-01";
        let loc = asset_location(
            &[held("ORDX", Some(10_000), 10_000)],
            &rates(),
            None,
            &cat,
            &room(0),
            TODAY,
        );
        assert!(
            !loc.notes.iter().any(|n| n.contains("indicative yield")),
            "{:?}",
            loc.notes
        );
    }

    #[test]
    fn comparisons_compute_both_sides_from_the_same_rates() {
        let cat = catalog();
        let map: Vec<(&str, &[&str])> = vec![("ORDX", &["EXMX"])];
        let a = analyze(
            &[held("ORDX", Some(40_000), 40_000)],
            &rates(),
            None,
            &cat,
            &map,
            TODAY,
        );
        assert_eq!(a.comparisons.len(), 1);
        let c = &a.comparisons[0];
        assert_eq!((c.held.as_str(), c.comparable.as_str()), ("ORDX", "EXMX"));
        // The catalog names ride along so surfaces can expand the tickers.
        assert_eq!(c.held_name, "All-Ordinary Test Fund");
        assert_eq!(c.comparable_name, "All-Exempt Test Fund");
        // Every figure computed: ORDX keeps 70¢, EXMX 100¢; EXMX's 3%
        // indicative stays 3% after tax; ORDX's 5% indicative nets 3.5%.
        assert!(c.sentence.contains("~70¢"), "{}", c.sentence);
        assert!(c.sentence.contains("~100¢"), "{}", c.sentence);
        assert!(c.sentence.contains("indicative 3% yield"), "{}", c.sentence);
        assert!(c.sentence.contains("3% after tax"), "{}", c.sentence);
        assert!(c.sentence.contains("5% → 3.5% after tax"), "{}", c.sentence);
    }

    #[test]
    fn a_dangling_comparable_is_skipped_and_named() {
        let cat = catalog();
        let map: Vec<(&str, &[&str])> = vec![("ORDX", &["GONE"])];
        let a = analyze(
            &[held("ORDX", Some(40_000), 40_000)],
            &rates(),
            None,
            &cat,
            &map,
            TODAY,
        );
        assert!(a.comparisons.is_empty());
        assert!(
            a.notes
                .iter()
                .any(|n| n.contains("GONE (comparable for ORDX)")),
            "{:?}",
            a.notes
        );
    }

    /// A synthetic Treasury fund (90% U.S.-obligation interest, quarter-end
    /// test unrecorded) and a national muni fund (10% MA, 20% NY).
    fn state_catalog() -> Vec<FundEntry> {
        let mut cat = catalog();
        cat.push(FundEntry {
            symbol: "TRSX",
            name: "Treasury Test Fund",
            mix: cat[0].mix,
            indicative_yield: Rate::from_millionths(40_000),
            as_of: "2026-01-01",
            yield_as_of: "2026-08-01",
            source: "https://example.com/test-fund",
            note: None,
            state: StateData {
                us_government: 900_000,
                ..StateData::NONE
            },
        });
        cat.push(FundEntry {
            symbol: "MUNX",
            name: "Muni Test Fund",
            mix: cat[1].mix,
            indicative_yield: Rate::from_millionths(30_000),
            as_of: "2026-01-01",
            yield_as_of: "2026-08-01",
            source: "https://example.com/test-fund",
            note: None,
            state: StateData {
                exempt_by_state: &[("MA", 100_000), ("NY", 200_000)],
                ..StateData::NONE
            },
        });
        cat
    }

    fn resident(code: &str, rate: Option<i64>) -> StateTax {
        StateTax {
            residence: Residence::of(code).unwrap(),
            rate: rate.map(Rate::from_millionths),
            rate_source: "the test rate".into(),
            basis: "--state".into(),
        }
    }

    /// The rate comes from the year's parameters for MA (5%, 9% with the
    /// surtax binding); a state without a rate in this build gets none.
    #[test]
    fn for_residence_prices_ma_from_the_params_and_no_other_state() {
        let params = Params::load(2026).unwrap();
        let ma = |surtax| {
            StateTax::for_residence(
                Residence::of("MA").unwrap(),
                "--state".into(),
                &params,
                surtax,
            )
        };
        assert_eq!(ma(false).rate, Some(Rate::from_millionths(50_000)));
        assert_eq!(ma(true).rate, Some(Rate::from_millionths(90_000)));
        assert!(ma(true).rate_source.contains("surtax"));
        for code in ["NY", "FL", "OR"] {
            let st = StateTax::for_residence(
                Residence::of(code).unwrap(),
                "--state".into(),
                &params,
                true,
            );
            assert_eq!(st.rate, None, "{code}");
            assert_eq!(st.residence.code(), code);
        }
    }

    /// M.G.L. c. 62 § 2(a)(2)(A): a MA resident pays no MA tax on the fund's
    /// U.S.-obligation share, so only 10% of the Treasury fund's dollar
    /// carries the 5% state rate.
    #[test]
    fn a_treasury_funds_keep_rate_reflects_the_state_exemption() {
        let cat = state_catalog();
        let ma = resident("MA", Some(50_000));
        let a = analyze(
            &[
                held("TRSX", Some(40_000), 40_000),
                held("ORDX", Some(40_000), 40_000),
            ],
            &rates(),
            Some(&ma),
            &cat,
            &[],
            TODAY,
        );
        let trsx = a.rows.iter().find(|r| r.symbol == "TRSX").unwrap();
        // Federal keep 70%; MA takes 10% × 5% = 0.5% → 69.5%.
        assert_eq!(trsx.federal_keep_rate, Rate::from_millionths(700_000));
        assert_eq!(trsx.state_tax, Some(Rate::from_millionths(5_000)));
        assert_eq!(trsx.keep_rate, Rate::from_millionths(695_000));
        assert_eq!(
            trsx.state_exempt_share,
            Some(Rate::from_millionths(900_000))
        );
        // The all-ordinary fund with no U.S.-obligation share pays MA on all
        // of it: 70% − 5% = 65%.
        let ordx = a.rows.iter().find(|r| r.symbol == "ORDX").unwrap();
        assert_eq!(ordx.keep_rate, Rate::from_millionths(650_000));
        assert_eq!(ordx.state_exempt_share, Some(Rate::from_millionths(0)));
        assert_eq!(a.state, Some(("MA".to_string(), true)));
        let notes = a.notes.join(" | ");
        assert!(
            notes.contains("state layer: residence MA (--state)"),
            "{notes}"
        );
        assert!(notes.contains("§ 2(a)(2)(A)"), "{notes}");
        assert!(
            notes.contains(
                "TRSX: 90% of its distribution is exempt from MA tax \
                            (U.S.-obligation interest 90%)"
            ),
            "{notes}"
        );
    }

    /// § 2(a)(2)(I) and § 2(a)(1)(A): the MA share of the muni fund is
    /// exempt; the other 90% is federally exempt but MA-taxed.
    #[test]
    fn out_of_state_muni_interest_costs_state_tax() {
        let cat = state_catalog();
        let ma = resident("MA", Some(50_000));
        let a = analyze(
            &[held("MUNX", Some(30_000), 30_000)],
            &rates(),
            Some(&ma),
            &cat,
            &[],
            TODAY,
        );
        // 90% × 5% = 4.5% state tax on a federally exempt dollar.
        assert_eq!(a.rows[0].keep_rate, Rate::from_millionths(955_000));
        let notes = a.notes.join(" | ");
        assert!(notes.contains("MA muni interest 10%"), "{notes}");
        assert!(
            notes.contains(
                "MUNX: 90% of its distribution is muni interest that is \
                            federally exempt but taxed by MA"
            ),
            "{notes}"
        );
    }

    #[test]
    fn a_comparison_and_the_tax_drag_carry_the_state_side() {
        let cat = state_catalog();
        let ma = resident("MA", Some(50_000));
        let map: Vec<(&str, &[&str])> = vec![("ORDX", &["TRSX"])];
        let a = analyze(
            &[held("ORDX", Some(40_000), 40_000)],
            &rates(),
            Some(&ma),
            &cat,
            &map,
            TODAY,
        );
        let s = &a.comparisons[0].sentence;
        assert!(s.contains("after federal and MA tax"), "{s}");
        assert!(s.contains("~65¢") && s.contains("~70¢"), "{s}");
        // TRSX: 4% × (1 − 69.5%) = 1.22% of $10,000 = $122 a year.
        let loc = asset_location(
            &[held("TRSX", None, 0)],
            &rates(),
            Some(&ma),
            &cat,
            &room(0),
            TODAY,
        );
        assert_eq!(loc.rows[0].annual_drag, Amount::from_dollars(122));
        assert!(
            loc.summary.unwrap().contains("in federal and MA tax"),
            "the summary names the state"
        );
    }

    /// Florida levies no income tax: the keep-rate is the federal one, and
    /// the note says why the exemption is worth nothing there.
    #[test]
    fn a_no_income_tax_state_leaves_the_keep_rate_federal() {
        let cat = state_catalog();
        let fl = resident("FL", None);
        let a = analyze(
            &[held("TRSX", Some(40_000), 40_000)],
            &rates(),
            Some(&fl),
            &cat,
            &[],
            TODAY,
        );
        let row = &a.rows[0];
        assert_eq!(row.keep_rate, row.federal_keep_rate);
        assert_eq!((row.state_tax, row.state_exempt_share), (None, None));
        assert_eq!(a.state, Some(("FL".to_string(), false)));
        assert!(
            a.notes
                .iter()
                .any(|n| n.contains("FL (--state) levies no income tax")),
            "{:?}",
            a.notes
        );
    }

    /// A taxing state with rules but no rate in this build: the exempt share
    /// is computed, the keep-rate stays federal, and the note says so. A
    /// taxing state without rules is named as unmodeled.
    #[test]
    fn an_unpriced_or_unmodeled_state_is_named_not_guessed() {
        let cat = state_catalog();
        let ny = resident("NY", None);
        let a = analyze(
            &[held("TRSX", Some(40_000), 40_000)],
            &rates(),
            Some(&ny),
            &cat,
            &[],
            TODAY,
        );
        let row = &a.rows[0];
        assert_eq!(row.keep_rate, row.federal_keep_rate);
        assert_eq!(row.state_tax, None);
        // 20 NYCRR 112.3: the asset test is unrecorded, so NY exempts nothing.
        assert_eq!(row.state_exempt_share, Some(Rate::from_millionths(0)));
        let notes = a.notes.join(" | ");
        assert!(notes.contains("carries no NY rate"), "{notes}");
        assert!(
            notes.contains("publishes no result for that test"),
            "{notes}"
        );

        let or = resident("OR", None);
        let a = analyze(
            &[held("TRSX", Some(40_000), 40_000)],
            &rates(),
            Some(&or),
            &cat,
            &[],
            TODAY,
        );
        assert!(
            a.notes
                .iter()
                .any(|n| n.contains("OR (--state) taxes income, but")),
            "{:?}",
            a.notes
        );
        // No residence at all: named once, listing the funds it matters for.
        let a = analyze(
            &[held("TRSX", Some(40_000), 40_000), held("ORDX", None, 0)],
            &rates(),
            None,
            &cat,
            &[],
            TODAY,
        );
        let note = a
            .notes
            .iter()
            .find(|n| n.contains("no residence state is known"))
            .expect("the missing residence is named");
        assert!(note.contains("TRSX") && !note.contains("ORDX"), "{note}");
        assert_eq!(a.state, None);
    }

    #[test]
    fn rates_extract_from_the_next_dollar_analysis_by_machine_id() {
        use crate::estimate::next_dollar::NextDollar;
        let nd = NextDollarAnalysis {
            probe: Amount::from_cents(100_000),
            method: "",
            rates: vec![
                NextDollar {
                    character: "taxable_interest",
                    label: "",
                    note: None,
                    tax_on_probe: Amount::ZERO,
                    rate: Rate::from_millionths(358_000),
                },
                NextDollar {
                    character: "qualified_dividend",
                    label: "",
                    note: None,
                    tax_on_probe: Amount::ZERO,
                    rate: Rate::from_millionths(188_000),
                },
                NextDollar {
                    character: "tax_exempt",
                    label: "",
                    note: None,
                    tax_on_probe: Amount::ZERO,
                    rate: Rate::from_millionths(0),
                },
            ],
        };
        let r = DistributionRates::from_next_dollar(&nd).expect("all characters present");
        assert_eq!(r.ordinary, Rate::from_millionths(358_000));
        assert_eq!(r.qualified, Rate::from_millionths(188_000));
        assert_eq!(r.exempt, Rate::from_millionths(0));
        // A missing character degrades to None, never to a made-up rate.
        let mut partial = nd;
        partial.rates.retain(|r| r.character != "tax_exempt");
        assert!(DistributionRates::from_next_dollar(&partial).is_none());
    }
}
