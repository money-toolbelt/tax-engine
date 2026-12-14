//! Form 4797 Part I in miniature: the year's § 1231 results netted — the
//! structured rental sale's gain or loss and the scenario's
//! `section_1231_other` — then the § 1231(c) five-year lookback, and where
//! the net lands (long-term capital, or ordinary). Pure: the engine calls
//! [`net`] once, right after the sale is placed in its zone, and folds the
//! result into gross income, the § 1411 base and the tax worksheet.

use std::collections::BTreeMap;

use super::amount::Amount;
use super::engine::{SaleOutcome, Warnings};
use super::scenario::{section_1231_loss_key, HouseholdFigures};

/// One prior loss year's part in the § 1231(c) lookback.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LookbackYear {
    pub year: u16,
    /// The nonrecaptured loss the scenario carried for that year.
    pub available: Amount,
    /// How much of it this year's net § 1231 gain recaptured as ordinary.
    pub recaptured: Amount,
}

/// Form 4797 Part I in miniature: the year's § 1231 results netted, the
/// § 1231(c) five-year lookback, and where the net lands. All zero when the
/// year has no § 1231 activity.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Section1231 {
    /// The structured sale's § 1231 gain.
    pub sale_gain: Amount,
    /// The structured sale's recognized § 1231 loss (a positive magnitude;
    /// a § 267 disallowed loss is not here).
    pub sale_loss: Amount,
    /// The scenario's `section_1231_other`, signed.
    pub other: Amount,
    /// `sale_gain − sale_loss + other` — Form 4797 line 7.
    pub net: Amount,
    /// The prior loss years inside the five-year window, oldest first, with
    /// what this year recaptured from each — Form 4797 line 8 is their
    /// `available` sum.
    pub lookback: Vec<LookbackYear>,
    /// The part of a net gain recharacterized as ORDINARY by § 1231(c)
    /// (Form 4797 line 12): `min(net, the lookback)`.
    pub recaptured: Amount,
    /// A net gain after the recapture — long-term capital on Schedule D
    /// (Form 4797 line 9). Folded into `long_term_gains`.
    pub long_term: Amount,
    /// The ordinary result, signed: `+recaptured` on a net gain, `net` (below
    /// zero) on a net loss. Carried by gross income and the § 1411 base.
    pub ordinary: Amount,
    /// Unrecaptured § 1250 gain after the netting and the lookback: the
    /// sale's slice, capped by the net gain, less the recapture (which comes
    /// out of the 25% gain first — Notice 97-59; the Unrecaptured Section 1250
    /// Gain Worksheet lines 12–14). What the tax worksheet sees.
    pub unrecaptured_1250: Amount,
    /// The lookback ledger the NEXT year opens with, as `(loss year,
    /// amount)`: every in-window entry's unrecaptured remainder that is
    /// still inside next year's window, plus this year's own net loss.
    pub losses_to_next_year: Vec<(u16, Amount)>,
}

impl Section1231 {
    /// Form 4797 line 8: the nonrecaptured losses inside the window.
    pub fn lookback_total(&self) -> Amount {
        self.lookback.iter().map(|l| l.available).sum()
    }

    /// [`Self::losses_to_next_year`] in the scenario's own shape — the
    /// `section_1231_losses` block the next year opens with.
    pub fn next_year_ledger(&self) -> BTreeMap<String, Amount> {
        self.losses_to_next_year
            .iter()
            .map(|(year, amount)| (section_1231_loss_key(*year), *amount))
            .collect()
    }
}

/// How many preceding years the § 1231(c) lookback reaches.
const SECTION_1231_LOOKBACK_YEARS: u16 = 5;

/// Net the sale's § 1231 result with the year's other § 1231
/// items (`section_1231_other`), then apply § 1231(c) — a net GAIN is ordinary
/// up to the nonrecaptured net § 1231 losses of the five preceding years
/// (`section_1231_losses`, recaptured oldest first), and long-term capital
/// beyond that; a net LOSS is ordinary in full and opens its own lookback
/// entry for the next five years. The long-term part folds into
/// `long_term_gains`; the ordinary part is returned for `compute_as`.
pub(super) fn net(
    tax_year: u16,
    figures: HouseholdFigures,
    sale: Option<&SaleOutcome>,
    warn: &mut Warnings,
) -> (HouseholdFigures, Section1231) {
    let sale_gain = sale.map_or(Amount::ZERO, |s| s.gain);
    let sale_loss = sale.map_or(Amount::ZERO, |s| s.loss_1231);
    let sale_1250 = sale.map_or(Amount::ZERO, |s| s.unrecaptured_1250);
    let other = figures.section_1231_other;
    let net = sale_gain - sale_loss + other;

    // The window is the five PRECEDING years; an entry outside it is named
    // and ignored (aged out, or not a prior year at all).
    let window_start = tax_year.saturating_sub(SECTION_1231_LOOKBACK_YEARS);
    let mut remaining_gain = net.clamp_low();
    let mut lookback = Vec::new();
    let mut aged_out = Vec::new();
    let mut not_prior = Vec::new();
    for (year, available) in figures.section_1231_loss_years() {
        let named = || format!("{} ({})", section_1231_loss_key(year), available.money());
        if year >= tax_year {
            not_prior.push(named());
        } else if year < window_start {
            aged_out.push(named());
        } else {
            let recaptured = remaining_gain.min(available);
            remaining_gain = remaining_gain - recaptured;
            lookback.push(LookbackYear {
                year,
                available,
                recaptured,
            });
        }
    }
    if !aged_out.is_empty() {
        warn.push(
            "section_1231_lookback_aged_out",
            format!(
                "section_1231_losses carries {} — older than the five years § 1231(c) looks \
                 back from {tax_year}, so it no longer recaptures anything; drop it",
                aged_out.join(", ")
            ),
        );
    }
    if !not_prior.is_empty() {
        warn.push(
            "section_1231_lookback_not_prior",
            format!(
                "section_1231_losses carries {} — not a year before {tax_year}, so it is not \
                 in the lookback and is ignored (this year's own net § 1231 loss is computed, \
                 not entered)",
                not_prior.join(", ")
            ),
        );
    }

    let recaptured: Amount = lookback.iter().map(|l| l.recaptured).sum();
    let long_term = net.clamp_low() - recaptured;
    let ordinary = if net.is_negative() { net } else { recaptured };
    let unrecaptured_1250 = (sale_1250.min(net.clamp_low()) - recaptured).clamp_low();

    // Next year's window starts one year later; this year's net loss joins it.
    let next_window_start = window_start + 1;
    let mut losses_to_next_year: Vec<(u16, Amount)> = lookback
        .iter()
        .filter(|l| l.year >= next_window_start)
        .map(|l| (l.year, l.available - l.recaptured))
        .filter(|(_, left)| left.is_positive())
        .collect();
    if net.is_negative() {
        losses_to_next_year.push((tax_year, net.abs()));
    }

    if !other.is_zero() {
        warn.push(
            "section_1231_netted",
            format!(
                "Form 4797 nets the year's § 1231 results: {} from the rental sale ({} gain − \
                 {} loss) and {} of other § 1231 items (`section_1231_other`) come to a net {}",
                (sale_gain - sale_loss).money(),
                sale_gain.money(),
                sale_loss.money(),
                other.money(),
                if net.is_negative() {
                    format!(
                        "loss of {} — ORDINARY in full, every item included (a sale gain \
                         nets away rather than being taxed as capital)",
                        net.abs().money()
                    )
                } else {
                    format!(
                        "gain of {} — long-term capital after the § 1231(c) lookback (a sale \
                         loss nets away against the gain rather than being deducted as \
                         ordinary)",
                        net.money()
                    )
                }
            ),
        );
    }
    if recaptured.is_positive() {
        warn.push(
            "section_1231_lookback_recaptured",
            format!(
                "§ 1231(c): {} of this year's {} net § 1231 gain is ORDINARY — it recaptures \
                 the nonrecaptured net § 1231 losses of the five preceding years ({}, oldest \
                 first; Form 4797 lines 8 and 12). {} stays long-term capital{}",
                recaptured.money(),
                net.money(),
                lookback
                    .iter()
                    .filter(|l| l.recaptured.is_positive())
                    .map(|l| format!(
                        "{} {} of {}",
                        section_1231_loss_key(l.year),
                        l.recaptured.money(),
                        l.available.money()
                    ))
                    .collect::<Vec<_>>()
                    .join(", "),
                long_term.money(),
                if sale_1250.is_positive() {
                    format!(
                        "; the recapture comes out of the unrecaptured § 1250 gain first \
                         (Notice 97-59), leaving {} of it",
                        unrecaptured_1250.money()
                    )
                } else {
                    String::new()
                }
            ),
        );
    }
    if net.is_negative() {
        warn.push(
            "section_1231_loss_opens_lookback",
            format!(
                "this year's net § 1231 loss of {} is ordinary now, and it opens a five-year \
                 § 1231(c) lookback: a net § 1231 gain in {}–{} is ORDINARY up to it (not \
                 long-term capital). `tax rollover` carries it as `section_1231_losses.{}`",
                net.abs().money(),
                tax_year + 1,
                tax_year + SECTION_1231_LOOKBACK_YEARS,
                section_1231_loss_key(tax_year)
            ),
        );
    }

    let mut adjusted = figures;
    adjusted.long_term_gains += long_term;
    (
        adjusted,
        Section1231 {
            sale_gain,
            sale_loss,
            other,
            net,
            lookback,
            recaptured,
            long_term,
            ordinary,
            unrecaptured_1250,
            losses_to_next_year,
        },
    )
}
