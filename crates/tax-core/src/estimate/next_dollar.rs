//! The **next-dollar** analysis: what another dollar of each investment-income
//! character actually costs, at the household's current figures.
//!
//! This is the number an asset-location decision runs on. The same dollar of
//! yield is taxed completely differently by CHARACTER — taxable interest and
//! non-qualified fund distributions land at the ordinary marginal rate plus
//! NIIT; long-term gains and qualified dividends at the preferential stacking
//! rate plus NIIT; municipal-bond interest at zero federally — so a fund's
//! pre-tax yield says nothing until it is multiplied through these rates.
//!
//! **Method: finite difference through the whole engine.** Each character's
//! rate is `(liability with an extra $1,000 of that income − the base
//! liability) ÷ $1,000`, both sides computed by [`compute_as`] over the same
//! figures. Nothing here re-derives bracket arithmetic: NIIT (including
//! whether the extra dollar crosses the MAGI threshold), credit phaseouts,
//! AMT, and capital-loss netting all participate exactly as they do in the
//! real estimate. The cost of that honesty: a threshold sitting INSIDE the
//! $1,000 probe is averaged across it rather than reported as a cliff.
//!
//! The probe is $1,000 (not $1) so the rate survives cent rounding: at $1 the
//! engine's half-away-from-zero cent rounding would quantize every rate to
//! whole percents.

use super::amount::{Amount, Rate};
use super::engine::compute_as;
use super::params::Params;
use super::scenario::HouseholdFigures;
use super::FilingStatus;

/// The probe size, $1,000 in cents — see the module doc for why not $1.
#[cfg_attr(
    not(test),
    expect(
        dead_code,
        reason = "read by `analyze`, whose caller ports with realized gains"
    )
)]
const PROBE: Amount = Amount::from_cents(100_000);

/// One character's next-dollar rate.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NextDollar {
    /// Machine id (`taxable_interest`, `short_term_gain`, `long_term_gain`,
    /// `qualified_dividend`, `tax_exempt`).
    pub character: &'static str,
    /// Engine-owned prose — surfaces render it verbatim.
    pub label: &'static str,
    /// An engine-owned caveat, when the character carries one — possibly
    /// figure-bearing (the long-term crossover names the remaining loss).
    pub note: Option<String>,
    /// The additional federal tax on the probe.
    pub tax_on_probe: Amount,
    /// `tax_on_probe ÷ probe` — the effective rate on the next dollar of this
    /// character. May be negative in exotic cliff interactions; that is the
    /// engine's honest answer, not an error.
    pub rate: Rate,
}

/// The analysis: every character probed over the same base.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NextDollarAnalysis {
    pub probe: Amount,
    /// Engine-owned method prose for surfaces to quote.
    pub method: &'static str,
    pub rates: Vec<NextDollar>,
}

/// Probe every character. Self-contained: the base liability is computed here
/// from the same `figures`/`status`/`as_of`, so a drifted caller can never
/// difference two different worlds.
///
/// Visibility is the seam contract made compiler-held: production callers go
/// through `estimate::next_dollar_for` (the `analyses` bundle), so
/// only the estimate stack (which includes the engine goldens) can reach
/// this directly.
#[cfg_attr(
    not(test),
    expect(
        dead_code,
        reason = "the analyses bundle calls it; it ports with realized gains"
    )
)]
pub(in crate::estimate) fn analyze(
    params: &Params,
    figures: &HouseholdFigures,
    status: FilingStatus,
    as_of: &str,
) -> NextDollarAnalysis {
    let probe = PROBE;
    let base_estimate = compute_as(params, figures, status, as_of);
    let base = base_estimate.total_liability;

    // The crossover nuance the rate alone hides: while an open long-term
    // loss is shielding short-term gains, each long-term dollar merely
    // consumes the shield and un-shields a short-term dollar — so it prices
    // at the ORDINARY rate until the loss is exhausted, and only past that
    // does the preferential stack apply.
    // Named with the exact remaining figure, so the surface answers the
    // question instead of raising it.
    let lt_crossover = (base_estimate.capital.long_term_net.is_negative()
        && base_estimate.capital.short_term_net.is_positive())
    .then(|| {
        format!(
            "prices at the ordinary rate until {} of open long-term loss is consumed — \
             each long-term dollar un-shields a short-term dollar in the Schedule D \
             netting; past that, the preferential stack applies. The flip side: a \
             long-term LOSS realized now offsets ordinary-rate income",
            base_estimate.capital.long_term_net.abs().money()
        )
    });

    let rate_of = |mutate: &dyn Fn(&mut HouseholdFigures)| {
        let mut probed = figures.clone();
        mutate(&mut probed);
        let liability = compute_as(params, &probed, status, as_of).total_liability;
        let tax = liability - base;
        // The probe is a positive constant, so the ratio always exists.
        let rate = Rate::ratio(tax, probe).expect("probe is positive");
        (tax, rate)
    };

    let mut rates = Vec::new();
    let mut push = |character: &'static str,
                    label: &'static str,
                    note: Option<String>,
                    (tax_on_probe, rate): (Amount, Rate)| {
        rates.push(NextDollar {
            character,
            label,
            note,
            tax_on_probe,
            rate,
        });
    };

    push(
        "taxable_interest",
        "taxable interest & non-qualified distributions (money-market, taxable-bond funds)",
        None,
        rate_of(&|f| f.interest += probe),
    );
    push(
        "short_term_gain",
        "short-term capital gain",
        Some(
            "nets against this year's short-term results and carryovers before it is taxed".into(),
        ),
        rate_of(&|f| f.short_term_gains += probe),
    );
    push(
        "long_term_gain",
        "long-term capital gain",
        lt_crossover,
        rate_of(&|f| f.long_term_gains += probe),
    );
    push(
        "qualified_dividend",
        "qualified dividends",
        None,
        // Box 1b is a subset of box 1a: a qualified dollar raises both.
        rate_of(&|f| {
            f.ordinary_dividends += probe;
            f.qualified_dividends += probe;
        }),
    );
    // Municipal-bond interest is excluded from gross income (§ 103) and from
    // the NIIT base, so its federal rate is zero BY CONSTRUCTION — stated as
    // a row (with its limits named) rather than probed, since the scenario
    // carries no tax-exempt field for a probe to raise.
    push(
        "tax_exempt",
        "federally tax-exempt interest (municipal-bond funds)",
        Some(
            "outside gross income (§ 103) and the NIIT base. A fund's private activity bond \
             share is an AMT preference (§ 57(a)(5)), so where the AMT applies that share \
             is taxed at the AMT rate; a state's tax on it is not in this federal rate"
                .into(),
        ),
        (Amount::ZERO, Rate::from_millionths(0)),
    );

    NextDollarAnalysis {
        probe,
        method: "each probed rate is the additional federal tax on an extra $1,000 of that \
                 income character, divided by the $1,000 — computed through the full engine \
                 (NIIT, credit phaseouts, AMT, and capital-loss netting included), so a \
                 threshold crossed inside the probe is averaged across it; the tax-exempt \
                 row is zero by construction (§ 103), not probed",
        rates,
    }
}

// Golden coverage lives in engine/tests.rs beside the estimate goldens — the
// probes run the whole engine, which the unit scope here cannot see.
