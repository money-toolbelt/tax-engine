//! The warnings and statements the analysis carries, in words.

use super::*;

/// The scope sentence's account of the lot history: which years each
/// provider's lots come from.
pub(super) fn history_scope(
    history: &[ProviderHistory],
    labels: &BTreeMap<String, String>,
) -> String {
    if history.iter().all(|h| h.gap.is_none()) {
        return "lots come from this year's capture only (no earlier year was read), so a \
                lot opened before it cannot be matched or recognized as long-term"
            .into();
    }
    let per: Vec<String> = history
        .iter()
        .map(|h| {
            let lots = match (h.from_year, h.gap) {
                (Some(from), _) => format!("{} lots from {from}", shown(labels, &h.provider)),
                (None, Some(gap)) => {
                    format!(
                        "{} lots from this year (no {} capture)",
                        shown(labels, &h.provider),
                        gap.year
                    )
                }
                (None, None) => format!("{} lots from this year", shown(labels, &h.provider)),
            };
            let next = match h.next_year {
                Some(NextYear::Read) => "next year's capture read",
                Some(NextYear::Missing) => "no next-year capture",
                Some(NextYear::Unreadable) => "next year's capture UNREADABLE",
                None => "next year not read",
            };
            format!("{lots}, {next}")
        })
        .collect();
    format!(
        "lots opened in earlier years come from those years' captures, and a replacement \
         bought in the first 30 days of the next year from its capture where one was read \
         ({})",
        per.join("; ")
    )
}

/// The `realized_section_1256` statement: each instrument with its rows and
/// net, the 60/40 split the figure carries, the § 1091 exemption, and what
/// stays unmodeled (a carried lot's prior-year mark, the year-end mark of
/// the lots still open).
pub(super) fn section_1256_statement(s: &Section1256, labels: &BTreeMap<String, String>) -> String {
    let listed: Vec<String> = s
        .instruments
        .iter()
        .map(|i| {
            let mut rows = format!("{} trade row(s)", i.trade_rows);
            if i.non_trade_rows > 0 {
                rows.push_str(&format!(", {} expiry/assignment row(s)", i.non_trade_rows));
            }
            let closed = if i.pairs > 0 {
                format!("; net {} on {} closed slice(s)", i.pl.money(), i.pairs)
            } else {
                String::new()
            };
            format!(
                "{} ({}, {}: {rows}{closed})",
                i.root,
                i.kind.label(),
                shown(labels, &i.provider)
            )
        })
        .collect();
    let mut text = format!(
        "§ 1256 contracts (Form 6781) in the captured trades: {}. Their net {} on the \
         year's closes is split 60% long-term ({}) / 40% short-term ({}) whatever the \
         holding period (IRC § 1256(a)(3); Form 6781 lines 7–9, Schedule D lines 11 and \
         4), and the realized figure carries it that way. § 1091 does not apply to them \
         (§ 1256(f)(5), with § 1256(c)(1) for closes during the year), so they are \
         outside the wash-sale scan",
        listed.join("; "),
        s.matched_pl.money(),
        s.long_term.money(),
        s.short_term.money(),
    );
    if s.carried_pairs > 0 {
        text.push_str(&format!(
            ". {} closed slice(s) ({} net) close a lot opened before the year: the prior \
             year marked it to market and § 1256(a)(2) adjusts this year's gain by that \
             mark, which the captures do not hold, so their P/L runs from the original cost",
            s.carried_pairs,
            s.carried_pl.money(),
        ));
    }
    if s.open_lots > 0 {
        text.push_str(&format!(
            ". {} § 1256 lot(s) are open at capture end, carried as untaxed basis ({}): \
             § 1256(a)(1) marks them to market at the year's last business day, which \
             needs a price for that day the captures do not hold, so that mark is NOT \
             modeled",
            s.open_lots,
            s.open_basis.money(),
        ));
    }
    text.push_str(
        ". Reconcile against the broker's 1099-B section 1256 boxes (8–11) and Form 6781",
    );
    text
}

/// A book's label as a warning names it (`books` id → label, else
/// [`crate::accounts::fallback_label`]).
pub(super) fn shown(labels: &BTreeMap<String, String>, book: &str) -> String {
    labels
        .get(book)
        .cloned()
        .unwrap_or_else(|| crate::accounts::fallback_label(book))
}

/// A book's own label, before the year's labels are collected.
pub(super) fn book_name(source: &ProviderTrades) -> String {
    source
        .label
        .clone()
        .unwrap_or_else(|| crate::accounts::fallback_label(&source.provider))
}

/// One provider's rule-apportioned multi-leg orders for the estimate
/// warning: the counts and premium per cause, then the adapter's own note
/// on its rule and remedy. `None` when it estimated none.
pub(super) fn leg_estimate_line(source: &ProviderTrades) -> Option<String> {
    if source.leg_estimates.is_empty() {
        return None;
    }
    let orders: usize = source.leg_estimates.values().map(|t| t.orders).sum();
    let premium: Amount = source.leg_estimates.values().map(|t| t.premium).sum();
    let causes: Vec<String> = source
        .leg_estimates
        .iter()
        .map(|(cause, t)| format!("{}: {}", cause.label(), t.orders))
        .collect();
    let mut line = format!(
        "{}: {orders} order(s), {} of net premium ({})",
        book_name(source),
        premium.money(),
        causes.join(", ")
    );
    if let Some(note) = &source.leg_estimate_note {
        line.push_str(&format!(" — {note}"));
    }
    Some(line)
}

/// How many symbols a phantom warning names before "and N more".
pub(super) const PHANTOM_SYMBOLS_NAMED: usize = 8;

/// The phantom lots' warnings: `realized_phantom_lots` for the lots that
/// leave a question (named per book, then by symbol, largest basis first,
/// then what each class means, what the captures could not show, and what
/// to do), and `realized_phantom_lots_expired`, information only, for the
/// options that expired before the year.
pub(super) fn phantom_warnings(out: &RealizedYtd) -> Vec<(&'static str, String)> {
    let mut warnings = Vec::new();
    let year = out
        .history
        .iter()
        .find_map(|h| h.year)
        .map_or_else(|| "the year".to_string(), |y| y.to_string());
    let (asking, expired): (Vec<&PhantomLot>, Vec<&PhantomLot>) =
        out.phantom_lots.iter().partition(|l| l.class.asks());
    if !asking.is_empty() {
        let books = phantom_books(out, &asking, true);
        let mut text = format!(
            "lots carried in from earlier years' captures exceed what the positions capture \
             allows (held on its day, less the year's trades before it): {}. By symbol, \
             largest basis first: {}.",
            books.join("; "),
            phantom_symbols(out, &asking),
        );
        let class = |c: PhantomClass, short: bool| {
            PhantomSum::of(
                asking
                    .iter()
                    .copied()
                    .filter(|l| l.class == c && l.short == short),
            )
        };
        let long = class(PhantomClass::Unrecorded, false);
        if long.lots > 0 {
            text.push_str(&format!(
                " {} long lot(s) in {} symbol(s), {} of cost, are shares the replay still held \
                 that left by a route the order feed does not record: a transfer out, a \
                 corporate action, or an exercise or assignment that delivered them (shares \
                 called away).",
                long.lots,
                long.symbols,
                long.long_basis.money(),
            ));
        }
        let short = class(PhantomClass::Unrecorded, true);
        if short.lots > 0 {
            text.push_str(&format!(
                " {} short lot(s) in {} symbol(s), {} of proceeds, are sales the replay booked \
                 as opening a short, because the shares they sold arrived by such a route (a \
                 transfer in, a corporate action, a stock reward, an exercise or assignment \
                 that delivered them) or before the lot history starts: unless the account \
                 really sold short, each sale's gain or loss belonged to its own year's return, \
                 on a basis the captures never saw.",
                short.lots,
                short.symbols,
                (-short.short_basis).money(),
            ));
        }
        let in_year: Vec<&PhantomLot> = asking
            .iter()
            .copied()
            .filter(|l| l.class == PhantomClass::ExpiresInYear)
            .collect();
        if !in_year.is_empty() {
            let s = PhantomSum::of(in_year.iter().copied());
            let premium: Amount = in_year.iter().map(|l| -l.basis).sum();
            text.push_str(&format!(
                " {} option lot(s) in {} contract(s) expire during {year} with no expiration, \
                 exercise or assignment row before the positions capture: each expired or was \
                 exercised or assigned, and if that happened in {year} its premium is realized \
                 on this year's return, so these CAN change the figure (under the \
                 worthless-expiry reading they would realize {}).",
                s.lots,
                s.symbols,
                premium.money(),
            ));
        }
        let routes = expired_routes(&asking, &expired);
        if !routes.is_empty() {
            text.push_str(&format!(
                " The same book holds option contracts that expired before {year} with no \
                 event row (`realized_phantom_lots_expired`) on {} of these symbol(s): {}. An \
                 exercise or assignment at expiry moves {SHARES_PER_CONTRACT} shares a \
                 contract, so those contracts are the likeliest route.",
                routes.len(),
                routes.join(", "),
            ));
        }
        text.push_str(
            " The excess was closed oldest-first at the year boundary as an UNKNOWN \
             DISPOSITION: no realized gain or loss, not matched against this year's sales, not \
             a wash replacement, and its basis is in no figure (`phantom_lots` lists every \
             lot).",
        );
        let gaps = feed_gap_lines(out, &asking);
        if gaps.is_empty() {
            text.push_str(
                " Every capture these lots span carries all of its provider's feeds, and the \
                 replay applies each option event and transfer row in them, so no captured row \
                 records these dispositions. Find each one in the broker's records and its \
                 1099-B",
            );
        } else {
            text.push_str(&format!(
                " The captures cannot rule a recorded route out yet: {}. Re-pull those years \
                 first — the replay applies every row a re-pull adds, and each lot such a row \
                 explains stops being phantom — then find the rest in the broker's records and \
                 its 1099-B",
                gaps.join("; "),
            ));
        }
        warnings.push(("realized_phantom_lots", text));
    }
    if !expired.is_empty() {
        let s = PhantomSum::of(expired.iter().copied());
        let mut text = format!(
            "{} option lot(s) in {} contract(s) carried in from earlier years' captures expired \
             before {year} with no closing, expiration, exercise or assignment row: {}. By \
             contract, largest premium first: {}. Each left by expiry, or by an exercise or \
             assignment at it, in an earlier year, whose return its premium belonged to: no \
             figure of {year} moves, and they are listed in `phantom_lots` (class \
             `expired_before_year`) but left as they were.",
            s.lots,
            s.symbols,
            phantom_books(out, &expired, false).join("; "),
            phantom_symbols(out, &expired),
        );
        let gaps = feed_gap_lines(out, &expired);
        if !gaps.is_empty() {
            text.push_str(&format!(
                " A re-pull would date each one's expiry, exercise or assignment: {}",
                gaps.join("; "),
            ));
        }
        warnings.push(("realized_phantom_lots_expired", text));
    }
    warnings
}

/// One line per book holding any of `lots`: its lot, symbol and quantity
/// counts, the long cost and short proceeds apart, the positions capture
/// it was checked against (`checked`), and its adapter's caveat.
pub(super) fn phantom_books(out: &RealizedYtd, lots: &[&PhantomLot], checked: bool) -> Vec<String> {
    out.history
        .iter()
        .filter_map(|h| {
            let s = PhantomSum::of(lots.iter().copied().filter(|l| l.provider == h.provider));
            if s.lots == 0 {
                return None;
            }
            let mut line = format!(
                "{}: {} lot(s) in {} symbol(s), {} share(s) or contract(s), {}",
                shown(&out.labels, &h.provider),
                s.lots,
                s.symbols,
                fmt_qty(s.quantity),
                basis_phrase(&s),
            );
            if checked {
                line.push_str(&format!(
                    " (positions capture of {})",
                    h.holdings_as_of.as_deref().unwrap_or("?")
                ));
                if let Some(c) = &h.caveat {
                    line.push_str(&format!(" — {c}"));
                }
            }
            Some(line)
        })
        .collect()
}

/// "$X of cost on long lots and $Y of proceeds on short lots", each part
/// only when there are such lots.
pub(super) fn basis_phrase(s: &PhantomSum) -> String {
    let mut parts = Vec::new();
    if !s.long_basis.is_zero() || s.short_basis.is_zero() {
        parts.push(format!("{} of cost on long lots", s.long_basis.money()));
    }
    if !s.short_basis.is_zero() {
        parts.push(format!(
            "{} of proceeds on short lots",
            (-s.short_basis).money()
        ));
    }
    parts.join(" and ")
}

/// The lots grouped by symbol, largest basis first, the first
/// [`PHANTOM_SYMBOLS_NAMED`] named and the rest counted. A symbol held in
/// more than one book names them.
pub(super) fn phantom_symbols(out: &RealizedYtd, lots: &[&PhantomLot]) -> String {
    let groups = phantom_groups(lots.iter().copied());
    let many_books = groups
        .iter()
        .flat_map(|g| &g.books)
        .collect::<BTreeSet<_>>()
        .len()
        > 1;
    let mut named: Vec<String> = groups
        .iter()
        .take(PHANTOM_SYMBOLS_NAMED)
        .map(|g| {
            let (side, kind) = if g.short {
                ("short", "proceeds")
            } else {
                ("long", "cost")
            };
            let mut line = format!(
                "{}: {} {side}, {} of {kind}, {} lot(s) opened {}",
                g.symbol,
                fmt_qty(g.quantity),
                g.basis.abs().money(),
                g.lots,
                g.opened_from,
            );
            if g.opened_to != g.opened_from {
                line.push_str(&format!(" to {}", g.opened_to));
            }
            if many_books {
                let labels: Vec<String> = g.books.iter().map(|b| shown(&out.labels, b)).collect();
                line.push_str(&format!(", in {}", labels.join(" and ")));
            }
            line
        })
        .collect();
    if groups.len() > PHANTOM_SYMBOLS_NAMED {
        named.push(format!(
            "and {} more (`phantom_lots.by_symbol`)",
            groups.len() - PHANTOM_SYMBOLS_NAMED
        ));
    }
    named.join("; ")
}

/// The asking lots' symbols on which the same book also holds an option
/// that expired before the year: an assignment or exercise at that expiry
/// would have moved the shares. Sorted, each once.
pub(super) fn expired_routes(asking: &[&PhantomLot], expired: &[&PhantomLot]) -> Vec<String> {
    let roots: BTreeSet<(&str, String)> = expired
        .iter()
        .map(|l| (l.provider.as_str(), root_of(&l.symbol)))
        .collect();
    asking
        .iter()
        .filter(|l| l.expires.is_none() && roots.contains(&(l.provider.as_str(), l.symbol.clone())))
        .map(|l| l.symbol.clone())
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect()
}

/// Per provider, the years `lots` could have left in whose capture
/// predates a feed, grouped by the feeds missing, with the re-pull that
/// fills them. The captures are the provider's, whichever of its books a
/// lot is in.
pub(super) fn feed_gap_lines(out: &RealizedYtd, lots: &[&PhantomLot]) -> Vec<String> {
    // Provider → the years its lots span that miss a feed.
    let mut years: BTreeMap<&str, BTreeSet<u16>> = BTreeMap::new();
    for l in lots {
        years
            .entry(crate::accounts::split(&l.provider).0)
            .or_default()
            .extend(l.feed_gap_years.iter().copied());
    }
    let mut lines = Vec::new();
    for (provider, years) in years.iter().filter(|(_, y)| !y.is_empty()) {
        // Every book of a provider carries the same gaps; read the first.
        let Some(h) = out
            .history
            .iter()
            .find(|h| crate::accounts::split(&h.provider).0 == *provider)
        else {
            continue;
        };
        // Feeds → the years missing exactly them.
        let mut by_feeds: BTreeMap<&[String], Vec<u16>> = BTreeMap::new();
        for gap in h.feed_gaps.iter().filter(|g| years.contains(&g.year)) {
            by_feeds.entry(&gap.feeds).or_default().push(gap.year);
        }
        for (feeds, years) in by_feeds {
            lines.push(format!(
                "the `{provider}` trades capture(s) of {} predate its {} feed(s), so rows only \
                 those feeds record are not in the replay (`tax pull --year <year> --only \
                 trades --provider {provider} --force` re-pulls a year with every feed)",
                year_runs(&years),
                feeds.join(" and "),
            ));
        }
    }
    lines
}

/// Sorted years as runs: "2019–2021, 2023".
pub(super) fn year_runs(years: &[u16]) -> String {
    let mut runs: Vec<(u16, u16)> = Vec::new();
    for &y in years {
        match runs.last_mut() {
            Some((_, end)) if *end + 1 == y => *end = y,
            _ => runs.push((y, y)),
        }
    }
    runs.iter()
        .map(|&(a, b)| {
            if a == b {
                a.to_string()
            } else {
                format!("{a}–{b}")
            }
        })
        .collect::<Vec<_>>()
        .join(", ")
}

pub(super) fn push_warnings(out: &mut RealizedYtd, skips: &SkipCounts, caveats: &[String]) {
    let SkipCounts {
        non_trade,
        malformed,
        unreadable,
        ref unscoped,
        unknown_state,
        ref leg_estimates,
        ref unidentified,
        undated_wash,
        ref unstated_buys,
    } = *skips;
    // Carried lots gone by the year start, by class.
    let phantom = phantom_warnings(out);
    let mut push = |code: &str, message: String| {
        out.warnings.push(Warning {
            code: code.into(),
            message,
        });
    };
    let wash = &out.wash_sales;
    // A long-held lot's loss washes too: the figure raised is then each
    // disallowed sale's own term.
    let raised = if out
        .pairs
        .iter()
        .any(|p| p.term == Term::Long && !p.wash_disallowed.is_zero())
    {
        "the figure of each disallowed sale's term, short-term or long-term"
    } else {
        "the short-term figure"
    };
    let mut wash_msg = format!(
        "§ 1091 wash sales ARE detected ({} identity): {} of losses disallowed across \
         {} sale(s), of which {} deferred into still-open replacement shares RAISED \
         {raised} (a replacement closed within the year nets out inside \
         the same figure) and {} was a chained cascade (a loss deferred from an \
         earlier wash that washed again). Each sold lot is tested on its own, \
         replacement shares are matched in purchase order and used once, and a \
         deferral rides the specific replacement shares still held after the sale \
         (the earliest first). Matched ACROSS every captured brokerage and account, \
         which each broker's own 1099-B will miss.",
        wash.identity.label(),
        wash.disallowed_total.money(),
        wash.pairs_affected,
        wash.deferred_into_open_basis.money(),
        wash.chained_disallowed.money(),
    );
    if wash.identity == WashIdentity::Exact {
        wash_msg.push_str(&format!(
            " Identity is the same instrument — an equity replaces its ticker, an \
             option only the exact contract — plus a call bought on stock sold at a loss \
             ({SHARES_PER_CONTRACT} shares a contract, Pub 550), DELIBERATELY NARROWER \
             than the IRS could assert. Under the broader reading (any strike or expiry \
             of the same root and type; a call sold at a loss replaced by the stock) {} \
             would be disallowed across {} sale(s), {} of it deferred into open shares. \
             Where substantially identical ends is unsettled; the broader totals are not \
             a ceiling, because a different replacement match changes which later sales \
             chain.",
            wash.broad.disallowed_total.money(),
            wash.broad.pairs_affected,
            wash.broad.deferred_into_open_basis.money(),
        ));
    } else {
        wash_msg.push_str(&format!(
            " The figure uses the BROADER reading (any strike or expiry of the same root \
             and type; a stock and its long calls replace each other at \
             {SHARES_PER_CONTRACT} shares a contract), the stricter reading of a line \
             that is unsettled."
        ));
    }
    if !wash.deferred_into_next_year.is_zero() || !wash.carried_in.is_zero() {
        wash_msg.push_str(&format!(
            " Across the year boundary: {} of this year's disallowed loss moved into shares \
             bought in the first 30 days of the next year (it raises this year's figure and \
             those shares' basis), and {} disallowed in an earlier year raised the basis of \
             shares sold this year, carrying the washed shares' holding period with it \
             (§ 1223(3)).",
            wash.deferred_into_next_year.money(),
            wash.carried_in.money(),
        ));
    }
    if !out.sheltered_rows.is_empty() || !wash.disallowed_by_retirement.is_zero() {
        wash_msg.push_str(&format!(
            " Purchases in a return taxpayer's own captured retirement accounts, an \
             inherited IRA among them, replace a loss too (Rev. Rul. 2008-5): {} of the \
             disallowed loss washed against one and is lost for good, \
             since the account's basis takes none of it, so it RAISED the figure and rides \
             no replacement's basis or holding period.",
            wash.disallowed_by_retirement.money(),
        ));
        if !out.sheltered_rows.is_empty() {
            let kinds: Vec<String> = out
                .sheltered_rows
                .iter()
                .map(|(kind, n)| format!("{kind}: {n}"))
                .collect();
            wash_msg.push_str(&format!(
                " Those accounts' own rows ({}) realize nothing on the return and stay out of \
                 the figure; their holdings are in the positions view.",
                kinds.join(", ")
            ));
        }
    }
    wash_msg.push_str(
        " The spouse's unlinked accounts ALSO count toward § 1091 but cannot be \
         scanned — the hand-entered unlinked_short_term_gains folds in UN-adjusted — \
         and a wash across the year boundary is seen only where the adjacent year's \
         capture exists.",
    );
    if undated_wash.year > 0 {
        wash_msg.push_str(&format!(
            " {} trade event(s) carried unparseable dates and were EXCLUDED \
             from the wash scan — a loss among them goes un-checked, and such an open \
             supplies no replacement capacity.",
            undated_wash.year
        ));
    }
    if undated_wash.adjacent > 0 {
        wash_msg.push_str(&format!(
            " {} trade event(s) in the earlier or next years' captures carried \
             unparseable dates and were left out of the scan: a deferral they would \
             carry into this year, or a replacement they would supply, is not seen.",
            undated_wash.adjacent
        ));
    }
    wash_msg.push_str(" Reconcile against the brokers' 1099-Bs");
    push("realized_wash_sales", wash_msg);
    push(
        "realized_scope",
        format!(
            "realized gains are computed only from the captured trades of: {} — other \
             brokerages are not included; a matched pair is long-term when held more than \
             a year (§ 1222), counting a wash replacement's tacked holding period \
             (§ 1223(3)); {}; within a day trades follow \
             the execution time where the feed has one, else capture order, with a close \
             placed after the same-day opening it closes; a provider that declares no \
             open/close effect has it inferred from the running position; {}",
            out.providers
                .iter()
                .map(|b| shown(&out.labels, b))
                .collect::<Vec<_>>()
                .join(", "),
            history_scope(&out.history, &out.labels),
            if out.section_1256.instruments.is_empty() {
                "no § 1256 contract (broad-based index option such as SPX/XSP/NDX/RUT/VIX, \
                 futures contract, or futures option) appears in these captures"
            } else {
                "§ 1256 contracts DO appear in these captures (see realized_section_1256)"
            }
        ),
    );
    if !out.section_1256.instruments.is_empty() {
        push(
            "realized_section_1256",
            section_1256_statement(&out.section_1256, &out.labels),
        );
    }
    if out.unmatched_closes > 0 {
        push(
            "realized_unmatched_closes",
            format!(
                "{} closing trade(s) had no matched opening in the captures read (the \
                 position predates them) — their P/L is NOT computable and {} of closing \
                 cash flow is EXCLUDED from the figure",
                out.unmatched_closes,
                out.unmatched_cash.money()
            ),
        );
    }
    // Which capture would supply those lots, per provider: the latest year
    // the history could not read. Named only where a close went unmatched —
    // a provider whose first year this is has nothing to find.
    let missing: Vec<String> = out
        .history
        .iter()
        .filter(|h| h.unmatched_closes > 0)
        .filter_map(|h| {
            let gap = h.gap?;
            let provider = crate::accounts::split(&h.provider).0;
            Some(format!(
                "{}: {} unmatched close(s); trades/{}/{}.json is {} — run `tax pull --year {} \
                 --only trades --provider {} --force` (no scenario needed for that year; or \
                 repair the file) and their lots, basis and holding period come from it",
                shown(&out.labels, &h.provider),
                h.unmatched_closes,
                gap.year,
                provider,
                if gap.unreadable {
                    "unreadable"
                } else {
                    "missing"
                },
                gap.year,
                provider,
            ))
        })
        .collect();
    if !missing.is_empty() {
        push(
            "realized_missing_history",
            format!(
                "the lot history stops at a missing prior-year capture, so closes of lots \
                 opened before it stay unmatched: {}",
                missing.join("; ")
            ),
        );
    }
    for (code, message) in phantom {
        push(code, message);
    }
    let unverified: Vec<String> = out
        .history
        .iter()
        .filter_map(|h| {
            let u = h.unverified.as_ref()?;
            let reasons: Vec<String> = u.reasons.iter().map(ToString::to_string).collect();
            Some(format!(
                "{}: {} carried symbol(s) — {}",
                shown(&out.labels, &h.provider),
                u.symbols,
                reasons.join("; ")
            ))
        })
        .collect();
    if !unverified.is_empty() {
        push(
            "realized_carried_lots_unverified",
            format!(
                "lots carried in from earlier years' captures could not be checked against \
                 holdings, so they are used as they are: {}. Shares that left the account \
                 by a route the order feed does not record (an option exercise or \
                 assignment, a transfer out) would still read as open and match this \
                 year's sales; a positions capture (`tax pull`) lets the next run check them",
                unverified.join("; ")
            ),
        );
    }
    // The year-end self-check, per provider. Generic wording: the
    // instruments are the data's.
    let unflat: Vec<String> = out
        .history
        .iter()
        .filter(|h| h.flat_with_open_lots > 0)
        .map(|h| {
            format!(
                "{}: {}",
                shown(&out.labels, &h.provider),
                h.flat_with_open_lots
            )
        })
        .collect();
    if !unflat.is_empty() {
        push(
            "realized_flat_open_lots",
            format!(
                "instrument(s) whose trades this year net to zero, with no lot carried in \
                 from an earlier year, still hold open lots at the year end ({}). A flat \
                 position holds no lot, so a close was paired with the wrong opening — most \
                 likely a same-day order the date-only feed leaves ambiguous — or the \
                 position predates the captures; the basis split between their sales, and \
                 any wash sale among them, may be wrong. Reconcile those positions against \
                 the broker's 1099-B",
                unflat.join("; ")
            ),
        );
    }
    // A torn next-year capture hides a December loss's January replacement:
    // named, like a torn earlier one, never silently read as "no buys".
    let torn_next: Vec<String> = out
        .history
        .iter()
        .filter(|h| h.next_year == Some(NextYear::Unreadable))
        .map(|h| match h.year {
            Some(y) => format!(
                "trades/{}/{}.json",
                u32::from(y) + 1,
                crate::accounts::split(&h.provider).0
            ),
            None => shown(&out.labels, &h.provider),
        })
        .collect();
    if !torn_next.is_empty() {
        push(
            "realized_next_year_unreadable",
            format!(
                "the next year's trades capture is unreadable ({}) — a loss sold in the \
                 last 30 days of the year and replaced in January is not seen as a wash \
                 (IRC § 1091(a)), so the figure may carry a loss that is disallowed; \
                 re-run `tax pull` for the next year or repair the file",
                torn_next.join(", ")
            ),
        );
    }
    if out.sign_violations > 0 {
        push(
            "realized_sign_violations",
            format!(
                "{} trade row(s) failed the sign-convention check (quantity and net_amount \
                 must have opposite signs; quantity must be non-zero) and were EXCLUDED \
                 rather than mis-signed — inspect the capture file",
                out.sign_violations
            ),
        );
    }
    if out.skipped_invalid > 0 {
        push(
            "realized_invalid_rows",
            format!(
                "{} trade row(s) with a non-VALID status were skipped",
                out.skipped_invalid
            ),
        );
    }
    if non_trade > 0 {
        push(
            "realized_non_trade_rows",
            format!(
                "{non_trade} non-TRADE transaction(s) (dividends/interest/transfers) are not \
                 part of realized P/L — dividend and interest income enter the scenario \
                 through their own figures"
            ),
        );
    }
    if malformed > 0 {
        push(
            "realized_malformed_rows",
            format!(
                "{malformed} TRADE row(s) were missing a field the pairing needs (symbol, \
                 quantity, net_amount, or a recognized position_effect) and were skipped"
            ),
        );
    }
    if unreadable > 0 {
        push(
            "realized_unreadable_capture",
            format!(
                "{unreadable} captured source payload(s) are stored under a schema this \
                 engine cannot read — their trades are entirely ABSENT from the realized \
                 figure (a newer capture shape, or a provider this build has no lift for); \
                 upgrade `tax` or inspect the capture file"
            ),
        );
    }
    if !unscoped.is_empty() {
        let feeds = unscoped
            .iter()
            .map(|(provider, label, schema)| {
                format!(
                    "{label}'s {schema} (`tax pull --year <year> --only trades --provider \
                     {provider} --force`)"
                )
            })
            .collect::<Vec<_>>()
            .join("; ");
        push(
            "realized_unscoped_capture",
            format!(
                "a capture names no tax year, so feeds that list every year's lots cannot be \
                 scoped to one and their trades are ABSENT from the realized figure: {feeds}. \
                 Re-pulling writes the year"
            ),
        );
    }
    if unknown_state > 0 {
        push(
            "realized_unknown_state",
            format!(
                "{unknown_state} order row(s) carried NO state — unknown is not \
                 \"not filled\" (the provider contract), so they were skipped and are \
                 named here rather than silently dropped; inspect the capture file"
            ),
        );
    }
    if !unidentified.is_empty() {
        push(
            "realized_unidentified_rows",
            format!(
                "executed trade rows carried no symbol, so the pairing cannot tell which \
                 position they trade and left them out of the realized figure: {}. Their \
                 cash is in neither figure of the cash check; a sale among them leaves its \
                 lot open, and a purchase leaves a later sale unmatched. A current provider \
                 CLI resolves each order's instrument: re-run `tax pull --only trades \
                 --refresh-trades`. A row that still carries none names its \
                 `instrument_id` in the capture, to look up in the broker's records",
                unidentified.join("; "),
            ),
        );
    }
    if !out.unresolved_options.is_zero() || out.unresolved_option_lots > 0 {
        push(
            "realized_unresolved_options",
            format!(
                "{} option position(s) with {} of net premium cash CANNOT be resolved and \
                 are EXCLUDED from short_term: option lots past expiration with no closing \
                 order and no expiration, exercise or assignment event visible — without \
                 one, a worthless expiry \
                 (full-premium gain on a short, full-premium loss on a long) cannot be \
                 told apart from an assignment or exercise, which changes the P/L. The \
                 figure shown is the would-be P/L under the worthless-expiry reading; \
                 reconcile against the broker's own records{}",
                out.unresolved_option_lots,
                out.unresolved_options.money(),
                if caveats.is_empty() {
                    String::new()
                } else {
                    format!(" ({})", caveats.join("; "))
                }
            ),
        );
    }
    if !leg_estimates.is_empty() {
        push(
            "realized_option_legs_estimated",
            format!(
                "multi-leg option orders (spreads or rolls) whose legs could not be priced \
                 by their own fills had their net premium apportioned between the legs by \
                 the provider adapter's rule: {}. Each leg still opens or closes its own \
                 contract, and over the legs' lives the orders realize exactly their \
                 premium; the split between the legs, and so the year and the wash test \
                 each lands in, is ESTIMATED",
                leg_estimates.join("; "),
            ),
        );
    }
    let firing: Vec<(String, CashCheck)> = out
        .history
        .iter()
        .filter_map(|h| {
            Some((
                shown(&out.labels, &h.provider),
                h.cash_check.filter(CashCheck::fires)?,
            ))
        })
        .collect();
    if !firing.is_empty() {
        let off: Vec<String> = firing
            .iter()
            .map(|(provider, check)| cash_check_line(provider, check))
            .collect();
        // Every firing account flat at both ends keeps the flat account's
        // wording; any other states the general identity.
        let identity = if firing.iter().all(|(_, c)| c.flat) {
            format!(
                "an account that held no lot entering the year and holds none now has \
                 realized exactly the cash its trades moved, but the realized P/L (before \
                 § 1091 adjustments) differs from the net trading cash by more than {}",
                CashCheck::TOLERANCE.money(),
            )
        } else {
            format!(
                "an account's realized P/L (before § 1091 adjustments) equals its net \
                 trading cash, less the basis of the lots it carried into the year and \
                 closed, plus the cash in the lots it opened and still holds and the lot \
                 cash transfers moved in, net of what they moved out, but the \
                 realized P/L differs from that expected figure by more than {}",
                CashCheck::TOLERANCE.money(),
            )
        };
        push(
            "realized_cash_check",
            format!(
                "{identity} — {}. The difference is cash the pairing did not realize: \
                 unresolved option positions, closes with no lot, rows excluded by a \
                 check, or trades the capture does not hold. Rows the reader could not \
                 lift are in neither figure. Reconcile against the broker's records and \
                 its 1099-B",
                off.join("; "),
            ),
        );
    }
    transfer::push_warnings(out);
    push_account_warnings(out, unstated_buys);
    push_same_purchase_warning(out);
}

/// The year's loss sales whose own purchase, listed by the provider as
/// another lot, was held inside their window (`wash::Purchase`): not
/// their replacement. A separate purchase of that symbol on that day in
/// that account would be, and the provider's lots cannot tell the two
/// apart.
fn push_same_purchase_warning(out: &mut RealizedYtd) {
    /// The sales the message lists; `wash_sales.same_purchase` has them all.
    const LISTED: usize = 10;
    let same = &out.wash_sales.same_purchase;
    if same.is_empty() {
        return;
    }
    let mut books: Vec<String> = same.iter().map(|s| shown(&out.labels, &s.book)).collect();
    books.sort();
    books.dedup();
    let mut listed = same
        .iter()
        .take(LISTED)
        .map(|s| {
            format!(
                "{} sold {} from the lot bought {} ({})",
                s.symbol,
                s.sold,
                s.acquired,
                shown(&out.labels, &s.book)
            )
        })
        .collect::<Vec<_>>()
        .join("; ");
    if same.len() > LISTED {
        listed.push_str(&format!(
            "; and {} more in `realized.wash_sales.same_purchase`",
            same.len() - LISTED
        ));
    }
    out.warnings.push(Warning {
        code: "realized_same_purchase_lots".into(),
        message: format!(
            "{} loss sale(s) met a lot bought the same day in the same account still held \
             within 30 days: {listed}. {} lists one purchase as several lots, so the wash pass \
             reads that lot as the rest of the sold lot's own purchase, not its replacement. \
             If it was a separate purchase, the loss is washed: check these sales on {}'s \
             1099-B",
            same.len(),
            books.join(", "),
            books.join(" or "),
        ),
    });
}

/// The rows left out because of their account: the purchases kept off the
/// taxable books that the wash pass did not apply (`unstated_buys`), the
/// unstamped rows, and the rows registered to someone other than the
/// people on the return. A return taxpayer's own retirement account's purchases are
/// applied, and the wash warning names those accounts' rows.
pub(super) fn push_account_warnings(
    out: &mut RealizedYtd,
    unstated_buys: &BTreeMap<Unapplied, Vec<String>>,
) {
    let kinds = |rows: &BTreeMap<String, usize>| {
        rows.iter()
            .map(|(kind, n)| format!("{kind}: {n}"))
            .collect::<Vec<_>>()
            .join(", ")
    };
    let other = kinds(&out.other_registration_rows);
    let unstamped = kinds(&out.unstamped_rows);
    if !unstated_buys.is_empty() {
        let mut message = "purchases the wash pass does not apply sit within 30 days of a loss \
                           sale this year, so the figure keeps those losses."
            .to_string();
        for (why, lines) in unstated_buys {
            let buys = lines.join("; ");
            message.push_str(&match why {
                Unapplied::Unstamped => format!(
                    " In accounts whose tax status the feed does not state: {buys}. Such a \
                     purchase washes the loss if the account is a return taxpayer's own \
                     retirement account (lost for good, Rev. Rul. 2008-5) or one of the \
                     taxpayers' taxable ones, and the feed does not say which. Update the provider CLI so \
                     each row carries `registration` and `is_retirement`, then re-run `tax pull`."
                ),
                Unapplied::NotHousehold => format!(
                    " In retirement accounts that are someone else's (a minor's or custodial \
                     IRA, or one a trust or an estate inherited): {buys}. Such a purchase is its \
                     owner's acquisition, not a return taxpayer's: § 1091 reaches a spouse's \
                     purchase (Pub 550) but is not extended to a child's, so the loss stands."
                ),
                Unapplied::Unplaced => format!(
                    " In retirement accounts whose registration the engine does not place: \
                     {buys}. If the account is a return taxpayer's own, the purchase washes the \
                     loss for good (Rev. Rul. 2008-5); the engine's map of the provider's \
                     registrations (`crates/tax-core/src/stamps.rs`) needs the registration \
                     before the pass can apply it."
                ),
            });
        }
        // Like every warning, no closing full stop.
        message.pop();
        out.warnings.push(Warning {
            code: "realized_sheltered_accounts".into(),
            message,
        });
    }
    if !unstamped.is_empty() {
        out.warnings.push(Warning {
            code: "realized_unstamped_accounts".into(),
            message: format!(
                "rows whose account-tax stamp is incomplete are left out of realized gains \
                 ({unstamped}): the provider CLI does not say whether the account is a \
                 retirement account or whose it is, so their sales could be this return's or \
                 none of it, and the wash pass does not apply their purchases. Update the \
                 provider CLI so each row carries `registration` and `is_retirement`, then \
                 re-run `tax pull`"
            ),
        });
    }
    let education = kinds(&out.education_rows);
    if !education.is_empty() {
        out.warnings.push(Warning {
            code: "realized_education_accounts".into(),
            message: format!(
                "rows from 529 education accounts are left out of realized gains and the wash \
                 pass ({education}): a qualified tuition program's trades realize nothing on \
                 the owner's return (§ 529(c)(1)), and its purchases are no acquisition of the \
                 underlying fund by the owner, who holds an interest in the state's trust, so \
                 they replace no taxable loss (§ 1091; tax-cli's call, docs/estimation.md \
                 \"529 plans\"). A withdrawal is a Form 1099-Q event"
            ),
        });
    }
    if !other.is_empty() {
        out.warnings.push(Warning {
            code: "realized_other_registration_accounts".into(),
            message: format!(
                "rows from accounts not registered to the people on the return are left out of realized \
                 gains ({other}): whose return they land on is a decision, not a reading"
            ),
        });
    }
}

/// One provider's clause of the cash-check warning. A flat account names
/// realized against net trading cash; any other names each term of the
/// expected figure and the cash the book could not resolve.
pub(super) fn cash_check_line(provider: &str, check: &CashCheck) -> String {
    if check.flat {
        return format!(
            "{provider}: realized {} against net trading cash {}, a difference of {}, with {} \
             unresolved option position(s) and {} unmatched close(s)",
            check.realized.money(),
            check.net_cash.money(),
            check.difference().money(),
            check.unresolved_lots,
            check.unmatched_closes,
        );
    }
    // A transfer's lot cash is a term of the expected figure only when one
    // moved, so an account with none keeps the shorter line.
    let transferred = if check.transferred.is_zero() {
        String::new()
    } else {
        format!(
            ", plus the lot cash transfers moved in, net of what they moved out, {}",
            check.transferred.money()
        )
    };
    format!(
        "{provider}: realized {} against an expected {} (net trading cash {}, less the basis \
         of carried-in lots the year closed {}, plus the cash in lots the year opened and \
         still holds {}{transferred}), a difference of {}, with {} unresolved option \
         position(s) holding {} and {} unmatched close(s) carrying {}",
        check.realized.money(),
        check.expected().money(),
        check.net_cash.money(),
        (-check.carried).money(),
        (-check.held).money(),
        check.difference().money(),
        check.unresolved_lots,
        check.unresolved_cash.money(),
        check.unmatched_closes,
        check.unmatched_cash.money(),
    )
}
