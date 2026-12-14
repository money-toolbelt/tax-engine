//! The Massachusetts part-year layer (Form 1-NR/PY), v0.
//!
//! MA taxes a part-year resident on income **received during the residency
//! period**: wages, interest/dividends, rental income and long-term capital
//! gains at the flat 5% rate; **short-term** capital gains at 8.5%; with the
//! personal + dependent exemptions prorated by days of residency, and the 4%
//! "Fair Share" surtax on taxable income over the (inflation-indexed)
//! threshold. When the other state of a part-year has no income tax, MA *is*
//! the whole state story.
//!
//! House rule: all arithmetic and all judgement live here (not in commands/) so
//! they're testable offline. The module returns its warnings alongside the
//! numbers; v0's simplifications are surfaced, never silently absorbed:
//!
//! - **MA-source income while a nonresident** (e.g. MA wages after the move) is
//!   not modeled — the inputs are the residency-period amounts only.
//! - **A Schedule E loss is excluded, not deducted**: MA generally disallows a
//!   rental loss against other income (no § 469 special allowance), so a
//!   negative `schedule_e_net` contributes zero and warns.
//! - **A net capital loss is applied the way MA Schedules B and D apply it**
//!   ([`net_capital`], M.G.L. c. 62 § 2(c)(2), (4)): a short-term loss
//!   against interest and dividends, then against long-term gains; a
//!   long-term loss against short-term gains, then against interest and
//!   dividends; at most $2,000 against interest and dividends in all; the
//!   rest carried forward, short- and long-term apart, with no time limit.
//! - **Schedule Y deductions** (rent, student-loan interest, commuter), **No Tax
//!   Status / Limited Income Credit**, MA-vs-federal **basis differences**, and
//!   MA credits are not modeled.
//! - The exemptions are applied against the 5% class only (Form 1 ordering
//!   nuances between Part A/B are out of scope).
//!
//! **The residency-period figures come from the dated captures.** The second
//! half of this module ([`Window`] and the window sums) is the pure core of
//! the `tax pull` MA fill (`commands::ma_fill`). It slices the household's
//! dated rows to the residency window: paychecks by pay date, interest and
//! dividends by posting date, realized gains by closing date, the rental
//! ledgers by transaction date. A part-year resident is taxed on the income
//! **received during the residency period** (MA Form 1-NR/PY instructions,
//! "Part-year residents"; 830 CMR 62.5A.1), so a row counts in full when it
//! is dated inside the window and not at all when it is dated outside it.
//! A day-prorated share of the year's totals is the wrong measure: a
//! February bonus counts in full for a resident who left in March. Only the
//! figures that carry no date of their own (depreciation, the hand-entered
//! worksheet lines) are prorated by days, and the fill names each one.
//!
//! **Exempt distribution shares.** The window's fund distributions lose the
//! part MA does not tax ([`income_in_window`]): a catalog fund's
//! U.S.-obligation share (M.G.L. c. 62 § 2(a)(2)(A); MA has no asset test)
//! and its Massachusetts muni share (§ 2(a)(2)(I)), read from the box 1a and
//! box 12 rows of a feed that names the boxes, and from the fund's whole
//! distribution otherwise; and, from a feed that names the boxes, the part
//! of its box 2a rows its notice attributes to gain on Massachusetts
//! obligations (§ 2(a)(2)(J)). Other states' muni interest stays in
//! (§ 2(a)(1)(A)), so federally tax-exempt interest counts.
//! [`distribution_rate`] is MA's rate on a distribution dollar for the
//! after-tax keep-rates.
//!
//! **Long-term distributions.** A fund's box 2a distribution is Part C
//! income (§ 2(b)(3)), entered on MA Schedule D line 6 and combined with the
//! window's long-term sales on line 9. [`WindowIncome::part_a`] leaves it out
//! of the interest and dividends so the fill can carry it with the sales
//! ([`WindowIncome::part_c`]).

use super::amount::{Amount, Rate};
use super::engine::Warning;
use super::form_8606::Form8606;
use super::fund_catalog::FundEntry;
use super::investment_income::{self, IncomeKind, IncomeRow};
use super::params::MaParams;
use super::scenario::MaPartYear;
use super::state_character;
use super::FilingStatus;
use crate::core::time::{date_within, days_from_civil, iso_days, iso_from_days};

/// The computed MA part-year estimate. Kept separate from the federal
/// [`super::Estimate`] — its `total_tax`/`balance` do not fold into the federal
/// `total_liability` or safe-harbor math (those are federal constructs).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MaEstimate {
    pub resident_days: u16,
    pub days_in_year: u16,
    /// `resident_days / days_in_year` — prorates the exemptions.
    pub ratio: Rate,
    /// Income taxed at the flat 5% rate: wages + interest/dividends + long-term
    /// gains + rental (a rental **loss** is excluded, see the warning), the
    /// interest, dividends and long-term gains after [`Self::capital`]'s
    /// losses.
    pub flat_income: Amount,
    /// Short-term gains, taxed at their own 8.5% rate, after the losses.
    pub short_term: Amount,
    /// The capital loss ordering behind `flat_income` and `short_term`, and
    /// the losses carried to the next year.
    pub capital: NetCapital,
    /// Prorated personal + dependent exemptions.
    pub exemptions: Amount,
    /// `max(0, flat_income − exemptions)`.
    pub flat_taxable: Amount,
    pub flat_tax: Amount,
    pub short_term_tax: Amount,
    /// The 4% surtax on taxable income over the threshold (usually zero).
    pub surtax: Amount,
    /// Whether the surtax threshold actually bound — the caller uses this to
    /// surface the threshold's pending citation only when it moved a number.
    pub surtax_applies: bool,
    pub total_tax: Amount,
    /// Form 1-NR/PY line 42a: MA income tax withheld on the Forms W-2, the
    /// scenario's `ma.withholding` as entered.
    pub withholding: Amount,
    /// Form 1-NR/PY line 42b: MA income tax withheld on the Forms 1099, the
    /// scenario's `ma.withholding_1099`.
    pub withholding_1099: Amount,
    /// Every MA payment the layer counts, `withholding + withholding_1099`.
    /// Computed, never an input: no scenario figure has this name.
    pub withholding_total: Amount,
    /// Positive = MA balance due, negative = refund.
    pub balance: Amount,
    pub warnings: Vec<Warning>,
}

/// Days in a (tax) year — 2024-style leap years have 366. Delegates to the
/// crate's one calendar home (`core::time`), shared with the trades capture's
/// month windows, so the Gregorian leap rule is written exactly once.
pub fn days_in_year(year: u16) -> u16 {
    crate::core::time::days_in_year(year)
}

/// Compute the MA part-year layer from the scenario's `ma` block.
pub fn analyze(
    status: FilingStatus,
    ma: &MaPartYear,
    params: &MaParams,
    tax_year: u16,
) -> MaEstimate {
    let mut warnings = Vec::new();
    let mut warn = |code: &str, message: String| {
        warnings.push(Warning {
            code: code.to_string(),
            message,
        });
    };

    warn(
        "ma_v0_scope",
        "MA layer v0: models the 5%/8.5% classes, the capital loss ordering and \
         carryforward, prorated exemptions, and the surtax only. Not modeled: MA-source \
         income while a nonresident, \
         Schedule Y deductions (rent, student-loan, commuter), No Tax Status / \
         Limited Income Credit, MA-vs-federal basis differences, and credits."
            .to_string(),
    );

    let days = days_in_year(tax_year);
    let resident_days = ma.resident_days.min(days);
    // Millionths, rounded half-up — the same integer discipline as `Rate`.
    let ratio = Rate::from_millionths(
        ((resident_days as i64) * 1_000_000 + (days as i64) / 2) / (days as i64),
    );

    // A rental loss is excluded, not deducted: MA generally disallows a
    // Schedule E loss against other income (no § 469 special allowance).
    let rental = if ma.schedule_e_net.is_negative() {
        warn(
            "ma_rental_loss_excluded",
            format!(
                "the rental's {} loss is excluded from MA income — MA generally \
                 disallows a Schedule E loss against other income, so it neither \
                 reduces nor carries in this layer",
                ma.schedule_e_net.abs().money()
            ),
        );
        Amount::ZERO
    } else {
        ma.schedule_e_net
    };

    let capital = capital(ma, params);
    if let Some(message) = capital.note() {
        warn("ma_capital_loss", message);
    }

    // IRA distributions and Roth conversions received while resident: the
    // owner's own MA worksheet result (see `ira_distribution_note`).
    let flat_income =
        ma.wages + capital.interest_dividends + capital.long_term + rental + ma.ira_distributions;
    let short_term = capital.short_term;

    let full_exemptions = *params.personal_exemption.get(status)
        + Amount::from_cents(params.dependent_exemption.cents() * ma.dependents as i64);
    let exemptions = ratio.apply(full_exemptions);

    let flat_taxable = (flat_income - exemptions).clamp_low();
    let flat_tax = params.flat_rate.apply(flat_taxable);
    let short_term_tax = params.short_term_rate.apply(short_term);

    // The 4% surtax applies to total MA taxable income over the threshold. The
    // threshold is NOT prorated for a part-year resident.
    let surtax_base = (flat_taxable + short_term - params.surtax_threshold.value).clamp_low();
    let surtax = params.surtax_rate.apply(surtax_base);
    let surtax_applies = surtax.is_positive();

    let total_tax = flat_tax + short_term_tax + surtax;
    // Form 1-NR/PY lines 42a and 42b (the 2025 form, the TY2026 proxy): MA
    // tax withheld on the W-2s and on the 1099s, each credited against the
    // year's tax whenever it was withheld (M.G.L. c. 62B § 9; a payer of a
    // 1099 withholds as an employer, § 2).
    let withholding_total = ma.withholding + ma.withholding_1099;
    let balance = total_tax - withholding_total;

    MaEstimate {
        resident_days,
        days_in_year: days,
        ratio,
        flat_income,
        short_term,
        capital,
        exemptions,
        flat_taxable,
        flat_tax,
        short_term_tax,
        surtax,
        surtax_applies,
        total_tax,
        withholding: ma.withholding,
        withholding_1099: ma.withholding_1099,
        withholding_total,
        balance,
        warnings,
    }
}

/// [`net_capital`] on the `ma` block's figures: the ordering [`analyze`]
/// applies, and the carryforwards `tax rollover` opens the next year with.
pub fn capital(ma: &MaPartYear, params: &MaParams) -> NetCapital {
    net_capital(
        ma.interest_dividends,
        ma.short_term_gains,
        ma.long_term_gains,
        ma.short_term_loss_carryforward,
        ma.long_term_loss_carryforward,
        params.capital_loss_offset_limit,
    )
}

/// MA's capital loss ordering applied to the block's figures: what each
/// net loss reduced, and what is left to carry to the next year. Every
/// amount but the two nets is zero or positive.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct NetCapital {
    /// Schedule B line 19c: the year's net short-term gain or loss, the
    /// prior year's short-term carryforward (line 18) in it.
    pub short_term_net: Amount,
    /// Schedule D line 13: the year's net long-term gain or loss, the
    /// prior year's long-term carryforward (line 8) in it.
    pub long_term_net: Amount,
    /// The prior years' carryforwards the nets include.
    pub short_term_carried_in: Amount,
    pub long_term_carried_in: Amount,
    /// Schedule B line 20: short-term loss applied against interest and
    /// dividends.
    pub short_term_against_interest: Amount,
    /// Schedule B line 22 (Schedule D line 14): short-term loss applied
    /// against long-term gains.
    pub short_term_against_long_term: Amount,
    /// Schedule B line 25 (Schedule D line 14): long-term loss applied
    /// against short-term gains.
    pub long_term_against_short_term: Amount,
    /// Schedule B line 32 (Schedule D line 16): long-term loss applied
    /// against interest and dividends.
    pub long_term_against_interest: Amount,
    /// The aggregate limit both offsets against interest and dividends
    /// share (§ 2(c)(4)).
    pub offset_limit: Amount,
    /// Interest and dividends after the losses (Schedule B line 33).
    pub interest_dividends: Amount,
    /// Short-term gains after the losses (Schedule B line 26).
    pub short_term: Amount,
    /// Long-term gains after the losses (Schedule D line 17, not below 0).
    pub long_term: Amount,
    /// Schedule B line 40: short-term loss carried to the next year.
    pub short_term_carryforward_to_next_year: Amount,
    /// Schedule D line 23: long-term loss carried to the next year.
    pub long_term_carryforward_to_next_year: Amount,
}

/// Apply MA's capital loss ordering (M.G.L. c. 62 § 2(c)(2), (4); TIR
/// 02-21; 2025 Form 1 and Form 1-NR/PY instructions, Schedule B lines
/// 18-25, 32 and 40, Schedule D lines 8-17 and 23):
///
/// - a net short-term loss first reduces Part A interest and dividends
///   (Schedule B line 20), then long-term gains (line 22); the rest is a
///   short-term loss of the next year (line 23 into line 40);
/// - a net long-term loss first reduces short-term gains (line 25), then
///   interest and dividends (line 32, Schedule D line 16); the rest is a
///   long-term loss of the next year (Schedule D line 23);
/// - the two offsets against interest and dividends together never exceed
///   `limit` ($2,000) or the interest and dividends themselves (the
///   Schedule B line 32 worksheet).
///
/// The offsets reach Part A interest and dividends only, never Part B
/// income such as wages (§ 2(c)(4)). A carryforward has no time limit (TIR
/// 87-10) and keeps its class.
pub fn net_capital(
    interest_dividends: Amount,
    short_term: Amount,
    long_term: Amount,
    short_term_carried_in: Amount,
    long_term_carried_in: Amount,
    limit: Amount,
) -> NetCapital {
    let short_term_net = short_term - short_term_carried_in;
    let long_term_net = long_term - long_term_carried_in;
    let mut n = NetCapital {
        short_term_net,
        long_term_net,
        short_term_carried_in,
        long_term_carried_in,
        offset_limit: limit,
        ..NetCapital::default()
    };
    let room = interest_dividends.clamp_low().min(limit.clamp_low());
    let mut short = short_term_net;
    let mut long = long_term_net;
    if short.is_negative() {
        let loss = short.abs();
        n.short_term_against_interest = loss.min(room);
        let mut rest = loss - n.short_term_against_interest;
        if long.is_positive() {
            n.short_term_against_long_term = rest.min(long);
            long = long - n.short_term_against_long_term;
            rest = rest - n.short_term_against_long_term;
        }
        n.short_term_carryforward_to_next_year = rest;
        short = Amount::ZERO;
    }
    if long.is_negative() {
        let loss = long.abs();
        if short.is_positive() {
            n.long_term_against_short_term = loss.min(short);
            short = short - n.long_term_against_short_term;
        }
        let rest = loss - n.long_term_against_short_term;
        n.long_term_against_interest = rest.min(room - n.short_term_against_interest);
        n.long_term_carryforward_to_next_year = rest - n.long_term_against_interest;
        long = Amount::ZERO;
    }
    n.interest_dividends =
        interest_dividends - n.short_term_against_interest - n.long_term_against_interest;
    n.short_term = short;
    n.long_term = long;
    n
}

impl NetCapital {
    /// The sentence naming each offset and carryforward; `None` when the
    /// year has no net loss and no carryforward came in.
    pub fn note(&self) -> Option<String> {
        if !self.short_term_net.is_negative()
            && !self.long_term_net.is_negative()
            && self.short_term_carried_in.is_zero()
            && self.long_term_carried_in.is_zero()
        {
            return None;
        }
        let signed = |a: Amount| {
            if a.is_negative() {
                format!("a {} loss", a.abs().money())
            } else {
                format!("a {} gain", a.money())
            }
        };
        let mut nets = vec![format!(
            "the net short-term is {}",
            signed(self.short_term_net)
        )];
        if self.short_term_carried_in.is_positive() {
            nets.push(format!(
                "the prior year's {} short-term carryforward in it (Schedule B line 18)",
                self.short_term_carried_in.money()
            ));
        }
        nets.push(format!("the net long-term {}", signed(self.long_term_net)));
        if self.long_term_carried_in.is_positive() {
            nets.push(format!(
                "the prior year's {} long-term carryforward in it (Schedule D line 8)",
                self.long_term_carried_in.money()
            ));
        }
        let mut applied: Vec<String> = Vec::new();
        for (amount, what) in [
            (
                self.short_term_against_interest,
                "of the short-term loss reduces interest and dividends (Schedule B line 20)",
            ),
            (
                self.short_term_against_long_term,
                "of the short-term loss reduces long-term gains (Schedule B line 22)",
            ),
            (
                self.long_term_against_short_term,
                "of the long-term loss reduces short-term gains (Schedule B line 25)",
            ),
            (
                self.long_term_against_interest,
                "of the long-term loss reduces interest and dividends (Schedule B line 32, \
                 Schedule D line 16)",
            ),
        ] {
            if amount.is_positive() {
                applied.push(format!("{} {what}", amount.money()));
            }
        }
        let mut message = format!(
            "MA capital losses, applied as Schedules B and D apply them (M.G.L. c. 62 § 2(c)(2), \
             (4)): {}.",
            nets.join(", ")
        );
        if !applied.is_empty() {
            message.push_str(&format!(" {}.", applied.join("; ")));
        }
        if (self.short_term_net.is_negative() || self.long_term_net.is_negative())
            && self.short_term_against_interest + self.long_term_against_interest
                < self.offset_limit
        {
            message.push_str(&format!(
                " The offset against interest and dividends is at most {} a year in all, and \
                 never more than the interest and dividends; it never reaches wages or other \
                 Part B income.",
                self.offset_limit.money()
            ));
        } else if self.short_term_net.is_negative() || self.long_term_net.is_negative() {
            message.push_str(&format!(
                " That uses the whole {} a year the losses may take from interest and \
                 dividends (§ 2(c)(4)); they never reach wages or other Part B income.",
                self.offset_limit.money()
            ));
        }
        let (short, long) = (
            self.short_term_carryforward_to_next_year,
            self.long_term_carryforward_to_next_year,
        );
        if short.is_positive() || long.is_positive() {
            message.push_str(&format!(
                " Carried to the next year, each in its own class and with no time limit: {} \
                 short-term (Schedule B line 40) and {} long-term (Schedule D line 23).",
                short.money(),
                long.money()
            ));
        } else {
            message.push_str(" Nothing is left to carry forward.");
        }
        Some(message)
    }
}

/// The MA income tax withheld on the year's Forms 1099, read from the
/// income rows: Form 1-NR/PY line 42b (Schedule 62-WH Part 1, which takes
/// "Massachusetts income tax withheld on retirement income, dividends,
/// taxable or tax-exempt interest income"; 2025 instructions, the TY2026
/// proxy). Only a row whose wording names MA counts
/// ([`IncomeKind::StateWithholding`]); the schedule reports "only
/// withholding from Massachusetts sources". Every row of the year counts,
/// in the residency window or not: MA credits its tax whenever it was
/// withheld (M.G.L. c. 62B § 9).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Withheld1099 {
    /// The rows that name MA, summed: the figure.
    pub ma: Amount,
    /// How many rows that is.
    pub ma_rows: usize,
    /// Every state the rows name (MA included) and the rows that name none,
    /// by form, the household's rows only.
    pub by_state: Vec<investment_income::StateWithheld>,
    /// State tax withheld on a row whose account is not the household's,
    /// or whose account status the feed did not stamp: in no figure.
    pub set_aside: Amount,
}

impl Withheld1099 {
    /// Is there any state tax withheld to speak of?
    pub fn any(&self) -> bool {
        self.by_state.iter().any(|t| !t.amount.is_zero()) || !self.set_aside.is_zero()
    }

    /// The notes beside the figure: what counted, and what did not and why.
    pub fn notes(&self) -> Vec<String> {
        let mut notes = Vec::new();
        if !self.ma.is_zero() {
            notes.push(format!(
                "{} of MA income tax withheld on {} row(s) whose wording names MA: Form 1-NR/PY \
                 line 42b (Schedule 62-WH Part 1), credited whatever its date (M.G.L. c. 62B \
                 § 9)",
                self.ma.money(),
                self.ma_rows
            ));
        }
        let elsewhere: Vec<investment_income::StateWithheld> = self
            .by_state
            .iter()
            .filter(|t| t.state.as_deref() != Some("MA"))
            .cloned()
            .collect();
        if elsewhere.iter().any(|t| !t.amount.is_zero()) {
            let mut why = Vec::new();
            if elsewhere
                .iter()
                .any(|t| t.state.is_some() && !t.amount.is_zero())
            {
                why.push(
                    "Another state's withholding is a payment toward that state's return, \
                     which no layer models.",
                );
            }
            if elsewhere
                .iter()
                .any(|t| t.state.is_none() && !t.amount.is_zero())
            {
                why.push(
                    "A row that names no state counts once the 1099's state is known: record \
                     its MA withholding with `tax note figure ma.withholding_1099`.",
                );
            }
            notes.push(format!(
                "not counted here: {}. {}",
                investment_income::describe_state_withheld(&elsewhere),
                why.join(" ")
            ));
        }
        if !self.set_aside.is_zero() {
            notes.push(format!(
                "{} of state tax withheld in accounts that are not the household's, or that \
                 the feed served without their tax status, is in no figure",
                self.set_aside.money()
            ));
        }
        notes
    }
}

/// Sum the year's state-tax rows by the state each names. A row the
/// account policy refuses (another taxpayer's account, an unstamped one)
/// is set aside: whose payment it is is not this layer's guess.
pub fn withheld_1099(rows: &[IncomeRow]) -> Withheld1099 {
    use super::account_tax::Treatment;
    let mut out = Withheld1099 {
        ma: Amount::ZERO,
        ma_rows: 0,
        by_state: Vec::new(),
        set_aside: Amount::ZERO,
    };
    for row in rows {
        let IncomeKind::StateWithholding(state) = &row.kind else {
            continue;
        };
        let retirement = match row.account.treatment() {
            Treatment::Taxable | Treatment::AssumedTaxable => false,
            Treatment::Sheltered => true,
            // A 529 pays out on Form 1099-Q, which has no withholding box:
            // a tax withheld there is no payment of the owner's to credit,
            // so it is set aside and named, like a refused row.
            Treatment::Education | Treatment::Refuse(_) => {
                out.set_aside += row.amount;
                continue;
            }
        };
        if state.as_deref() == Some("MA") {
            out.ma += row.amount;
            out.ma_rows += 1;
        }
        investment_income::add_state(&mut out.by_state, state, retirement, row.amount);
    }
    out
}

/// The note for IRA conversions and distributions received while
/// MA-resident, or `None` when none of `forms`' outflows falls in the
/// window or the owner has entered `ma.ira_distributions`. MA includes the
/// federally taxable part of a conversion or distribution in its 5% income,
/// less the contributions MA already taxed, which it recovers first (the
/// Form 1 and Form 1-NR/PY "Schedule X, Line 2 Worksheet"). That MA basis
/// can differ from the Form 8606 basis and nothing in the scenario records
/// it, so the layer derives nothing: it names what fell in the window, the
/// federal taxable amount beside it, and where the owner's figure goes. One
/// dated after the residency is not MA income for a nonresident (a state
/// cannot tax a nonresident's IRA income, 4 U.S.C. § 114) and is not named.
pub fn ira_distribution_note(
    window: &Window,
    forms: &[Form8606],
    entered: Amount,
) -> Option<Warning> {
    if entered.is_positive() {
        return None;
    }
    let inside: Vec<String> = forms
        .iter()
        .flat_map(Form8606::outflows)
        .filter(|o| window.contains(&o.row.date))
        .map(|o| {
            format!(
                "the {}'s {} of {} on {}",
                o.owner.as_str(),
                o.kind.as_str(),
                o.row.amount.money(),
                o.row.date
            )
        })
        .collect();
    if inside.is_empty() {
        return None;
    }
    let federal_taxable: Amount = forms.iter().map(|f| f.taxable).sum();
    let window_basis = match &window.source {
        WindowSource::Move { fact, .. } => format!("from the move fact `{fact}`"),
        WindowSource::ResidentDays => format!(
            "the first {} days of the year — `ma.resident_days` counted from January 1, which \
             assumes the household left MA",
            window.days
        ),
    };
    Some(Warning {
        code: "ma_ira_distribution".into(),
        message: format!(
            "{} fell in the MA residency window ({} to {}, {window_basis}). MA taxes the \
             federally taxable part of an IRA conversion or distribution ({} on the federal \
             return) at 5%, less the contributions MA already taxed, which it recovers first \
             (Form 1-NR/PY, Schedule X line 2 worksheet). That MA basis is not the Form 8606 \
             basis and is not recorded, so this layer adds nothing for it: enter the \
             worksheet's taxable amount as `ma.ira_distributions` (`tax note figure \
             ma.ira_distributions`)",
            inside.join("; "),
            window.start,
            window.end,
            federal_taxable.money()
        ),
    })
}

// ------------------------------------------------ the residency window

/// The MA residency window of one tax year, inclusive at both ends: the
/// range a dated row must fall in to count as received while resident.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Window {
    /// ISO date of the first resident day.
    pub start: String,
    /// ISO date of the last resident day.
    pub end: String,
    /// `end − start + 1`.
    pub days: u16,
    pub source: WindowSource,
}

/// Where the window's dates came from.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WindowSource {
    /// A `move` fact (`tax facts add move`). Its date is the first day in
    /// the new state.
    Move {
        fact: String,
        date: String,
        from: String,
        to: String,
    },
    /// No move fact: `ma.resident_days` counted from January 1, which
    /// assumes the household left MA rather than arrived.
    ResidentDays,
}

impl Window {
    /// Is the ISO date (or the date prefix of a datetime) inside the window?
    /// An undated or malformed date is outside: it cannot be shown to have
    /// been received while resident.
    pub fn contains(&self, date: &str) -> bool {
        date_within(date, &self.start, &self.end)
    }

    /// Does the window cover the whole tax year?
    pub fn full_year(&self, year: u16) -> bool {
        self.days >= days_in_year(year)
    }

    /// `amount × days / days_in_year`, half away from zero to the cent: the
    /// measure for a figure that carries no date of its own.
    pub fn prorate(&self, amount: Amount, year: u16) -> Amount {
        let diy = i128::from(days_in_year(year));
        let num = i128::from(amount.cents()) * i128::from(self.days);
        let half = if num < 0 { -(diy / 2) } else { diy / 2 };
        Amount::from_cents(((num + half) / diy) as i64)
    }
}

/// The day numbers of January 1 and December 31 of `year`.
fn year_bounds(year: u16) -> (i64, i64) {
    let first = days_from_civil(i64::from(year), 1, 1);
    (first, first + i64::from(days_in_year(year)) - 1)
}

fn window_between(first: i64, last: i64, source: WindowSource) -> Option<Window> {
    if last < first {
        return None;
    }
    Some(Window {
        start: iso_from_days(first)?,
        end: iso_from_days(last)?,
        days: u16::try_from(last - first + 1).ok()?,
        source,
    })
}

/// The window a `move` fact implies for `year`; `Ok(None)` when the move
/// does not involve MA. A move out of MA makes January 1 through the day
/// before the move the window. A move into MA makes the move date through
/// December 31 the window. `Err` when the date is not in `year`, or when the
/// move leaves no MA day in it (out of MA on January 1).
pub fn move_window(
    year: u16,
    fact: &str,
    date: &str,
    from: &str,
    to: &str,
) -> Result<Option<Window>, String> {
    if from != "MA" && to != "MA" {
        return Ok(None);
    }
    let moved = iso_days(date).ok_or_else(|| format!("move `{fact}`: `{date}` is not a date"))?;
    let (first, last) = year_bounds(year);
    if moved < first || moved > last {
        return Err(format!("move `{fact}` ({date}) is not in tax year {year}"));
    }
    let source = WindowSource::Move {
        fact: fact.to_string(),
        date: date.to_string(),
        from: from.to_string(),
        to: to.to_string(),
    };
    let window = if from == "MA" {
        window_between(first, moved - 1, source)
    } else {
        window_between(moved, last, source)
    };
    window.map(Some).ok_or_else(|| {
        format!("move `{fact}` ({date}, {from} → {to}) leaves no MA resident day in {year}")
    })
}

/// The fallback window when no move fact dates the residency: the first
/// `resident_days` days of the year. A full-year count covers the year.
pub fn days_window(year: u16, resident_days: u16) -> Window {
    let (first, last) = year_bounds(year);
    let days = i64::from(resident_days.clamp(1, days_in_year(year)));
    window_between(
        first,
        (first + days - 1).min(last),
        WindowSource::ResidentDays,
    )
    .expect("a window inside the year has dates")
}

// ------------------------------------------------------ the window sums

/// MA's marginal rate on a fund distribution and where it came from: the
/// 5% rate (Part A interest and dividends, and Part C long-term gains, which
/// is what a capital-gain distribution is), plus the 4% surtax when the
/// year's MA estimate puts taxable income over the threshold.
pub fn distribution_rate(params: &MaParams, surtax_applies: bool, tax_year: u16) -> (Rate, String) {
    if surtax_applies {
        (
            Rate::from_millionths(params.flat_rate.millionths() + params.surtax_rate.millionths()),
            format!(
                "the MA {} rate plus the {} surtax, which the TY{tax_year} MA estimate puts \
                 in play",
                super::amount::percent(params.flat_rate),
                super::amount::percent(params.surtax_rate)
            ),
        )
    } else {
        (
            params.flat_rate,
            format!(
                "the MA {} rate on interest and dividends, TY{tax_year} parameters",
                super::amount::percent(params.flat_rate)
            ),
        )
    }
}

/// The interest, dividends and fund distributions received inside the
/// window, and the part MA exempts.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WindowIncome {
    pub interest: Amount,
    /// Box 1a: dividends, short-term capital-gain distributions in them.
    pub dividends: Amount,
    /// Box 2a: long-term capital-gain distributions.
    pub capital_gain_distributions: Amount,
    /// Federally tax-exempt interest, which MA taxes but for its own
    /// obligations' share.
    pub tax_exempt_interest: Amount,
    /// The part of the box 1a and box 12 dollars MA exempts: each catalog
    /// fund's U.S.-obligation share (M.G.L. c. 62 § 2(a)(2)(A)) and
    /// Massachusetts muni share (§ 2(a)(2)(I)). Other states' muni interest
    /// stays in (§ 2(a)(1)(A)).
    pub exempt: Amount,
    /// The part of the box 2a dollars MA exempts: the share a catalog fund's
    /// notice attributes to gain on Massachusetts obligations
    /// (§ 2(a)(2)(J)), read from a feed that names the boxes.
    pub capital_gain_exempt: Amount,
    /// Each catalog fund's exempt dollars, by the basis they were read on,
    /// largest distributions first.
    pub exempt_shares: Vec<ExemptShare>,
    /// Box 2a dollars of catalog funds whose Massachusetts-obligation share
    /// was not taken out, each with the reason; they count in full.
    pub gain_shares_unread: Vec<GainShareUnread>,
    /// Distributions from symbols the catalog has no state figures for: they
    /// count in full. `(symbol count, total)`.
    pub uncataloged: (usize, Amount),
}

impl WindowIncome {
    /// Everything received while resident, less the exempt shares: the
    /// `interest_dividends` figure while the long-term capital-gain
    /// distributions ride in it (see [`income_in_window`]).
    pub fn taxable(&self) -> Amount {
        self.part_a() + self.part_c()
    }

    /// The Part A figure once the long-term capital-gain distributions are
    /// carried with the window's long-term gains: [`Self::taxable`] without
    /// box 2a, the box 1a and box 12 exempt shares taken out.
    pub fn part_a(&self) -> Amount {
        self.interest + self.dividends + self.tax_exempt_interest - self.exempt
    }

    /// The long-term capital-gain distributions MA taxes as Part C gain:
    /// box 2a less the Massachusetts-obligation share (§ 2(a)(2)(J)).
    pub fn part_c(&self) -> Amount {
        self.capital_gain_distributions - self.capital_gain_exempt
    }
}

/// Why a catalog fund's box 2a dollars kept their Massachusetts-obligation
/// share (§ 2(a)(2)(J)).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UnreadReason {
    /// The fund holds tax-exempt state obligations and the catalog records
    /// no notice of the share: unknown, not zero.
    Unknown,
    /// The share is known, but the feed does not name each distribution's
    /// 1099-DIV box, so its dollars are not read as box 2a.
    UntypedFeed,
}

/// One catalog fund's box 2a dollars whose share was not taken out.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GainShareUnread {
    pub symbol: String,
    pub paid: Amount,
    pub reason: UnreadReason,
}

/// What a fund's exempt share was a share of.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum ExemptBasis {
    /// The catalog's share of the fund's whole distribution (its character
    /// mix basis): the reading for a feed that does not say which dollars are
    /// which 1099-DIV box.
    Whole,
    /// The issuer's U.S.-obligation share of the box 1a rows a feed typed as
    /// such.
    Box1a,
    /// The issuer's Massachusetts share of the box 12 rows a feed typed as
    /// such.
    Box12,
    /// The share of the box 2a rows a feed typed as such that the fund's
    /// notice attributes to gain on Massachusetts obligations.
    Box2a,
}

impl ExemptBasis {
    /// How the MA fill's note names the basis; empty for the whole
    /// distribution, which every note before the per-box reading meant.
    pub fn label(self) -> &'static str {
        match self {
            ExemptBasis::Whole => "",
            ExemptBasis::Box1a => " box 1a",
            ExemptBasis::Box12 => " box 12",
            ExemptBasis::Box2a => " box 2a",
        }
    }
}

/// One catalog fund's MA-exempt dollars on one basis.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExemptShare {
    pub symbol: String,
    /// The dollars the share was applied to.
    pub paid: Amount,
    pub exempt: Amount,
    pub basis: ExemptBasis,
}

/// `rows`' total for `symbol`, the rows of other symbols and no symbol left
/// out.
fn symbol_total<'a>(rows: impl IntoIterator<Item = &'a IncomeRow>, symbol: &str) -> Amount {
    rows.into_iter()
        .filter(|r| r.symbol.as_deref() == Some(symbol))
        .map(|r| r.amount)
        .sum()
}

/// Interest, dividends and fund distributions received inside the window:
/// the rows dated in it, summed under the same complete-or-refuse rules as
/// the federal figures (`investment_income::sum`: the account treatment, the
/// refusal of an unclassified row), less each `catalog` fund's MA-exempt
/// share. MA Form 1 Schedule B takes interest from 1040 lines 2a and 2b (so
/// box 12 too) and dividends from box 1a, and excludes on line 6a "only the
/// exempt portion of interest or dividends derived from obligations of the
/// U.S. government or the Commonwealth of Massachusetts" (2025 Form 1
/// instructions, Schedule B line 6a).
///
/// How the share is read depends on the feed (`names_boxes`, by provider):
///
/// - A feed that names each distribution's 1099-DIV box in its own
///   vocabulary (fid's types, alp's codes) says which dollars are box 12 and
///   which box 1a. The issuer's U.S.-obligation share applies to the fund's
///   box 1a rows (§ 2(a)(2)(A); the issuer publishes it as a share of box
///   1a, short-term capital-gain distributions included), its
///   Massachusetts share to the box 12 rows (§ 2(a)(2)(I)), and the share of
///   capital gain dividends its notice attributes to gain on Massachusetts
///   obligations to the box 2a rows (§ 2(a)(2)(J)). Box 3 rows lose nothing.
/// - Any other feed keeps the catalog's share of the fund's whole
///   distribution, the mix basis, since a muni fund's box 12 dollars may
///   reach it as dividends. That share is never more than the fund's dollars
///   the feed did not name as box 2a or box 3: an exempt share is box 1a or
///   box 12 money. Its box 2a rows keep their share.
///
/// A catalog fund's box 2a rows whose share is unknown, or known but on a
/// feed that does not name the boxes, count in full and are listed in
/// [`WindowIncome::gain_shares_unread`]: an unknown share is never read as
/// zero without saying so.
///
/// Interest rows carry no symbol, so interest on a Treasury or a
/// Massachusetts bond held directly is not identified here and counts in
/// full; so does a symbol-less tax-exempt interest row.
///
/// A short-term capital-gain distribution is a dividend to MA as it is
/// federally (box 1a). A long-term one is a Part C long-term gain (§ 2(b)(3);
/// MA Schedule D line 6 takes it from federal Schedule D line 13), which MA
/// taxes at the same 5% as Part A interest and dividends (§ 4(b), (c)).
/// [`WindowIncome::taxable`] carries it; [`WindowIncome::part_a`] leaves it
/// to the long-term class, where the window's sales net against it
/// (`commands::ma_fill` decides which). Return of capital is in no figure.
pub fn income_in_window(
    rows: &[IncomeRow],
    window: &Window,
    catalog: &[FundEntry],
    names_boxes: &dyn Fn(&str) -> bool,
) -> Result<WindowIncome, Vec<String>> {
    let inside: Vec<IncomeRow> = rows
        .iter()
        .filter(|r| window.contains(&r.date))
        .cloned()
        .collect();
    let summed = investment_income::sum(&inside)?;
    let (typed, untyped): (Vec<IncomeRow>, Vec<IncomeRow>) =
        inside.into_iter().partition(|r| names_boxes(&r.provider));
    let rule = state_character::rule("MA").expect("MA's distribution rules are modeled");
    let entry_of = |symbol: &str| catalog.iter().find(|e| e.symbol == symbol);
    let mut exempt_shares: Vec<ExemptShare> = Vec::new();
    let mut push = |symbol: &str, paid: Amount, share: i64, basis: ExemptBasis, cap: Amount| {
        let off = Rate::from_millionths(share).apply(paid).min(cap);
        if !off.is_zero() {
            exempt_shares.push(ExemptShare {
                symbol: symbol.to_string(),
                paid,
                exempt: off,
                basis,
            });
        }
    };
    let mut gain_shares_unread: Vec<GainShareUnread> = Vec::new();
    // A catalog fund's box 2a dollars by symbol, from one subset's summed
    // rows (the account policy applied).
    let box_2a_of = |rows: &[IncomeRow]| -> Vec<(String, Amount)> {
        let mut by: Vec<(String, Amount)> = Vec::new();
        for row in rows {
            let Some(symbol) = row.symbol.as_deref().filter(|s| !s.is_empty()) else {
                continue;
            };
            match by.iter_mut().find(|(s, _)| s == symbol) {
                Some((_, total)) => *total += row.amount,
                None => by.push((symbol.to_string(), row.amount)),
            }
        }
        by.retain(|(_, paid)| paid.is_positive());
        by
    };
    // Each subset of rows `sum` accepted sums without a refusal.
    if !untyped.is_empty() {
        let whole = investment_income::sum(&untyped)?;
        for (symbol, paid) in box_2a_of(whole.capital_gain_rows()) {
            let Some(entry) = entry_of(&symbol) else {
                continue;
            };
            let reason = match state_character::box_shares(entry, rule).box_2a {
                None => UnreadReason::Unknown,
                Some(0) => continue,
                Some(_) => UnreadReason::UntypedFeed,
            };
            gain_shares_unread.push(GainShareUnread {
                symbol,
                paid,
                reason,
            });
        }
        for (symbol, amount) in &whole.distributions_by_symbol {
            let Some(entry) = entry_of(symbol) else {
                continue;
            };
            let share = state_character::shares(entry, rule).exempt();
            let box_1a = whole
                .dividends_by_symbol
                .iter()
                .find(|(s, _)| s == symbol)
                .map_or(Amount::ZERO, |(_, a)| *a);
            let named = box_1a + symbol_total(whole.tax_exempt_rows(), symbol);
            push(
                symbol,
                *amount,
                share,
                ExemptBasis::Whole,
                named.clamp_low(),
            );
        }
    }
    if !typed.is_empty() {
        let by_box = investment_income::sum(&typed)?;
        for (symbol, box_1a) in &by_box.dividends_by_symbol {
            if let Some(entry) = entry_of(symbol) {
                let share = state_character::box_shares(entry, rule).box_1a;
                push(
                    symbol,
                    *box_1a,
                    share,
                    ExemptBasis::Box1a,
                    box_1a.clamp_low(),
                );
            }
        }
        let mut box_12: Vec<(&str, Amount)> = Vec::new();
        for row in by_box.tax_exempt_rows() {
            let Some(symbol) = row.symbol.as_deref().filter(|s| !s.is_empty()) else {
                continue;
            };
            match box_12.iter_mut().find(|(s, _)| *s == symbol) {
                Some((_, total)) => *total += row.amount,
                None => box_12.push((symbol, row.amount)),
            }
        }
        for (symbol, paid) in box_12 {
            if let Some(entry) = entry_of(symbol) {
                let share = state_character::box_shares(entry, rule).box_12;
                push(symbol, paid, share, ExemptBasis::Box12, paid.clamp_low());
            }
        }
        for (symbol, paid) in box_2a_of(by_box.capital_gain_rows()) {
            let Some(entry) = entry_of(&symbol) else {
                continue;
            };
            match state_character::box_shares(entry, rule).box_2a {
                Some(share) => push(&symbol, paid, share, ExemptBasis::Box2a, paid),
                None => gain_shares_unread.push(GainShareUnread {
                    symbol,
                    paid,
                    reason: UnreadReason::Unknown,
                }),
            }
        }
    }
    gain_shares_unread.sort_by(|a, b| b.paid.cmp(&a.paid).then_with(|| a.symbol.cmp(&b.symbol)));
    exempt_shares.sort_by(|a, b| {
        b.paid
            .cmp(&a.paid)
            .then_with(|| a.symbol.cmp(&b.symbol))
            .then_with(|| a.basis.cmp(&b.basis))
    });
    let mut uncataloged = (0, Amount::ZERO);
    for (symbol, amount) in &summed.distributions_by_symbol {
        if entry_of(symbol).is_none() {
            uncataloged.0 += 1;
            uncataloged.1 += *amount;
        }
    }
    let (gains, part_a): (Vec<&ExemptShare>, Vec<&ExemptShare>) = exempt_shares
        .iter()
        .partition(|s| s.basis == ExemptBasis::Box2a);
    Ok(WindowIncome {
        interest: summed.interest,
        dividends: summed.ordinary_dividends,
        capital_gain_distributions: summed.capital_gain_distributions,
        tax_exempt_interest: summed.tax_exempt_interest,
        exempt: part_a.iter().map(|s| s.exempt).sum(),
        capital_gain_exempt: gains.iter().map(|s| s.exempt).sum(),
        exempt_shares,
        gain_shares_unread,
        uncataloged,
    })
}

/// The MA block's figure for one class of net gain: the window's signed
/// net, where the return has it (Schedule B line 19a for short-term,
/// Schedule D line 9 for long-term). A net loss stays negative, and the
/// note says where the estimate applies it ([`net_capital`]).
pub fn class_net(net: Amount, class: &str) -> (Amount, Option<String>) {
    let note = net.is_negative().then(|| {
        format!(
            "the residency window's net {class} is a {} loss: the figure carries it, and the \
             estimate applies it as MA Schedules B and D do — against the other class's gains \
             and Part A interest and dividends within the § 2(c)(4) limit — and carries the \
             rest forward (M.G.L. c. 62 § 2(c)(2))",
            net.abs().money()
        )
    });
    (net, note)
}

/// The rental's MA-period Schedule E net: the worksheet built from the
/// ledger rows dated in the window (`dated_net`), less the year's undated
/// expenses (depreciation and the hand-entered lines) prorated by resident
/// days.
pub fn rental_net(
    dated_net: Amount,
    undated_expenses: Amount,
    window: &Window,
    year: u16,
) -> Amount {
    dated_net - window.prorate(undated_expenses, year)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::estimate::account_tax::AccountTax;
    use crate::estimate::investment_income::IncomeKind;
    use crate::estimate::params::Params;

    fn ma_params() -> MaParams {
        // Load through the real 2026 params file so the tests exercise the same
        // figures the estimate uses (and fail loudly if the JSON drifts).
        Params::load(2026).unwrap().ma.value
    }

    fn base() -> MaPartYear {
        MaPartYear {
            resident_days: 365,
            wages: Amount::from_dollars(100_000),
            interest_dividends: Amount::ZERO,
            short_term_gains: Amount::ZERO,
            long_term_gains: Amount::ZERO,
            short_term_loss_carryforward: Amount::ZERO,
            long_term_loss_carryforward: Amount::ZERO,
            schedule_e_net: Amount::ZERO,
            withholding: Amount::ZERO,
            withholding_1099: Amount::ZERO,
            dependents: 0,
            ira_distributions: Amount::ZERO,
        }
    }

    #[test]
    fn a_full_year_resident_pays_five_percent_after_the_full_exemption() {
        let e = analyze(FilingStatus::Mfj, &base(), &ma_params(), 2026);
        // $100,000 − $8,800 MFJ exemption = $91,200 taxable → 5% = $4,560.
        assert_eq!(e.exemptions, Amount::from_dollars(8_800));
        assert_eq!(e.flat_taxable, Amount::from_dollars(91_200));
        assert_eq!(e.total_tax, Amount::from_dollars(4_560));
        assert!(!e.surtax_applies);
    }

    /// Lines 42a and 42b: the W-2s' and the 1099s' MA withholding are each a
    /// payment against the year's tax.
    #[test]
    fn the_1099_withholding_is_a_payment_beside_the_w2s() {
        let mut ma = base();
        ma.withholding = Amount::from_dollars(4_000);
        ma.withholding_1099 = Amount::from_dollars(300);
        let e = analyze(FilingStatus::Mfj, &ma, &ma_params(), 2026);
        assert_eq!(
            e.withholding,
            Amount::from_dollars(4_000),
            "the W-2s' alone"
        );
        assert_eq!(e.withholding_1099, Amount::from_dollars(300));
        assert_eq!(e.withholding_total, Amount::from_dollars(4_300));
        // $4,560 of tax − $4,300 withheld.
        assert_eq!(e.balance, Amount::from_dollars(260));
    }

    /// Only the rows naming MA are the figure, whatever their date and
    /// whether a 1099-DIV's or a 1099-R's; another state's, an unnamed
    /// row's and a refused account's are named, never counted.
    #[test]
    fn only_state_tax_naming_ma_is_its_1099_withholding() {
        let state = |s: Option<&str>| IncomeKind::StateWithholding(s.map(str::to_string));
        let mut ira = row("2026-11-20", state(Some("MA")), 25);
        ira.account = AccountTax::Retirement;
        let mut custodial = row("2026-03-01", state(Some("MA")), 7);
        custodial.account = AccountTax::NotHousehold("CUSTODIAL".into());
        let got = withheld_1099(&[
            row("2026-01-31", state(Some("MA")), 4),
            row("2026-12-31", state(Some("MA")), 6),
            ira,
            row("2026-06-30", state(Some("NY")), 3),
            row("2026-06-30", state(None), 2),
            custodial,
            row("2026-06-30", IncomeKind::BackupWithholding, 9),
        ]);
        assert_eq!(got.ma, Amount::from_dollars(35));
        assert_eq!(got.ma_rows, 3);
        assert_eq!(got.set_aside, Amount::from_dollars(7));
        assert!(got.any());
        let notes = got.notes().join("\n");
        for says in [
            "$35.00 of MA income tax withheld on 3 row(s)",
            "line 42b",
            "c. 62B",
            "$3.00 named NY",
            "$2.00 naming no state",
            "$7.00 of state tax withheld in accounts that are not the household's",
        ] {
            assert!(notes.contains(says), "{says}: {notes}");
        }
        assert!(!notes.contains("named MA"), "MA's own rows are the figure");
        assert!(!withheld_1099(&[row("2026-06-30", IncomeKind::Dividend, 9)]).any());
    }

    #[test]
    fn the_hand_entered_ira_figure_is_five_percent_income() {
        let mut ma = base();
        ma.ira_distributions = Amount::from_dollars(2_000);
        let e = analyze(FilingStatus::Mfj, &ma, &ma_params(), 2026);
        assert_eq!(e.flat_income, Amount::from_dollars(102_000));
        // ($102,000 − $8,800) × 5%.
        assert_eq!(e.total_tax, Amount::from_dollars(4_660));
    }

    /// The taxpayer's Form 8606 for one 7,725 conversion on `date`, 225 of
    /// it taxable: an invented case of a $7,500 contribution and a 3% broker
    /// match on it, converted together.
    fn conversion(date: &str) -> Form8606 {
        let amount = Amount::from_dollars(7_725);
        Form8606 {
            owner: crate::estimate::retirement::IraOwner::Taxpayer,
            converted: amount,
            distributed: Amount::ZERO,
            conversions: vec![crate::estimate::scenario::IraDistribution {
                date: date.into(),
                amount,
            }],
            distributions: Vec::new(),
            broker_match: Amount::from_dollars(225),
            year_end_value: Amount::ZERO,
            year_end_source: crate::estimate::form_8606::YearEndSource::Stated,
            year_end_assumed: false,
            shares_basis: true,
            worksheet: None,
            part_i: None,
            part_ii: None,
            taxable: Amount::from_dollars(225),
            pro_rata_taxable: Amount::ZERO,
        }
    }

    #[test]
    fn a_conversion_inside_the_residency_window_is_named_with_where_its_figure_goes() {
        // 151 resident days from January 1: through May 31.
        let window = days_window(2026, 151);
        let note = ira_distribution_note(&window, &[conversion("2026-03-02")], Amount::ZERO)
            .expect("named");
        assert_eq!(note.code, "ma_ira_distribution");
        for needle in [
            "the taxpayer's conversion of $7725.00 on 2026-03-02",
            "2026-01-01 to 2026-05-31",
            "$225.00 on the federal return",
            "Schedule X line 2",
            "`ma.ira_distributions`",
        ] {
            assert!(note.message.contains(needle), "{needle}: {}", note.message);
        }
        // After the move it is no MA income; an entered figure settles it.
        assert!(
            ira_distribution_note(&window, &[conversion("2026-08-01")], Amount::ZERO).is_none()
        );
        assert!(ira_distribution_note(
            &window,
            &[conversion("2026-03-02")],
            Amount::from_dollars(225)
        )
        .is_none());
    }

    #[test]
    fn the_bundle_checks_the_years_conversions_against_the_ma_block() {
        let s: crate::estimate::scenario::Scenario = serde_json::from_value(serde_json::json!({
            "schema": "estimate-scenario/v1", "filing_status": "single", "wages": "200000",
            "ma": { "resident_days": 151, "wages": "80000" },
            "ira": { "taxpayer": { "contributed": "7500", "active_participant": true,
                "broker_match": "225",
                "conversions": [{ "date": "2026-03-02", "amount": "7725" }],
                "year_end_value": "0" } }
        }))
        .unwrap();
        let params = Params::load(2026).unwrap();
        let a = crate::estimate::analyses(&params, &s, "2026-10-01", 2026, &[], None);
        let ma = a.ma.expect("MA layer");
        let note = ma
            .warnings
            .iter()
            .find(|w| w.code == "ma_ira_distribution")
            .expect("named in the MA layer");
        assert!(
            note.message.contains("$225.00 on the federal return"),
            "{}",
            note.message
        );
        // Nothing is added for it.
        assert_eq!(ma.flat_income, Amount::from_dollars(80_000));
    }

    #[test]
    fn a_part_year_resident_prorates_the_exemptions_not_the_income() {
        let mut ma = base();
        ma.resident_days = 146; // 40% of 365
        ma.dependents = 1;
        let e = analyze(FilingStatus::Mfj, &ma, &ma_params(), 2026);
        // ($8,800 + $1,000) × 40% = $3,920 — but the wages stay as entered:
        // MA taxes what was received while resident, not a day-prorated slice.
        assert_eq!(e.exemptions, Amount::from_dollars(3_920));
        assert_eq!(e.flat_income, Amount::from_dollars(100_000));
        assert_eq!(e.flat_taxable, Amount::from_dollars(96_080));
    }

    #[test]
    fn short_term_gains_are_their_own_class_at_the_higher_rate() {
        let mut ma = base();
        ma.wages = Amount::ZERO;
        ma.short_term_gains = Amount::from_dollars(10_000);
        let e = analyze(FilingStatus::Mfj, &ma, &ma_params(), 2026);
        // 8.5% on the gains; the exemption applies to the (empty) 5% class only,
        // so the short-term tax is undiminished.
        assert_eq!(e.short_term_tax, Amount::from_dollars(850));
        assert_eq!(e.flat_tax, Amount::ZERO);
        assert_eq!(e.total_tax, Amount::from_dollars(850));
    }

    #[test]
    fn a_rental_loss_is_excluded_and_warned_not_deducted() {
        let mut ma = base();
        ma.schedule_e_net = Amount::from_dollars(-6_000);
        let e = analyze(FilingStatus::Mfj, &ma, &ma_params(), 2026);
        // The loss neither reduces the wages nor errors — it's excluded + warned.
        assert_eq!(e.flat_income, Amount::from_dollars(100_000));
        assert!(e
            .warnings
            .iter()
            .any(|w| w.code == "ma_rental_loss_excluded"));
        // A rental PROFIT is included at 5%.
        ma.schedule_e_net = Amount::from_dollars(6_000);
        let e = analyze(FilingStatus::Mfj, &ma, &ma_params(), 2026);
        assert_eq!(e.flat_income, Amount::from_dollars(106_000));
        assert!(!e
            .warnings
            .iter()
            .any(|w| w.code == "ma_rental_loss_excluded"));
    }

    #[test]
    fn the_surtax_binds_only_above_the_threshold_and_reports_that_it_did() {
        let mut ma = base();
        ma.wages = Amount::from_dollars(2_000_000);
        let e = analyze(FilingStatus::Mfj, &ma, &ma_params(), 2026);
        // taxable = 2,000,000 − 8,800 = 1,991,200; over the $1,083,150 threshold
        // by $908,050 → 4% = $36,322 on top of 5% of the whole.
        assert_eq!(e.surtax, Amount::from_dollars(36_322));
        assert!(e.surtax_applies);
        assert_eq!(
            e.total_tax,
            Amount::from_dollars(99_560) + Amount::from_dollars(36_322)
        );
    }

    #[test]
    fn withholding_nets_to_a_balance_or_refund() {
        let mut ma = base();
        ma.withholding = Amount::from_dollars(5_000);
        let e = analyze(FilingStatus::Mfj, &ma, &ma_params(), 2026);
        // $4,560 due − $5,000 withheld = $440 refund.
        assert_eq!(e.balance, Amount::from_dollars(-440));
    }

    // ------------------------------------------------ the residency window

    #[test]
    fn a_move_out_of_ma_ends_the_window_the_day_before_the_move() {
        let w = move_window(2026, "move-a", "2026-04-01", "MA", "NH")
            .unwrap()
            .unwrap();
        assert_eq!(
            (w.start.as_str(), w.end.as_str()),
            ("2026-01-01", "2026-03-31")
        );
        // Jan 31 + Feb 28 + Mar 31.
        assert_eq!(w.days, 90);
        assert!(w.contains("2026-03-31"));
        assert!(w.contains("2026-03-31T23:00:00Z"));
        assert!(!w.contains("2026-04-01"));
        assert!(!w.contains(""));
        assert!(!w.contains("2026-02-30"));
    }

    #[test]
    fn a_move_into_ma_starts_the_window_on_the_move_date() {
        let w = move_window(2026, "move-b", "2026-10-01", "NH", "MA")
            .unwrap()
            .unwrap();
        assert_eq!(
            (w.start.as_str(), w.end.as_str()),
            ("2026-10-01", "2026-12-31")
        );
        assert_eq!(w.days, 92);
    }

    #[test]
    fn a_move_without_ma_or_outside_the_year_gives_no_window() {
        assert_eq!(
            move_window(2026, "move-c", "2026-05-01", "NY", "NH").unwrap(),
            None
        );
        assert!(move_window(2026, "move-d", "2025-05-01", "MA", "NH").is_err());
        // Out of MA on January 1: no resident day in the year.
        assert!(move_window(2026, "move-e", "2026-01-01", "MA", "NH").is_err());
    }

    #[test]
    fn resident_days_count_from_january_first() {
        let w = days_window(2026, 90);
        assert_eq!(
            (w.start.as_str(), w.end.as_str()),
            ("2026-01-01", "2026-03-31")
        );
        assert_eq!(w.source, WindowSource::ResidentDays);
        let full = days_window(2026, 365);
        assert_eq!(full.end, "2026-12-31");
        assert!(full.full_year(2026));
        assert!(!w.full_year(2026));
    }

    #[test]
    fn an_undated_figure_prorates_by_resident_days() {
        let w = days_window(2026, 73); // a fifth of 365
        assert_eq!(
            w.prorate(Amount::from_dollars(1_000), 2026),
            Amount::from_dollars(200)
        );
        assert_eq!(
            w.prorate(Amount::from_dollars(-1_000), 2026),
            Amount::from_dollars(-200)
        );
        // The rental net is the dated rows' net less the undated expenses'
        // share: 2,000 − 1,000 × 73/365.
        assert_eq!(
            rental_net(
                Amount::from_dollars(2_000),
                Amount::from_dollars(1_000),
                &w,
                2026
            ),
            Amount::from_dollars(1_800)
        );
    }

    fn row(date: &str, kind: IncomeKind, amount: i64) -> IncomeRow {
        IncomeRow {
            provider: "fake".into(),
            date: date.into(),
            symbol: None,
            kind,
            amount: Amount::from_dollars(amount),
            withholding: Amount::ZERO,
            account: AccountTax::Household,
        }
    }

    #[test]
    fn income_counts_by_posting_date_not_by_share_of_the_year() {
        let w = move_window(2026, "move-a", "2026-04-01", "MA", "NH")
            .unwrap()
            .unwrap();
        let rows = [
            row("2026-01-31", IncomeKind::Interest, 10),
            row("2026-03-31", IncomeKind::Dividend, 300),
            row("2026-04-01", IncomeKind::Interest, 10),
            row("2026-12-15", IncomeKind::Dividend, 900),
        ];
        // The March dividend counts whole; the December one not at all.
        let got = income_in_window(&rows, &w, &[], &untyped).unwrap();
        assert_eq!(
            (got.interest, got.dividends, got.exempt),
            (
                Amount::from_dollars(10),
                Amount::from_dollars(300),
                Amount::ZERO
            )
        );
        assert_eq!(got.taxable(), Amount::from_dollars(310));
        // An unclassified row inside the window refuses, as the federal sum
        // does; the same row outside it is never read.
        let bad = row("2026-02-01", IncomeKind::Unclassified("mystery".into()), 5);
        assert!(income_in_window(std::slice::from_ref(&bad), &w, &[], &untyped).is_err());
        let mut late = bad;
        late.date = "2026-06-01".into();
        assert!(income_in_window(&[late], &w, &[], &untyped).is_ok());
    }

    /// Synthetic catalog entries: a Treasury fund and a national muni fund.
    fn state_catalog() -> Vec<FundEntry> {
        use crate::estimate::fund_catalog::{CharacterMix, StateData};
        let entry = |symbol, mix, state| FundEntry {
            symbol,
            name: "Test Fund",
            mix,
            indicative_yield: Rate::from_millionths(40_000),
            as_of: "2025-12-31",
            yield_as_of: "2026-01-31",
            source: "https://example.com/test-fund",
            note: None,
            state,
        };
        vec![
            entry(
                "TRSX",
                CharacterMix {
                    ordinary: 1_000_000,
                    qualified: 0,
                    exempt: 0,
                    roc: 0,
                    capital_gain: 0,
                },
                StateData {
                    us_government: 900_000,
                    // MA has no asset test: an unrecorded result still passes.
                    us_obligation_asset_test: None,
                    ..StateData::NONE
                },
            ),
            entry(
                "MUNX",
                CharacterMix {
                    ordinary: 0,
                    qualified: 0,
                    exempt: 1_000_000,
                    roc: 0,
                    capital_gain: 0,
                },
                StateData {
                    exempt_by_state: &[("MA", 50_000), ("NY", 300_000)],
                    ..StateData::NONE
                },
            ),
        ]
    }

    /// M.G.L. c. 62 § 2(a)(2)(A) deducts a fund's dividends attributable to
    /// U.S.-obligation interest; § 2(a)(2)(I) the Massachusetts share of
    /// exempt-interest dividends; § 2(a)(1)(A) keeps other states' muni
    /// interest in MA income.
    #[test]
    fn the_window_takes_out_the_ma_exempt_shares_of_catalog_funds() {
        let w = move_window(2026, "move-a", "2026-04-01", "MA", "NH")
            .unwrap()
            .unwrap();
        let mut trs = row("2026-02-02", IncomeKind::Dividend, 1_000);
        trs.symbol = Some("TRSX".into());
        let mut mun = row("2026-03-02", IncomeKind::Dividend, 2_000);
        mun.symbol = Some("MUNX".into());
        let mut stock = row("2026-03-10", IncomeKind::Dividend, 400);
        stock.symbol = Some("STKX".into());
        // A Treasury dividend after the move is outside the window entirely.
        let mut late = row("2026-05-01", IncomeKind::Dividend, 5_000);
        late.symbol = Some("TRSX".into());
        let rows = [
            trs,
            mun,
            stock,
            late,
            row("2026-01-31", IncomeKind::Interest, 50),
        ];
        let got = income_in_window(&rows, &w, &state_catalog(), &untyped).unwrap();
        assert_eq!(got.dividends, Amount::from_dollars(3_400));
        // TRSX: 90% of $1,000 = $900; MUNX: 5% of $2,000 = $100 (the NY
        // share and the rest stay taxable in MA).
        assert_eq!(got.exempt, Amount::from_dollars(1_000));
        let whole = |symbol: &str, paid: i64, exempt: i64| ExemptShare {
            symbol: symbol.into(),
            paid: Amount::from_dollars(paid),
            exempt: Amount::from_dollars(exempt),
            basis: ExemptBasis::Whole,
        };
        assert_eq!(
            got.exempt_shares,
            vec![whole("MUNX", 2_000, 100), whole("TRSX", 1_000, 900)]
        );
        assert_eq!(got.uncataloged, (1, Amount::from_dollars(400)));
        // $50 interest + $3,400 dividends − $1,000 exempt.
        assert_eq!(got.taxable(), Amount::from_dollars(2_450));
    }

    /// A feed that names no box: every row is the "fake" provider's.
    fn untyped(_: &str) -> bool {
        false
    }

    /// The feed that names each distribution's box is the "typed" one.
    fn typed(provider: &str) -> bool {
        provider == "typed"
    }

    /// A fund paying every box: box 1a is half U.S.-obligation interest,
    /// box 12 a tenth Massachusetts obligations, and its mix weighs them by
    /// 30% box 1a and 50% box 12 (a 20% whole-distribution share).
    fn mixed_catalog() -> Vec<FundEntry> {
        use crate::estimate::fund_catalog::{CharacterMix, StateData};
        vec![FundEntry {
            symbol: "MIXX",
            name: "Test Fund",
            mix: CharacterMix {
                ordinary: 300_000,
                qualified: 0,
                exempt: 500_000,
                roc: 0,
                capital_gain: 200_000,
            },
            indicative_yield: Rate::from_millionths(40_000),
            as_of: "2025-12-31",
            yield_as_of: "2026-01-31",
            source: "https://example.com/test-fund",
            note: None,
            state: StateData {
                us_government: 500_000,
                exempt_by_state: &[("MA", 100_000)],
                ..StateData::NONE
            },
        }]
    }

    /// A feed that names the boxes has the issuer's shares applied to the
    /// dollars of the box each is a share of: the U.S.-obligation share to
    /// box 1a (§ 2(a)(2)(A); short-term capital-gain distributions are box
    /// 1a), the Massachusetts share to box 12 (§ 2(a)(2)(I)); box 2a and box
    /// 3 lose nothing (MA Form 1 instructions, Schedule B line 6a). A
    /// symbol-less exempt row (a bond held directly) counts in full, and
    /// another feed's rows of the same fund keep the whole-distribution
    /// share.
    #[test]
    fn a_feed_naming_the_boxes_has_its_exempt_share_read_box_by_box() {
        let w = move_window(2026, "move-a", "2026-04-01", "MA", "NH")
            .unwrap()
            .unwrap();
        let paid = |provider: &str, kind, amount, symbol: Option<&str>| {
            let mut r = row("2026-03-02", kind, amount);
            r.provider = provider.into();
            r.symbol = symbol.map(str::to_string);
            r
        };
        let rows = [
            paid("typed", IncomeKind::Dividend, 1_000, Some("MIXX")),
            paid("typed", IncomeKind::CapitalGainShort, 200, Some("MIXX")),
            paid("typed", IncomeKind::TaxExemptInterest, 3_000, Some("MIXX")),
            paid("typed", IncomeKind::CapitalGainLong, 600, Some("MIXX")),
            paid("typed", IncomeKind::ReturnOfCapital, 400, Some("MIXX")),
            paid("typed", IncomeKind::TaxExemptInterest, 250, None),
            paid("fake", IncomeKind::Dividend, 500, Some("MIXX")),
        ];
        let got = income_in_window(&rows, &w, &mixed_catalog(), &typed).unwrap();
        let share = |paid: i64, exempt: i64, basis| ExemptShare {
            symbol: "MIXX".into(),
            paid: Amount::from_dollars(paid),
            exempt: Amount::from_dollars(exempt),
            basis,
        };
        assert_eq!(
            got.exempt_shares,
            vec![
                // 10% of the 3,000 box 12 rows.
                share(3_000, 300, ExemptBasis::Box12),
                // 50% of the 1,200 box 1a rows.
                share(1_200, 600, ExemptBasis::Box1a),
                // The other feed's 500: 20% of its whole distribution.
                share(500, 100, ExemptBasis::Whole),
            ]
        );
        assert_eq!(got.exempt, Amount::from_dollars(1_000));
        // Box 1a 1,700 + box 2a 600 + box 12 3,250 − 1,000 exempt.
        assert_eq!(got.taxable(), Amount::from_dollars(4_550));
        assert_eq!(got.part_a(), Amount::from_dollars(3_950));

        // The same rows from a feed that names no box keep today's reading:
        // 20% of the fund's 5,700 whole distribution.
        let got = income_in_window(&rows, &w, &mixed_catalog(), &untyped).unwrap();
        assert_eq!(
            got.exempt_shares,
            vec![share(5_700, 1_140, ExemptBasis::Whole)]
        );
        assert_eq!(got.taxable(), Amount::from_dollars(4_410));
    }

    /// Two synthetic muni funds paying capital gain dividends: one whose
    /// notice attributes 40% of box 2a to gain on Massachusetts obligations,
    /// one whose share the catalog does not know.
    fn muni_gain_catalog() -> Vec<FundEntry> {
        use crate::estimate::fund_catalog::{CharacterMix, MuniGains, StateData};
        let entry = |symbol, muni_gains| FundEntry {
            symbol,
            name: "Test Fund",
            mix: CharacterMix {
                ordinary: 0,
                qualified: 0,
                exempt: 800_000,
                roc: 0,
                capital_gain: 200_000,
            },
            indicative_yield: Rate::from_millionths(30_000),
            as_of: "2025-12-31",
            yield_as_of: "2026-01-31",
            source: "https://example.com/test-fund",
            note: None,
            state: StateData {
                exempt_by_state: &[("MA", 900_000)],
                muni_gains,
                ..StateData::NONE
            },
        };
        vec![
            entry(
                "MAGX",
                MuniGains::Notice {
                    by_state: &[("MA", 400_000)],
                    source: "https://example.com/test-fund",
                },
            ),
            entry("UNKX", MuniGains::Unknown),
        ]
    }

    /// § 2(a)(2)(J): the part of a fund's capital gain dividends its notice
    /// attributes to gain on Massachusetts obligations leaves the box 2a
    /// rows of a feed that names the boxes, and the Part C figure with
    /// them, never the Part A one. A share the catalog does not know is
    /// named and counts in full; a known share on a feed that names no box
    /// is named too, since its rows are not read as box 2a.
    #[test]
    fn a_feed_naming_the_boxes_has_the_ma_obligation_gain_share_taken_out() {
        let w = move_window(2026, "move-a", "2026-04-01", "MA", "NH")
            .unwrap()
            .unwrap();
        let paid = |provider: &str, kind, amount, symbol: &str| {
            let mut r = row("2026-03-02", kind, amount);
            r.provider = provider.into();
            r.symbol = Some(symbol.into());
            r
        };
        let rows = [
            paid("typed", IncomeKind::TaxExemptInterest, 1_000, "MAGX"),
            paid("typed", IncomeKind::CapitalGainLong, 500, "MAGX"),
            paid("typed", IncomeKind::CapitalGainLong, 300, "UNKX"),
        ];
        let got = income_in_window(&rows, &w, &muni_gain_catalog(), &typed).unwrap();
        // 90% of the 1,000 box 12; 40% of the 500 box 2a.
        assert_eq!(got.exempt, Amount::from_dollars(900));
        assert_eq!(got.capital_gain_exempt, Amount::from_dollars(200));
        assert!(got.exempt_shares.contains(&ExemptShare {
            symbol: "MAGX".into(),
            paid: Amount::from_dollars(500),
            exempt: Amount::from_dollars(200),
            basis: ExemptBasis::Box2a,
        }));
        assert_eq!(got.part_a(), Amount::from_dollars(100));
        // 500 − 200 + UNKX's 300 in full.
        assert_eq!(got.part_c(), Amount::from_dollars(600));
        assert_eq!(got.taxable(), Amount::from_dollars(700));
        assert_eq!(
            got.gain_shares_unread,
            vec![GainShareUnread {
                symbol: "UNKX".into(),
                paid: Amount::from_dollars(300),
                reason: UnreadReason::Unknown,
            }]
        );

        // A feed that names no box: the known share is not read, and both
        // funds' box 2a dollars count in full, each named with its reason.
        let got = income_in_window(&rows, &w, &muni_gain_catalog(), &untyped).unwrap();
        assert_eq!(got.capital_gain_exempt, Amount::ZERO);
        assert_eq!(got.part_c(), Amount::from_dollars(800));
        assert_eq!(
            got.gain_shares_unread
                .iter()
                .map(|u| (u.symbol.as_str(), u.reason))
                .collect::<Vec<_>>(),
            vec![
                ("MAGX", UnreadReason::UntypedFeed),
                ("UNKX", UnreadReason::Unknown)
            ]
        );
    }

    /// The whole-distribution share is a share of box 1a and box 12 money:
    /// a feed that names a fund's long-term distribution by its wording keeps
    /// the fund's exempt dollars within its other distributions.
    #[test]
    fn the_whole_distribution_share_never_exceeds_the_box_1a_and_12_dollars() {
        let w = move_window(2026, "move-a", "2026-04-01", "MA", "NH")
            .unwrap()
            .unwrap();
        let held = |kind, amount| {
            let mut r = row("2026-03-02", kind, amount);
            r.symbol = Some("TRSX".into());
            r
        };
        let rows = [
            held(IncomeKind::Dividend, 100),
            held(IncomeKind::CapitalGainLong, 900),
        ];
        let got = income_in_window(&rows, &w, &state_catalog(), &untyped).unwrap();
        // 90% of the 1,000 would be 900; only the 100 of box 1a can be
        // U.S.-obligation interest.
        assert_eq!(got.exempt, Amount::from_dollars(100));
        assert_eq!(got.part_a(), Amount::ZERO);
        assert_eq!(got.taxable(), Amount::from_dollars(900));
    }

    /// A feed classing distributions by wording, naming no box vocabulary:
    /// the short-term one is a dividend, the long-term one rides in the
    /// figure at the same 5%, the federally exempt interest counts but for
    /// the catalog fund's MA share (§ 2(a)(1)(A), (I)), and the return of
    /// capital counts nowhere. The MA share applies to the fund's whole
    /// distribution, as with a feed that files it all as a dividend.
    #[test]
    fn the_window_counts_fund_distributions_by_their_ma_character() {
        let w = move_window(2026, "move-a", "2026-04-01", "MA", "NH")
            .unwrap()
            .unwrap();
        let held = |kind, amount, symbol: &str| {
            let mut r = row("2026-03-02", kind, amount);
            r.symbol = Some(symbol.into());
            r
        };
        let rows = [
            held(IncomeKind::TaxExemptInterest, 2_000, "MUNX"),
            held(IncomeKind::CapitalGainLong, 300, "STKX"),
            held(IncomeKind::CapitalGainShort, 70, "STKX"),
            held(IncomeKind::ReturnOfCapital, 500, "STKX"),
            // After the move: outside the window.
            {
                let mut r = held(IncomeKind::TaxExemptInterest, 9_000, "MUNX");
                r.date = "2026-06-01".into();
                r
            },
        ];
        let got = income_in_window(&rows, &w, &state_catalog(), &untyped).unwrap();
        assert_eq!(got.dividends, Amount::from_dollars(70));
        assert_eq!(got.capital_gain_distributions, Amount::from_dollars(300));
        assert_eq!(got.tax_exempt_interest, Amount::from_dollars(2_000));
        // MUNX: 5% of $2,000 is Massachusetts muni interest.
        assert_eq!(got.exempt, Amount::from_dollars(100));
        // STKX's whole distribution (return of capital in it) is uncataloged.
        assert_eq!(got.uncataloged, (1, Amount::from_dollars(870)));
        // $70 + $300 + $2,000 − $100.
        assert_eq!(got.taxable(), Amount::from_dollars(2_270));

        // The same MUNX dollars filed as a dividend reach the same figure.
        let lumped = [held(IncomeKind::Dividend, 2_000, "MUNX")];
        let got = income_in_window(&lumped, &w, &state_catalog(), &untyped).unwrap();
        assert_eq!(got.taxable(), Amount::from_dollars(1_900));
    }

    #[test]
    fn the_distribution_rate_is_five_percent_plus_the_surtax_when_it_binds() {
        let p = ma_params();
        let (rate, source) = distribution_rate(&p, false, 2026);
        assert_eq!(rate, Rate::from_millionths(50_000));
        assert!(
            source.contains("5%") && source.contains("TY2026"),
            "{source}"
        );
        let (rate, source) = distribution_rate(&p, true, 2026);
        assert_eq!(rate, Rate::from_millionths(90_000));
        assert!(source.contains("4% surtax"), "{source}");
    }

    #[test]
    fn a_net_loss_class_keeps_its_sign_and_says_where_it_goes() {
        let (v, note) = class_net(Amount::from_dollars(-50), "short-term gain");
        assert_eq!(v, Amount::from_dollars(-50));
        let note = note.unwrap();
        assert!(
            note.contains("$50.00") && note.contains("§ 2(c)(2)"),
            "{note}"
        );
        assert_eq!(
            class_net(Amount::from_dollars(50), "short-term gain"),
            (Amount::from_dollars(50), None)
        );
    }

    fn d(dollars: i64) -> Amount {
        Amount::from_dollars(dollars)
    }

    /// `net_capital` on whole dollars, with the $2,000 limit.
    fn net(interest: i64, short: i64, long: i64, short_in: i64, long_in: i64) -> NetCapital {
        net_capital(
            d(interest),
            d(short),
            d(long),
            d(short_in),
            d(long_in),
            d(2_000),
        )
    }

    /// TIR 02-21's own example: $10,000 of dividends, a $1,000 net
    /// short-term loss and a $4,000 net long-term loss. $1,000 of each
    /// reduces the dividends, the two together at the $2,000 limit, and
    /// $3,000 of long-term loss carries forward.
    #[test]
    fn the_tir_02_21_example_deducts_two_thousand_and_carries_three() {
        let n = net(10_000, -1_000, -4_000, 0, 0);
        assert_eq!(n.short_term_against_interest, d(1_000));
        assert_eq!(n.long_term_against_interest, d(1_000));
        assert_eq!(n.interest_dividends, d(8_000));
        assert_eq!((n.short_term, n.long_term), (Amount::ZERO, Amount::ZERO));
        assert_eq!(n.short_term_carryforward_to_next_year, Amount::ZERO);
        assert_eq!(n.long_term_carryforward_to_next_year, d(3_000));
        let note = n.note().unwrap();
        assert!(
            note.contains("$3000.00 long-term (Schedule D line 23)")
                && note.contains("whole $2000.00"),
            "{note}"
        );
    }

    /// Schedule B lines 20-23: a short-term loss reduces interest and
    /// dividends up to the limit (or the interest and dividends, if less),
    /// then long-term gains; only what is left carries forward.
    #[test]
    fn a_short_term_loss_goes_to_interest_then_long_term_gains_then_forward() {
        let n = net(10_000, -3_000, 5_000, 0, 0);
        assert_eq!(n.short_term_against_interest, d(2_000));
        assert_eq!(n.short_term_against_long_term, d(1_000));
        assert_eq!((n.interest_dividends, n.long_term), (d(8_000), d(4_000)));
        assert_eq!(n.short_term_carryforward_to_next_year, Amount::ZERO);

        // Interest and dividends below the limit cap the offset at
        // themselves (line 20: the smaller of line 9 or line 19c).
        let n = net(500, -3_000, 1_000, 0, 0);
        assert_eq!(n.short_term_against_interest, d(500));
        assert_eq!(n.short_term_against_long_term, d(1_000));
        assert_eq!(n.short_term_carryforward_to_next_year, d(1_500));
        assert_eq!(
            (n.interest_dividends, n.long_term, n.short_term),
            (Amount::ZERO, Amount::ZERO, Amount::ZERO)
        );
    }

    /// Schedule B lines 25 and 32: a long-term loss reduces short-term
    /// gains in full first, then interest and dividends within the limit.
    #[test]
    fn a_long_term_loss_goes_to_short_term_gains_then_interest_then_forward() {
        let n = net(10_000, 1_500, -5_000, 0, 0);
        assert_eq!(n.long_term_against_short_term, d(1_500));
        assert_eq!(n.long_term_against_interest, d(2_000));
        assert_eq!(n.long_term_carryforward_to_next_year, d(1_500));
        assert_eq!(
            (n.short_term, n.interest_dividends),
            (Amount::ZERO, d(8_000))
        );

        // A short-term gain larger than the loss absorbs it whole.
        let n = net(10_000, 6_000, -5_000, 0, 0);
        assert_eq!(n.long_term_against_short_term, d(5_000));
        assert_eq!(
            (
                n.short_term,
                n.interest_dividends,
                n.long_term_carryforward_to_next_year
            ),
            (d(1_000), d(10_000), Amount::ZERO)
        );
    }

    /// Both losses draw on ONE $2,000 against interest and dividends
    /// (§ 2(c)(4): "an aggregate amount"), in the statute's order: the
    /// short-term loss first (§ 2(c)(2)(a), Schedule B line 20), the
    /// long-term loss from what is left (§ 2(c)(2)(b), the Schedule B line
    /// 32 worksheet: line 4 = the lesser of interest and dividends or
    /// $2,000, less line 20). Each sharing case also states what a
    /// regression giving each class its own $2,000 would reach, and asserts
    /// the expected split differs from it.
    #[test]
    fn both_losses_share_one_limit_against_interest_in_the_statute_order() {
        struct Case {
            what: &'static str,
            interest: i64,
            short: i64,
            long: i64,
            short_against_interest: i64,
            long_against_short: i64,
            long_against_interest: i64,
            short_carry: i64,
            long_carry: i64,
            /// Both losses reach interest and dividends, so the shared
            /// limit decides the split.
            shares_the_limit: bool,
        }
        let cases = [
            Case {
                what: "a short-term loss that takes the whole $2,000 leaves none for the \
                       long-term one",
                interest: 10_000,
                short: -2_500,
                long: -1_000,
                short_against_interest: 2_000,
                long_against_short: 0,
                long_against_interest: 0,
                short_carry: 500,
                long_carry: 1_000,
                shares_the_limit: true,
            },
            Case {
                what: "interest and dividends of 1,500 cap the room: the short-term loss takes \
                       1,000 (line 20), the worksheet leaves 1,500 - 1,000 = 500 for the \
                       long-term loss (line 32), and 500 of it carries",
                interest: 1_500,
                short: -1_000,
                long: -1_000,
                short_against_interest: 1_000,
                long_against_short: 0,
                long_against_interest: 500,
                short_carry: 0,
                long_carry: 500,
                shares_the_limit: true,
            },
            Case {
                what: "both losses, interest and dividends below $2,000: 700 short-term, then \
                       500 long-term of the 1,200, and 400 long-term carries",
                interest: 1_200,
                short: -700,
                long: -900,
                short_against_interest: 700,
                long_against_short: 0,
                long_against_interest: 500,
                short_carry: 0,
                long_carry: 400,
                shares_the_limit: true,
            },
            Case {
                what: "a short-term loss above interest and dividends below $2,000 uses all \
                       of them; the long-term loss gets none and carries whole",
                interest: 600,
                short: -1_000,
                long: -500,
                short_against_interest: 600,
                long_against_short: 0,
                long_against_interest: 0,
                short_carry: 400,
                long_carry: 500,
                shares_the_limit: true,
            },
            // Only the long-term class is a loss here, so a per-class limit
            // cannot change the result. The case guards the order instead:
            // the short-term gain absorbs the loss first and without a limit
            // (line 25), and only the rest reaches interest and dividends.
            // Interest first would take 800 and leave 200 of short-term gain.
            Case {
                what: "a long-term loss meets a positive short-term gain before interest and \
                       dividends",
                interest: 800,
                short: 300,
                long: -900,
                short_against_interest: 0,
                long_against_short: 300,
                long_against_interest: 600,
                short_carry: 0,
                long_carry: 0,
                shares_the_limit: false,
            },
        ];
        for c in cases {
            let n = net(c.interest, c.short, c.long, 0, 0);
            let got = (
                n.short_term_against_interest,
                n.long_term_against_short_term,
                n.long_term_against_interest,
                n.short_term_carryforward_to_next_year,
                n.long_term_carryforward_to_next_year,
            );
            let want = (
                d(c.short_against_interest),
                d(c.long_against_short),
                d(c.long_against_interest),
                d(c.short_carry),
                d(c.long_carry),
            );
            assert_eq!(got, want, "{}", c.what);
            assert_eq!(
                n.interest_dividends,
                d(c.interest - c.short_against_interest - c.long_against_interest),
                "{}",
                c.what
            );
            assert!(!n.interest_dividends.is_negative(), "{}", c.what);
            // What a long-term offset with its own $2,000 would take.
            let long_left = (-c.long).max(0) - c.long_against_short;
            let own_limit = long_left.min(c.interest.min(2_000));
            if c.shares_the_limit {
                assert_ne!(
                    own_limit, c.long_against_interest,
                    "{}: the case would not catch a per-class limit",
                    c.what
                );
            } else {
                assert_eq!(own_limit, c.long_against_interest, "{}", c.what);
            }
        }
    }

    /// The prior year's carryforwards (Schedule B line 18, Schedule D
    /// line 8) enter each class's net, and each class keeps its own.
    #[test]
    fn carryforwards_in_enter_their_own_class() {
        let n = net(100, 0, 3_000, 800, 1_000);
        assert_eq!((n.short_term_net, n.long_term_net), (d(-800), d(2_000)));
        assert_eq!(n.short_term_against_interest, d(100));
        assert_eq!(n.short_term_against_long_term, d(700));
        assert_eq!(n.long_term, d(1_300));
        assert_eq!(
            (
                n.short_term_carryforward_to_next_year,
                n.long_term_carryforward_to_next_year
            ),
            (Amount::ZERO, Amount::ZERO)
        );
        let note = n.note().unwrap();
        assert!(
            note.contains("$800.00 short-term carryforward in it (Schedule B line 18)")
                && note.contains("Nothing is left to carry forward"),
            "{note}"
        );
        // A gain year with no carryforward in has nothing to say.
        assert_eq!(net(100, 50, 70, 0, 0).note(), None);
    }

    /// The offsets reach Part A interest and dividends only: wages (Part B)
    /// never absorb a capital loss (§ 2(c)(4)), so with no interest and
    /// dividends the whole loss carries forward.
    #[test]
    fn a_capital_loss_never_reaches_wages() {
        let mut ma = base();
        ma.long_term_gains = d(-5_000);
        ma.short_term_gains = d(-700);
        let e = analyze(FilingStatus::Mfj, &ma, &ma_params(), 2026);
        assert_eq!(e.flat_income, d(100_000));
        assert_eq!(e.short_term, Amount::ZERO);
        assert_eq!(e.capital.short_term_carryforward_to_next_year, d(700));
        assert_eq!(e.capital.long_term_carryforward_to_next_year, d(5_000));
        assert!(e.warnings.iter().any(|w| w.code == "ma_capital_loss"));
    }

    /// Through the layer: a part-year resident's window losses count in
    /// full (Form 1-NR/PY excludes only what was realized while domiciled
    /// elsewhere, lines 19b and 10b), and the $2,000 limit is not
    /// prorated by the residency days.
    #[test]
    fn the_layer_taxes_interest_and_gains_after_the_losses() {
        let mut ma = base();
        ma.resident_days = 120;
        ma.interest_dividends = d(10_000);
        ma.short_term_gains = d(-1_000);
        ma.long_term_gains = d(-4_000);
        let e = analyze(FilingStatus::Mfj, &ma, &ma_params(), 2026);
        assert_eq!(e.flat_income, d(108_000));
        assert_eq!(e.capital.offset_limit, d(2_000));
        assert_eq!(e.capital.long_term_carryforward_to_next_year, d(3_000));
        let w = e
            .warnings
            .iter()
            .find(|w| w.code == "ma_capital_loss")
            .expect("the ordering is named");
        assert!(w.message.contains("Schedule B line 32"), "{}", w.message);
        // Without a loss the layer is what it was.
        let plain = analyze(FilingStatus::Mfj, &base(), &ma_params(), 2026);
        assert_eq!(plain.capital.interest_dividends, Amount::ZERO);
        assert!(!plain.warnings.iter().any(|w| w.code == "ma_capital_loss"));
    }
}
