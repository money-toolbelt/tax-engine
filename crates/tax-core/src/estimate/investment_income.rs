//! Investment-income summing — the pure judgment behind the `interest`,
//! `ordinary_dividends`, `capital_gain_distributions`, `tax_exempt_interest`,
//! `foreign_tax_paid`, `backup_withholding` and `retirement_withholding`
//! fills, and the state tax withheld the MA part-year layer reads.
//!
//! The income capture (`crate::income`) stores each provider's dividend and
//! interest feeds verbatim; its reader turns them into the typed
//! [`IncomeRow`]s here, and THIS module decides what they mean for the two
//! scenario figures. The hard rule mirrors the realized engine's: **income is
//! summed completely or not at all.** A row that cannot be classified
//! (a provider's combined dividend-or-interest feed with an unrecognized
//! description) refuses the whole summation with the row named — landing a
//! household income figure around an unclassified row would silently misstate
//! whichever class the row belonged to.
//!
//! Judgments this module owns:
//! - **Reinvested dividends count.** A dividend swept straight into shares is
//!   constructively received (taxable when paid), so `state: "reinvested"`
//!   rows sum like cash ones.
//! - **Sign follows direction.** An interest debit (a correction/clawback)
//!   subtracts; the total may legitimately dip.
//! - **Dividends fill as ALL-ORDINARY.** Whether a dividend is *qualified*
//!   (1099-DIV box 1b) depends on year-end holding-period facts no mid-year
//!   feed carries, so `qualified_dividends` is never derived here — the
//!   conservative all-ordinary reading taxes dividends at ordinary rates
//!   until the 1099 says otherwise. The caveat rides the analysis for every
//!   surface to quote.
//! - **The account decides before the class does.** Each row carries its
//!   account's [`AccountTax`] status, and this module applies the policy's
//!   [`Treatment`]: a taxable row sums by class; a sheltered row (a dividend
//!   inside an IRA is taxed, if at all, on distribution) counts in NEITHER
//!   figure and its total is named in a note; a refused row (a
//!   `NotHousehold` or `Unstamped` account) refuses the summation with the
//!   policy's reason — whose return it lands on is the owner's decision. A
//!   row from a provider that does not stamp account status (`Unreported`)
//!   sums as taxable, and the providers are named in a note.
//! - **Withholding is never netted.** A dividend row carrying nonzero
//!   withholding still counts at its GROSS amount — income and payments are
//!   different ledgers. Withholding a feed files as a row of its own (fid's
//!   `TAX_WITHHOLDING`) lands by its 1099 box: foreign tax paid (1099-DIV
//!   box 7, 1099-INT box 6) is `foreign_tax_paid`, the raw material of the
//!   foreign tax credit, and federal income tax withheld (box 4, backup
//!   withholding) is `backup_withholding`, a payment. State tax withheld
//!   (1099-DIV box 16, 1099-INT box 17) is in no federal figure: it is
//!   summed by the state each row names ([`StateWithheld`]), for the MA
//!   part-year layer to count the part named MA. Tax withheld at the
//!   nonresident rate is counted and named, in no figure. Withholding a
//!   feed carries on a dividend row (rhd's `withholding`, alp's DIVNRA)
//!   says no box, so it is named in a note, in no figure.
//! - **Inside a retirement account, only a distribution's withholding is
//!   the owner's.** Tax a fund paid inside an IRA (foreign tax) is not the
//!   owner's to credit: the account is the shareholder. Federal income tax
//!   withheld there is a distribution's (an IRA is exempt from backup
//!   withholding, § 3406(g)(1)(A) and § 6049(b)(4)(B)): withholding under
//!   § 3405, Form 1099-R box 4, a payment like the W-2's (§ 3405(f)(1),
//!   § 31(a)). It is `retirement_withholding`. State tax withheld there is
//!   the distribution's 1099-R box 14, summed by state with the rest.
//! - **Interest is projected to the full year; dividends are not.** A
//!   mid-year sum is not the annual figure the scenario's `interest` means.
//!   [`project_interest`] annualizes each provider's posted interest over
//!   the days through its latest posting, holds a stream that stopped
//!   paying at its YTD, and is exact once the year closes. A provider's own
//!   YTD total (`sfi interest ytd`) cross-checks the rows and floors the
//!   projection. Dividends stay at their posted sum: they pay in lumps, so
//!   a run rate would misstate them. So do the fund distributions below.
//! - **A fund distribution lands by its 1099-DIV box.** A long-term
//!   capital-gain distribution is box 2a: long-term capital gain at the
//!   capital-gain rates (Schedule D line 13) and net investment income,
//!   never a dividend. A short-term one is reported by the fund inside box
//!   1a, so it adds to `ordinary_dividends` and is never qualified.
//!   Tax-exempt interest (1099-DIV box 12, 1099-INT box 8) is 1040 line 2a:
//!   in no taxable figure and not net investment income, carried as its own
//!   figure with its dated rows, since a state may tax another state's
//!   municipal interest. A return of capital (box 3) is not income: it
//!   lowers the shares' basis. It is counted and named, and no lot basis
//!   moves here, because the broker's cost basis is its own and may already
//!   reflect it.

use super::account_tax::{AccountTax, RefuseReason, Treatment};
use super::amount::Amount;

/// The all-ordinary premise every dividend summation states. A named
/// constant so the true-up layer, which replaces the premise, can leave it
/// out of its own notes without matching on prose.
pub const ALL_ORDINARY_NOTE: &str = "dividends fill as ALL-ORDINARY: whether a dividend is \
     qualified (1099-DIV box 1b) is a year-end holding-period fact no mid-year feed carries, \
     so the conservative reading taxes them at ordinary rates until the 1099 says otherwise \
     (`tax holdings true-up` lands the forms' figures)";

/// One typed income row, already exact — the capture reader owns provider
/// payload shapes; this module never sees JSON.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IncomeRow {
    /// The provider CLI the row came from (for refusal messages).
    pub provider: String,
    /// ISO date (or datetime) the row posted — reporting only, not judged.
    pub date: String,
    /// The paying symbol, when the feed carries one (dividends do; account
    /// interest doesn't).
    pub symbol: Option<String>,
    pub kind: IncomeKind,
    /// Signed amount: credits positive, corrections negative.
    pub amount: Amount,
    /// Tax withheld at source on this row (backup or nonresident
    /// withholding), when the feed reports it. Zero otherwise.
    pub withholding: Amount,
    /// The paying account's tax status — `Unreported` for a provider that
    /// does not stamp its rows. Orthogonal to `kind`: the reader states the
    /// class it read, and [`sum`] applies the account treatment.
    pub account: AccountTax,
}

/// What a row IS — decided by the capture reader from the feed it came from
/// (a dividends feed's rows are dividends) or the row's own description (a
/// combined feed). `Unclassified` carries the evidence for the refusal.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum IncomeKind {
    Dividend,
    Interest,
    /// A fund's long-term capital-gain distribution: 1099-DIV box 2a.
    CapitalGainLong,
    /// A fund's short-term capital-gain distribution, which the fund reports
    /// as an ordinary dividend in 1099-DIV box 1a.
    CapitalGainShort,
    /// Tax-exempt interest: 1099-DIV box 12 (a fund's exempt-interest
    /// dividends) or 1099-INT box 8.
    TaxExemptInterest,
    /// A nondividend distribution, 1099-DIV box 3: not income.
    ReturnOfCapital,
    /// Foreign tax paid at source on a distribution: 1099-DIV box 7,
    /// 1099-INT box 6. The row's `amount` is the tax, positive when paid
    /// and negative when refunded.
    ForeignTax,
    /// Federal income tax withheld from a payment, backup withholding
    /// (§ 3406): 1099-DIV box 4, 1099-INT box 4. `amount` is the tax.
    BackupWithholding,
    /// State income tax withheld: 1099-DIV box 16, 1099-INT box 17 (inside
    /// a retirement account, a distribution's 1099-R box 14). `amount` is
    /// the tax. Carries the state the row's wording names, as its USPS code
    /// (`crate::brokerage::named_state`), `None` when it names none.
    StateWithholding(Option<String>),
    /// Tax withheld at the nonresident-alien rate (chapter 3, reported on
    /// Form 1042-S, not a 1099). `amount` is the tax.
    NonresidentWithholding,
    /// A row the reader could not place in any class — a combined feed's
    /// unrecognized description, or a typed feed's subtype this reader does
    /// not classify (a capital-gain distribution whose term the feed does
    /// not state). The evidence rides along so the refusal names what it
    /// saw.
    Unclassified(String),
}

/// The summed household investment income, plus the caveats every surface
/// quotes verbatim.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InvestmentIncome {
    pub interest: Amount,
    /// 1099-DIV box 1a: the dividends, and the short-term capital-gain
    /// distributions a fund reports inside it.
    pub ordinary_dividends: Amount,
    /// The short-term capital-gain distributions inside
    /// `ordinary_dividends`: ordinary, never qualified.
    pub short_term_capital_gain_distributions: Amount,
    /// 1099-DIV box 2a: long-term capital-gain distributions (Schedule D
    /// line 13).
    pub capital_gain_distributions: Amount,
    /// 1040 line 2a: tax-exempt interest (1099-DIV box 12, 1099-INT box 8).
    pub tax_exempt_interest: Amount,
    /// 1099-DIV box 3: returns of capital, which are not income.
    pub return_of_capital: Amount,
    /// 1099-DIV box 7 / 1099-INT box 6: foreign tax paid at source, the
    /// raw material of the foreign tax credit (Schedule 3 line 1).
    pub foreign_tax_paid: Amount,
    /// 1099-DIV / 1099-INT box 4: federal income tax withheld (backup
    /// withholding), a payment (1040 line 25b).
    pub backup_withholding: Amount,
    /// 1099-DIV box 16 / 1099-INT box 17: state income tax withheld, a
    /// payment toward a state return. In no federal figure.
    pub state_withholding: Amount,
    /// Federal income tax withheld inside retirement accounts: a
    /// distribution's withholding (§ 3405; Form 1099-R box 4), a payment
    /// (1040 line 25b).
    pub retirement_withholding: Amount,
    /// Every state tax withheld (the taxable accounts' boxes 16 and 17 and
    /// the retirement accounts' 1099-R box 14), summed by the state each
    /// row names and by form, in first-seen order.
    pub state_withheld: Vec<StateWithheld>,
    /// Per-symbol box 1a totals (largest first) — the raw material of the
    /// holdings view's realized-yield join. Interest rows carry no symbol
    /// and are not in here.
    pub dividends_by_symbol: Vec<(String, Amount)>,
    /// Per-symbol totals of every distribution (box 1a, 2a, 12 and 3 rows),
    /// largest first: the whole distribution dollar a fund's catalog shares
    /// are fractions of (`fund_catalog::CharacterMix`, whose parts sum to
    /// it). A feed that files every distribution as a dividend gives the
    /// same totals as `dividends_by_symbol`.
    pub distributions_by_symbol: Vec<(String, Amount)>,
    /// Engine-owned caveats (the all-ordinary reading; any withholding seen).
    pub notes: Vec<String>,
    /// The interest rows `interest` sums — the account policy already
    /// applied. Private, so only [`sum`] builds it: [`project_interest`]
    /// reads these rows and can never apply its own copy of the policy.
    taxable_interest: Vec<IncomeRow>,
    /// The rows `tax_exempt_interest` sums, the account policy applied.
    tax_exempt_rows: Vec<IncomeRow>,
    /// The rows `capital_gain_distributions` sums, the account policy
    /// applied.
    capital_gain_rows: Vec<IncomeRow>,
}

/// State income tax withheld on one state's rows of one form: the input
/// the MA part-year layer counts when `state` is MA.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StateWithheld {
    /// The USPS code the rows' wording names; `None` when they name none.
    pub state: Option<String>,
    /// Withheld inside a retirement account: a distribution's 1099-R box 14,
    /// not a 1099-DIV or 1099-INT.
    pub retirement: bool,
    pub amount: Amount,
}

impl StateWithheld {
    /// The form and box the tax is reported in.
    pub fn form(&self) -> &'static str {
        if self.retirement {
            "1099-R box 14"
        } else {
            "1099-DIV box 16, 1099-INT box 17"
        }
    }
}

/// Add a state row to its (state, form) total.
pub(crate) fn add_state(
    totals: &mut Vec<StateWithheld>,
    state: &Option<String>,
    retirement: bool,
    amount: Amount,
) {
    match totals
        .iter_mut()
        .find(|t| &t.state == state && t.retirement == retirement)
    {
        Some(t) => t.amount += amount,
        None => totals.push(StateWithheld {
            state: state.clone(),
            retirement,
            amount,
        }),
    }
}

/// The state tax withheld, one clause per state and form ("$5.00 named MA
/// (1099-R box 14)", "$0.40 naming no state (1099-DIV box 16, 1099-INT box
/// 17)").
pub fn describe_state_withheld(totals: &[StateWithheld]) -> String {
    totals
        .iter()
        .filter(|t| !t.amount.is_zero())
        .map(|t| match &t.state {
            Some(state) => format!("{} named {state} ({})", t.amount.money(), t.form()),
            None => format!("{} naming no state ({})", t.amount.money(), t.form()),
        })
        .collect::<Vec<_>>()
        .join("; ")
}

impl InvestmentIncome {
    /// The interest rows [`sum`] counted in `interest`.
    pub fn taxable_interest(&self) -> &[IncomeRow] {
        &self.taxable_interest
    }

    /// The dated rows [`sum`] counted in `tax_exempt_interest`.
    pub fn tax_exempt_rows(&self) -> &[IncomeRow] {
        &self.tax_exempt_rows
    }

    /// The dated rows [`sum`] counted in `capital_gain_distributions`.
    pub fn capital_gain_rows(&self) -> &[IncomeRow] {
        &self.capital_gain_rows
    }
}

impl IncomeKind {
    /// Tax withheld from a payment, not a payment received: its row's
    /// `amount` is the tax.
    pub fn is_tax_withheld(&self) -> bool {
        matches!(
            self,
            IncomeKind::ForeignTax
                | IncomeKind::BackupWithholding
                | IncomeKind::StateWithholding(_)
                | IncomeKind::NonresidentWithholding
        )
    }
}

/// Add `amount` to `symbol`'s total in a per-symbol rollup.
fn roll_up(rollup: &mut Vec<(String, Amount)>, symbol: &str, amount: Amount) {
    match rollup.iter_mut().find(|(s, _)| s == symbol) {
        Some((_, total)) => *total += amount,
        None => rollup.push((symbol.to_string(), amount)),
    }
}

/// Split off the rows the account policy refuses, each with its reason — for
/// a consumer whose consequence for an undecided account is to set it aside
/// (the holdings view) rather than refuse. [`sum`] itself still refuses them.
pub fn set_aside_refused(rows: &[IncomeRow]) -> (Vec<IncomeRow>, Vec<(IncomeRow, RefuseReason)>) {
    let mut kept = Vec::new();
    let mut refused = Vec::new();
    for row in rows {
        match row.account.treatment() {
            Treatment::Refuse(reason) => refused.push((row.clone(), reason)),
            Treatment::Taxable
            | Treatment::AssumedTaxable
            | Treatment::Sheltered
            | Treatment::Education => kept.push(row.clone()),
        }
    }
    (kept, refused)
}

/// Sum the rows, complete-or-refuse. `Err` carries every refusal (each is a
/// separate fix), never just the first.
pub fn sum(rows: &[IncomeRow]) -> Result<InvestmentIncome, Vec<String>> {
    let mut refusals: Vec<String> = Vec::new();
    let mut interest = Amount::ZERO;
    let mut taxable_interest: Vec<IncomeRow> = Vec::new();
    let mut dividends = Amount::ZERO;
    let mut short_term_distributions = Amount::ZERO;
    let mut long_term_distributions = Amount::ZERO;
    let mut tax_exempt = Amount::ZERO;
    let mut tax_exempt_rows: Vec<IncomeRow> = Vec::new();
    let mut capital_gain_rows: Vec<IncomeRow> = Vec::new();
    let mut return_of_capital = Amount::ZERO;
    let mut foreign_tax = Amount::ZERO;
    let mut backup = Amount::ZERO;
    let mut state_withheld = Amount::ZERO;
    let mut state_by_state: Vec<StateWithheld> = Vec::new();
    let mut retirement_withheld = Amount::ZERO;
    let mut by_symbol: Vec<(String, Amount)> = Vec::new();
    let mut distributions: Vec<(String, Amount)> = Vec::new();
    let mut withheld = Amount::ZERO;
    let mut sheltered = Amount::ZERO;
    let mut education = Amount::ZERO;
    let mut unreported: std::collections::BTreeSet<&str> = std::collections::BTreeSet::new();

    for row in rows {
        match row.account.treatment() {
            Treatment::Taxable => {}
            Treatment::AssumedTaxable => {
                unreported.insert(row.provider.as_str());
            }
            Treatment::Sheltered => {
                // A tax a fund paid inside a retirement account is not the
                // owner's to credit. Income tax withheld there is a
                // distribution's (Form 1099-R boxes 4 and 14): an IRA is
                // exempt from backup withholding (§ 3406(g)(1)(A)).
                match &row.kind {
                    IncomeKind::BackupWithholding => retirement_withheld += row.amount,
                    IncomeKind::StateWithholding(state) => {
                        add_state(&mut state_by_state, state, true, row.amount)
                    }
                    kind if kind.is_tax_withheld() => {}
                    _ => sheltered += row.amount,
                }
                continue;
            }
            // A 529's earnings are not income while they stay in the plan
            // (§ 529(c)(1)); a tax withheld there is no payment of the
            // owner's (Form 1099-Q has no withholding box).
            Treatment::Education => {
                if !row.kind.is_tax_withheld() {
                    education += row.amount;
                }
                continue;
            }
            Treatment::Refuse(reason) => {
                refusals.push(format!(
                    "`{}` income row {} ({}) is refused: {reason}",
                    row.provider,
                    row.date,
                    row.amount.money()
                ));
                continue;
            }
        }
        let symbol = row.symbol.as_deref().filter(|s| !s.is_empty());
        match &row.kind {
            IncomeKind::Dividend | IncomeKind::CapitalGainShort => {
                dividends += row.amount;
                if row.kind == IncomeKind::CapitalGainShort {
                    short_term_distributions += row.amount;
                }
                // A withholding-only row (zero amount) contributes nothing
                // to the per-symbol rollup — a $0.00 row there would read
                // as a paying position.
                if row.amount.is_zero() {
                    withheld += row.withholding;
                    continue;
                }
                if let Some(symbol) = symbol {
                    roll_up(&mut by_symbol, symbol, row.amount);
                    roll_up(&mut distributions, symbol, row.amount);
                }
            }
            IncomeKind::CapitalGainLong | IncomeKind::TaxExemptInterest => {
                if row.kind == IncomeKind::CapitalGainLong {
                    long_term_distributions += row.amount;
                    capital_gain_rows.push(row.clone());
                } else {
                    tax_exempt += row.amount;
                    tax_exempt_rows.push(row.clone());
                }
                if let Some(symbol) = symbol.filter(|_| !row.amount.is_zero()) {
                    roll_up(&mut distributions, symbol, row.amount);
                }
            }
            IncomeKind::ReturnOfCapital => {
                return_of_capital += row.amount;
                if let Some(symbol) = symbol.filter(|_| !row.amount.is_zero()) {
                    roll_up(&mut distributions, symbol, row.amount);
                }
            }
            IncomeKind::Interest => {
                interest += row.amount;
                taxable_interest.push(row.clone());
            }
            IncomeKind::ForeignTax => foreign_tax += row.amount,
            IncomeKind::BackupWithholding => backup += row.amount,
            IncomeKind::StateWithholding(state) => {
                state_withheld += row.amount;
                add_state(&mut state_by_state, state, false, row.amount);
            }
            IncomeKind::NonresidentWithholding => withheld += row.amount,
            IncomeKind::Unclassified(description) => refusals.push(format!(
                "`{}` income row {} `{description}` ({}) could not be classified as a \
                 dividend, interest or fund distribution — refusing rather than guessing \
                 which figure it belongs to",
                row.provider,
                row.date,
                row.amount.money()
            )),
        }
        withheld += row.withholding;
    }

    if !refusals.is_empty() {
        return Err(refusals);
    }

    let largest_first =
        |a: &(String, Amount), b: &(String, Amount)| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0));
    by_symbol.sort_by(largest_first);
    distributions.sort_by(largest_first);

    let mut notes = vec![ALL_ORDINARY_NOTE.to_string()];
    if !short_term_distributions.is_zero() {
        notes.push(format!(
            "{} of short-term capital-gain distributions counts in `ordinary_dividends`: a \
             fund reports them as ordinary dividends (1099-DIV box 1a), never qualified",
            short_term_distributions.money()
        ));
    }
    if !long_term_distributions.is_zero() {
        notes.push(format!(
            "{} of long-term capital-gain distributions (1099-DIV box 2a) is long-term \
             capital gain (Schedule D line 13), taxed at the capital-gain rates and counted \
             in net investment income; it is not a dividend",
            long_term_distributions.money()
        ));
    }
    if !tax_exempt.is_zero() {
        notes.push(format!(
            "{} of tax-exempt interest (1099-DIV box 12, 1099-INT box 8) goes on 1040 line \
             2a: not federally taxable and not net investment income. A state can tax \
             interest on another state's municipal bonds",
            tax_exempt.money()
        ));
    }
    if !return_of_capital.is_zero() {
        notes.push(format!(
            "{} of return of capital (1099-DIV box 3) is not income: it lowers the shares' \
             basis, and only a distribution beyond the basis is capital gain. No lot basis \
             is adjusted from these rows; the broker's cost basis is its own and may already \
             reflect them",
            return_of_capital.money()
        ));
    }
    if !foreign_tax.is_zero() {
        notes.push(format!(
            "{} of foreign tax paid at source (1099-DIV box 7, 1099-INT box 6) is \
             `foreign_tax_paid`, the raw material of the foreign tax credit (Schedule 3 line \
             1); the dividends and interest it was paid on count at their gross amount",
            foreign_tax.money()
        ));
    }
    if !backup.is_zero() {
        notes.push(format!(
            "{} of federal income tax withheld (1099-DIV and 1099-INT box 4, backup \
             withholding) is `backup_withholding`, a payment (1040 line 25b) treated as paid \
             evenly through the year",
            backup.money()
        ));
    }
    if state_by_state.iter().any(|t| !t.amount.is_zero()) {
        let counted = |named: fn(&Option<String>) -> bool| {
            state_by_state
                .iter()
                .any(|t| named(&t.state) && !t.amount.is_zero())
        };
        let mut said = format!(
            "state income tax withheld is in no federal figure: {}. Only what names MA counts, \
             in the MA part-year layer (`ma.withholding_1099`, Form 1-NR/PY line 42b)",
            describe_state_withheld(&state_by_state)
        );
        if counted(|s| s.as_deref().is_some_and(|s| s != "MA")) {
            said.push_str(
                "; another state's is a payment toward that state's return, which no layer \
                 models",
            );
        }
        if counted(Option::is_none) {
            said.push_str(
                "; a row that names no state counts toward none until the form's state is \
                 recorded",
            );
        }
        notes.push(said);
    }
    if !sheltered.is_zero() {
        notes.push(format!(
            "{} of income paid inside retirement accounts is excluded from both figures — \
             it is not current-year taxable income",
            sheltered.money()
        ));
    }
    if !education.is_zero() {
        notes.push(format!(
            "{} of income paid inside 529 education accounts is excluded from both figures — \
             a qualified tuition program's earnings are not income while they stay in the \
             plan (§ 529(c)(1)); a withdrawal is a Form 1099-Q event instead",
            education.money()
        ));
    }
    if !retirement_withheld.is_zero() {
        notes.push(format!(
            "{} of federal income tax withheld inside retirement accounts is \
             `retirement_withholding`: an IRA is exempt from backup withholding \
             (§ 3406(g)(1)(A)), so it was withheld from a distribution (§ 3405; Form 1099-R \
             box 4), a payment (1040 line 25b) treated as paid evenly through the year \
             (§ 3405(f)(1), § 31(a), § 6654(g)(1)). The distribution itself is not an income \
             row: record it in `ira.<owner>.distributions` or `conversions`",
            retirement_withheld.money()
        ));
    }
    if !unreported.is_empty() {
        notes.push(format!(
            "income from {} counts as taxable: those feeds do not report each account's tax \
             status, so income paid inside a retirement account there would overstate both \
             figures",
            unreported.into_iter().collect::<Vec<_>>().join(", ")
        ));
    }
    if withheld.is_positive() {
        notes.push(format!(
            "{} of tax was withheld at source on these rows (backup or nonresident \
             withholding) — counted in NEITHER figure here (income is summed gross); add \
             it to the payments side by hand if it appears on the 1099",
            withheld.money()
        ));
    }

    Ok(InvestmentIncome {
        interest,
        ordinary_dividends: dividends,
        short_term_capital_gain_distributions: short_term_distributions,
        capital_gain_distributions: long_term_distributions,
        tax_exempt_interest: tax_exempt,
        return_of_capital,
        foreign_tax_paid: foreign_tax,
        backup_withholding: backup,
        state_withholding: state_withheld,
        retirement_withholding: retirement_withheld,
        state_withheld: state_by_state,
        dividends_by_symbol: by_symbol,
        distributions_by_symbol: distributions,
        notes,
        taxable_interest,
        tax_exempt_rows,
        capital_gain_rows,
    })
}

// ------------------------------------------------ the full-year interest projection

/// A stream whose latest posting is older than this many days at its
/// capture — and older than its own longest posting gap plus
/// [`ENDED_SLACK_DAYS`] — has stopped paying (an account closed or emptied),
/// so its YTD counts without a forward projection. 45 days covers a monthly
/// cadence plus posting lag.
const ENDED_MIN_DAYS: i64 = 45;
const ENDED_SLACK_DAYS: i64 = 15;
/// The provider's own YTD figure and the summed rows agree within this.
const CROSS_CHECK_TOLERANCE: Amount = Amount::from_cents(100);

/// One provider's capture, as the projection judges it: the capture's date
/// and the provider's own YTD total when its feed publishes one. The rows
/// come from [`InvestmentIncome::taxable_interest`].
#[derive(Debug, Clone)]
pub struct InterestCapture {
    pub provider: String,
    /// The capture's `as_of` (ISO date) — the clock its stream is judged by.
    pub as_of: String,
    pub provider_ytd: Option<ProviderYtd>,
}

/// A provider's own interest total for a year (`sfi interest ytd`,
/// interest-ytd/v1).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProviderYtd {
    pub year: u16,
    pub amount: Amount,
    /// The provider's word for where the figure came from
    /// (`provider_estimate` for the current year, `transactions` for a past
    /// one).
    pub source: String,
}

/// How a stream's full-year figure was reached.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Basis {
    /// The capture postdates Dec 31: the rows are the whole year, exact.
    Closed,
    /// No taxable interest rows.
    NoPostings,
    /// Postings that net to zero or less (corrections): counted as posted,
    /// since a run rate of a correction means nothing.
    NetNonPositive,
    /// YTD annualized over the days from Jan 1 through the latest posting.
    Annualized { through: String, elapsed_days: i64 },
    /// The latest posting is too old for the stream's cadence: counted at
    /// YTD, not projected.
    Ended {
        last_posting: String,
        idle_days: i64,
    },
    /// No row carries a readable in-year date: counted at YTD, not projected.
    Undated,
    /// The capture carries no readable `as_of`, so whether the stream is
    /// still paying is unknown: counted at YTD, not projected.
    Unclocked,
}

impl Basis {
    pub fn label(&self) -> &'static str {
        match self {
            Basis::Closed => "closed",
            Basis::NoPostings => "no_postings",
            Basis::NetNonPositive => "net_non_positive",
            Basis::Annualized { .. } => "annualized",
            Basis::Ended { .. } => "ended",
            Basis::Undated => "undated",
            Basis::Unclocked => "unclocked",
        }
    }
}

/// What the provider's own YTD figure says about the summed rows.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CrossCheckStatus {
    /// Within [`CROSS_CHECK_TOLERANCE`] of the rows.
    Agrees,
    /// Above the rows but within the projection: interest accrued and not
    /// yet paid, or a full-year estimate at or under ours.
    ProviderAhead,
    /// Above the projection: the rows miss payments, or the provider's figure
    /// is a larger full-year estimate. The projection is floored at it.
    ProviderAboveProjection,
    /// Below the rows: the feed may be counting deposits that are not
    /// interest. The figure keeps the higher rows total.
    RowsAboveProvider,
    /// The provider's figure covers another year — not compared.
    OtherYear,
}

impl CrossCheckStatus {
    pub fn label(self) -> &'static str {
        match self {
            CrossCheckStatus::Agrees => "agrees",
            CrossCheckStatus::ProviderAhead => "provider_ahead",
            CrossCheckStatus::ProviderAboveProjection => "provider_above_projection",
            CrossCheckStatus::RowsAboveProvider => "rows_above_provider",
            CrossCheckStatus::OtherYear => "other_year",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CrossCheck {
    pub provider_ytd: ProviderYtd,
    pub status: CrossCheckStatus,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StreamProjection {
    pub provider: String,
    /// Posted taxable interest so far.
    pub ytd: Amount,
    /// This provider's full-year figure.
    pub projected: Amount,
    pub basis: Basis,
    pub cross_check: Option<CrossCheck>,
}

/// The household's full-year interest — the `interest` fill's figure.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InterestProjection {
    pub ytd: Amount,
    pub projected: Amount,
    pub streams: Vec<StreamProjection>,
    /// Caveats every surface quotes verbatim.
    pub notes: Vec<String>,
}

/// Project each provider's taxable interest to the full `year`, then
/// cross-check it against the provider's own YTD figure where one exists.
///
/// Interest accrues smoothly and posts on a cadence (monthly for bank
/// sweeps), so a run rate is sound. The posted YTD is annualized over the
/// days from Jan 1 through the stream's LATEST POSTING, not through the
/// capture date: anchoring at the capture would count the current month's
/// unposted accrual as zero and understate the year by up to a month. A
/// stream quiet for longer than its cadence has ended and counts at YTD.
/// Once the year has closed, every stream is exact.
///
/// The rows are exactly the ones [`sum`] counted in `income.interest`, so
/// the projection's `ytd` equals it. The join is total: each provider is one
/// stream (a repeated capture for a provider is ignored after the first, so
/// no row counts twice), and a row whose provider has no capture still
/// counts, in a stream with no clock that is held at YTD.
pub fn project_interest(
    income: &InvestmentIncome,
    captures: &[InterestCapture],
    year: u16,
) -> InterestProjection {
    use crate::core::time::{days_from_civil, days_in_year, iso_days};
    let year_start = days_from_civil(i64::from(year), 1, 1);
    let year_end = days_from_civil(i64::from(year), 12, 31);
    let year_days = i64::from(days_in_year(year));

    let mut streams: Vec<InterestCapture> = Vec::new();
    for capture in captures {
        if !streams.iter().any(|c| c.provider == capture.provider) {
            streams.push(capture.clone());
        }
    }
    for row in income.taxable_interest() {
        if !streams.iter().any(|c| c.provider == row.provider) {
            streams.push(InterestCapture {
                provider: row.provider.clone(),
                as_of: String::new(),
                provider_ytd: None,
            });
        }
    }

    let mut out = Vec::new();
    let mut notes = Vec::new();
    for stream in &streams {
        let rows: Vec<&IncomeRow> = income
            .taxable_interest()
            .iter()
            .filter(|r| r.provider == stream.provider)
            .collect();
        let ytd: Amount = rows.iter().map(|r| r.amount).sum();
        let as_of = iso_days(&stream.as_of);
        // Posting days inside the year, each with the row's own date text.
        let mut postings: Vec<(i64, &str)> = rows
            .iter()
            .filter_map(|r| Some((iso_days(&r.date)?, r.date.get(..10)?)))
            .filter(|(d, _)| (year_start..=year_end).contains(d))
            .collect();
        postings.sort_unstable();
        postings.dedup_by_key(|(d, _)| *d);

        let basis = if as_of.is_some_and(|d| d > year_end) {
            Basis::Closed
        } else if rows.is_empty() {
            Basis::NoPostings
        } else if !ytd.is_positive() {
            Basis::NetNonPositive
        } else if let (Some(as_of), Some(&(last, last_iso))) = (as_of, postings.last()) {
            let longest_gap = postings
                .windows(2)
                .map(|w| w[1].0 - w[0].0)
                .max()
                .unwrap_or(0);
            let allowance = ENDED_MIN_DAYS.max(longest_gap + ENDED_SLACK_DAYS);
            let idle = as_of - last;
            if idle > allowance {
                Basis::Ended {
                    last_posting: last_iso.to_string(),
                    idle_days: idle,
                }
            } else {
                Basis::Annualized {
                    through: last_iso.to_string(),
                    elapsed_days: last - year_start + 1,
                }
            }
        } else if postings.is_empty() {
            Basis::Undated
        } else {
            Basis::Unclocked
        };

        let mut projected = match &basis {
            Basis::Annualized { elapsed_days, .. } => annualize(ytd, *elapsed_days, year_days),
            _ => ytd,
        };

        let who = &stream.provider;
        match &basis {
            Basis::Ended {
                last_posting,
                idle_days,
            } => notes.push(format!(
                "`{who}` last posted interest on {last_posting}, {idle_days} days before its \
                 capture — treated as ended; its {} counts without projection",
                ytd.money()
            )),
            Basis::Unclocked => notes.push(format!(
                "`{who}` has interest rows but no readable capture date — its {} counts at \
                 YTD, not projected, since whether the stream is still paying is unknown",
                ytd.money()
            )),
            Basis::Undated => notes.push(format!(
                "`{who}` interest rows carry no readable {year} date — its {} counts at YTD, \
                 not projected, so the full-year figure is understated",
                ytd.money()
            )),
            _ => {}
        }

        let cross_check = stream.provider_ytd.as_ref().map(|p| {
            let status = if p.year != year {
                CrossCheckStatus::OtherYear
            } else if (p.amount - ytd).abs() <= CROSS_CHECK_TOLERANCE {
                CrossCheckStatus::Agrees
            } else if p.amount < ytd {
                CrossCheckStatus::RowsAboveProvider
            } else if p.amount <= projected + CROSS_CHECK_TOLERANCE {
                CrossCheckStatus::ProviderAhead
            } else {
                CrossCheckStatus::ProviderAboveProjection
            };
            let theirs = p.amount.money();
            match status {
                CrossCheckStatus::Agrees => {}
                CrossCheckStatus::OtherYear => notes.push(format!(
                    "`{who}` reported its own interest total for {}, not {year} — not \
                     compared",
                    p.year
                )),
                CrossCheckStatus::RowsAboveProvider => notes.push(format!(
                    "`{who}` reports {theirs} of interest for {year}, but its interest rows \
                     sum to {} — the feed may be counting deposits that are not interest; \
                     the figure keeps the higher rows total (check the rows before filing)",
                    ytd.money()
                )),
                CrossCheckStatus::ProviderAhead => notes.push(format!(
                    "`{who}` reports {theirs} of interest for {year}, above its posted rows \
                     ({}) and within their projection ({}) — consistent with interest \
                     accrued but not yet paid",
                    ytd.money(),
                    projected.money()
                )),
                CrossCheckStatus::ProviderAboveProjection => {
                    notes.push(format!(
                        "`{who}` reports {theirs} of interest for {year}, above the {} its \
                         rows project to — the rows likely miss payments; the figure is \
                         floored at the provider's own total",
                        projected.money()
                    ));
                    projected = p.amount;
                }
            }
            CrossCheck {
                provider_ytd: p.clone(),
                status,
            }
        });

        out.push(StreamProjection {
            provider: stream.provider.clone(),
            ytd,
            projected,
            basis,
            cross_check,
        });
    }

    let ytd: Amount = out.iter().map(|s| s.ytd).sum();
    let projected: Amount = out.iter().map(|s| s.projected).sum();
    if out
        .iter()
        .any(|s| matches!(s.basis, Basis::Annualized { .. }))
    {
        notes.insert(
            0,
            format!(
                "interest is PROJECTED to the full year: {} posted so far, annualized per \
                 provider over the days through its latest posting, gives {} for {year}; \
                 the figure refreshes with every pull and is exact once the year closes",
                ytd.money(),
                projected.money()
            ),
        );
    }
    InterestProjection {
        ytd,
        projected,
        streams: out,
        notes,
    }
}

/// `ytd × year_days ÷ elapsed_days`, rounded half up to the cent. Only
/// reached for a positive `ytd` (a non-positive one is `NetNonPositive`).
fn annualize(ytd: Amount, elapsed_days: i64, year_days: i64) -> Amount {
    let elapsed = i128::from(elapsed_days.clamp(1, year_days));
    let num = i128::from(ytd.cents()) * i128::from(year_days);
    let cents = (2 * num + elapsed) / (2 * elapsed);
    Amount::from_cents(i64::try_from(cents).unwrap_or(i64::MAX))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn row(kind: IncomeKind, cents: i64) -> IncomeRow {
        IncomeRow {
            provider: "rhd".into(),
            date: "2026-03-01".into(),
            symbol: None,
            kind,
            amount: Amount::from_cents(cents),
            withholding: Amount::ZERO,
            account: AccountTax::Household,
        }
    }

    #[test]
    fn sheltered_rows_count_in_neither_figure_and_are_noted() {
        let mut ira = row(IncomeKind::Dividend, 4000);
        ira.account = AccountTax::Retirement;
        ira.symbol = Some("VTI".into());
        ira.withholding = Amount::from_cents(100);
        let mut taxable = row(IncomeKind::Dividend, 250);
        taxable.symbol = Some("VTI".into());
        let income = sum(&[ira, taxable]).expect("sums");
        assert_eq!(income.ordinary_dividends, Amount::from_cents(250));
        assert_eq!(income.interest, Amount::ZERO);
        assert_eq!(
            income.dividends_by_symbol,
            vec![("VTI".to_string(), Amount::from_cents(250))]
        );
        assert!(income
            .notes
            .iter()
            .any(|n| n.contains("$40.00") && n.contains("retirement")));
        // Withholding inside the account is not surfaced as a payment.
        assert!(!income.notes.iter().any(|n| n.contains("$1.00")));
    }

    /// Inside a retirement account the federal tax row is a distribution's
    /// (1099-R box 4), never backup withholding; its state tax row is summed
    /// by state as 1099-R box 14; a fund's foreign tax there is no one's.
    /// The state tax on a taxable account's rows is summed by its state.
    #[test]
    fn tax_withheld_inside_a_retirement_account_is_the_distributions() {
        let sheltered = |kind: IncomeKind, cents: i64| {
            let mut r = row(kind, cents);
            r.account = AccountTax::Retirement;
            r
        };
        let ma = || IncomeKind::StateWithholding(Some("MA".into()));
        let income = sum(&[
            sheltered(IncomeKind::BackupWithholding, 10_000),
            sheltered(ma(), 2_500),
            sheltered(IncomeKind::ForeignTax, 300),
            row(IncomeKind::BackupWithholding, 192),
            row(ma(), 40),
            row(IncomeKind::StateWithholding(Some("NY".into())), 15),
            row(IncomeKind::StateWithholding(None), 5),
            row(ma(), 10),
        ])
        .expect("sums");
        assert_eq!(income.retirement_withholding, Amount::from_cents(10_000));
        assert_eq!(income.backup_withholding, Amount::from_cents(192));
        assert_eq!(income.foreign_tax_paid, Amount::ZERO);
        assert_eq!(
            income.state_withholding,
            Amount::from_cents(70),
            "the taxable accounts' total, as before"
        );
        let by = |state: Option<&str>, retirement: bool| {
            income
                .state_withheld
                .iter()
                .find(|t| t.state.as_deref() == state && t.retirement == retirement)
                .map(|t| (t.amount, t.form()))
        };
        assert_eq!(
            by(Some("MA"), true),
            Some((Amount::from_cents(2_500), "1099-R box 14"))
        );
        assert_eq!(
            by(Some("MA"), false),
            Some((Amount::from_cents(50), "1099-DIV box 16, 1099-INT box 17"))
        );
        assert_eq!(
            by(Some("NY"), false).map(|t| t.0),
            Some(Amount::from_cents(15))
        );
        assert_eq!(by(None, false).map(|t| t.0), Some(Amount::from_cents(5)));
        assert_eq!(income.state_withheld.len(), 4);
        let notes = income.notes.join("\n");
        for says in [
            "$100.00 of federal income tax withheld inside retirement accounts is \
             `retirement_withholding`",
            "§ 3406(g)(1)(A)",
            "$25.00 named MA (1099-R box 14)",
            "$0.15 named NY",
            "$0.05 naming no state",
            "`ma.withholding_1099`, Form 1-NR/PY line 42b",
        ] {
            assert!(notes.contains(says), "{says}: {notes}");
        }
        // The tax rows are no income: nothing sheltered to speak of.
        assert!(!notes.contains("income paid inside retirement accounts"));
    }

    /// Each fund distribution lands by its 1099-DIV box: short-term in box
    /// 1a (ordinary, never qualified), long-term in box 2a and not in the
    /// dividends, tax-exempt interest in neither taxable figure, return of
    /// capital in no figure at all. Sheltered rows count nowhere.
    #[test]
    fn fund_distributions_land_by_their_1099_div_box() {
        let held = |kind, cents, symbol: &str| IncomeRow {
            symbol: Some(symbol.into()),
            ..row(kind, cents)
        };
        let mut sheltered = held(IncomeKind::CapitalGainLong, 99_900, "EXETF");
        sheltered.account = AccountTax::Retirement;
        let rows = [
            held(IncomeKind::Dividend, 1_000, "EXETF"),
            held(IncomeKind::CapitalGainShort, 400, "EXETF"),
            held(IncomeKind::CapitalGainLong, 2_500, "EXETF"),
            held(IncomeKind::TaxExemptInterest, 300, "EXMUX"),
            IncomeRow {
                date: "2026-08-03".into(),
                ..held(IncomeKind::TaxExemptInterest, 300, "EXMUX")
            },
            held(IncomeKind::ReturnOfCapital, 700, "SMPLT"),
            row(IncomeKind::Interest, 50),
            sheltered,
        ];
        let got = sum(&rows).expect("sums");
        let cents = Amount::from_cents;
        assert_eq!(got.ordinary_dividends, cents(1_400), "box 1a: 10.00 + 4.00");
        assert_eq!(got.short_term_capital_gain_distributions, cents(400));
        assert_eq!(got.capital_gain_distributions, cents(2_500), "box 2a");
        assert_eq!(got.tax_exempt_interest, cents(600));
        assert_eq!(got.return_of_capital, cents(700));
        assert_eq!(got.interest, cents(50), "taxable interest alone");
        assert_eq!(
            got.tax_exempt_rows()
                .iter()
                .map(|r| r.date.as_str())
                .collect::<Vec<_>>(),
            ["2026-03-01", "2026-08-03"]
        );
        // The per-symbol dividends are box 1a; every distribution is in
        // the whole-distribution rollup.
        assert_eq!(
            got.dividends_by_symbol,
            vec![("EXETF".to_string(), cents(1_400))]
        );
        assert_eq!(
            got.distributions_by_symbol,
            vec![
                ("EXETF".to_string(), cents(3_900)),
                ("SMPLT".to_string(), cents(700)),
                ("EXMUX".to_string(), cents(600)),
            ]
        );
        let notes = got.notes.join("\n");
        for says in [
            "$4.00 of short-term capital-gain distributions counts in `ordinary_dividends`",
            "never qualified",
            "$25.00 of long-term capital-gain distributions (1099-DIV box 2a)",
            "$6.00 of tax-exempt interest",
            "$7.00 of return of capital (1099-DIV box 3) is not income",
            "the broker's cost basis is its own",
            "$999.00 of income paid inside retirement accounts",
        ] {
            assert!(notes.contains(says), "{says}: {notes}");
        }

        // Without distributions, none of their notes.
        let plain = sum(&[row(IncomeKind::Dividend, 100)]).expect("sums");
        assert_eq!(plain.capital_gain_distributions, Amount::ZERO);
        assert!(
            !plain.notes.join(" ").contains("distribution"),
            "{:?}",
            plain.notes
        );
    }

    #[test]
    fn sums_by_class_with_signed_interest_and_symbol_rollup() {
        let mut jepq = row(IncomeKind::Dividend, 1082);
        jepq.symbol = Some("JEPQ".into());
        let mut jepq2 = row(IncomeKind::Dividend, 1100);
        jepq2.symbol = Some("JEPQ".into());
        let mut sgov = row(IncomeKind::Dividend, 500);
        sgov.symbol = Some("SGOV".into());
        let rows = vec![
            jepq,
            jepq2,
            sgov,
            row(IncomeKind::Interest, 582),
            // A correction: interest may dip.
            row(IncomeKind::Interest, -100),
        ];
        let income = sum(&rows).expect("sums");
        assert_eq!(income.ordinary_dividends, Amount::from_cents(2682));
        assert_eq!(income.interest, Amount::from_cents(482));
        // Largest-first symbol rollup.
        assert_eq!(
            income.dividends_by_symbol,
            vec![
                ("JEPQ".to_string(), Amount::from_cents(2182)),
                ("SGOV".to_string(), Amount::from_cents(500)),
            ]
        );
        // The all-ordinary caveat always rides the analysis.
        assert!(income.notes[0].contains("ALL-ORDINARY"));
        // A withholding-only (zero-amount) dividend row never lands a $0.00
        // rollup entry.
        let mut nra = row(IncomeKind::Dividend, 0);
        nra.symbol = Some("GHOST".into());
        nra.withholding = Amount::from_cents(30);
        let income = sum(&[nra]).expect("sums");
        assert!(income.dividends_by_symbol.is_empty());
        assert!(income.notes.iter().any(|n| n.contains("$0.30")));
    }

    #[test]
    fn an_unclassified_row_refuses_the_whole_summation() {
        let rows = vec![
            row(IncomeKind::Dividend, 100),
            row(IncomeKind::Unclassified("MYSTERY CREDIT".into()), 999),
        ];
        let refusals = sum(&rows).expect_err("must refuse");
        assert_eq!(refusals.len(), 1);
        assert!(refusals[0].contains("MYSTERY CREDIT"), "{refusals:?}");
        assert!(refusals[0]
            .contains("could not be classified as a dividend, interest or fund distribution"));
    }

    #[test]
    fn a_non_household_or_unstamped_row_refuses_with_its_reason() {
        let mut custodial = row(IncomeKind::Dividend, 900);
        custodial.account = AccountTax::NotHousehold("CUSTODIAL".into());
        let mut unstamped = row(IncomeKind::Interest, 200);
        unstamped.account = AccountTax::Unstamped;
        let refusals =
            sum(&[row(IncomeKind::Dividend, 100), custodial, unstamped]).expect_err("must refuse");
        assert_eq!(refusals.len(), 2, "{refusals:?}");
        // Each refusal frames the policy's own reason, verbatim.
        let custodial = RefuseReason::NotHousehold("CUSTODIAL".into()).to_string();
        let unstamped = RefuseReason::Unstamped.to_string();
        assert!(
            refusals[0].ends_with(&format!("is refused: {custodial}")),
            "{refusals:?}"
        );
        assert!(
            refusals[1].ends_with(&format!("is refused: {unstamped}")),
            "{refusals:?}"
        );
    }

    #[test]
    fn set_aside_refused_splits_by_the_account_policy_only() {
        let mut custodial = row(IncomeKind::Dividend, 900);
        custodial.account = AccountTax::NotHousehold("CUSTODIAL".into());
        let mut ira = row(IncomeKind::Dividend, 400);
        ira.account = AccountTax::Retirement;
        // An unclassified row is a class problem, not an account one: kept,
        // so `sum` still refuses it.
        let mystery = row(IncomeKind::Unclassified("MYSTERY".into()), 5);
        let (kept, refused) = set_aside_refused(&[custodial.clone(), ira.clone(), mystery.clone()]);
        assert_eq!(kept, vec![ira, mystery]);
        assert_eq!(
            refused,
            vec![(custodial, RefuseReason::NotHousehold("CUSTODIAL".into()))]
        );
    }

    #[test]
    fn unreported_rows_sum_as_taxable_and_name_their_providers() {
        let mut rhd = row(IncomeKind::Dividend, 300);
        rhd.account = AccountTax::Unreported;
        let mut schw = row(IncomeKind::Interest, 200);
        schw.account = AccountTax::Unreported;
        schw.provider = "schw".into();
        let income = sum(&[rhd, schw, row(IncomeKind::Dividend, 100)]).expect("sums");
        assert_eq!(income.ordinary_dividends, Amount::from_cents(400));
        assert_eq!(income.interest, Amount::from_cents(200));
        assert!(
            income
                .notes
                .iter()
                .any(|n| n.contains("rhd, schw") && n.contains("do not report")),
            "{:?}",
            income.notes
        );
        // Stamped household rows alone raise no such note.
        let income = sum(&[row(IncomeKind::Dividend, 100)]).expect("sums");
        assert!(!income.notes.iter().any(|n| n.contains("do not report")));
    }

    #[test]
    fn withholding_is_noted_gross_never_netted() {
        let mut r = row(IncomeKind::Dividend, 10000);
        r.withholding = Amount::from_cents(2400);
        let income = sum(&[r]).expect("sums");
        // Gross, not 76.00.
        assert_eq!(income.ordinary_dividends, Amount::from_cents(10000));
        assert!(
            income.notes.iter().any(|n| n.contains("$24.00")),
            "{:?}",
            income.notes
        );
    }

    // ------------------------------------------------ interest projection

    fn interest_on(date: &str, cents: i64) -> IncomeRow {
        let mut r = row(IncomeKind::Interest, cents);
        r.provider = "sfi".into();
        r.date = date.into();
        r
    }

    /// $10.00 posted at every month end, January through August 2026.
    fn eight_months() -> Vec<IncomeRow> {
        [
            "2026-01-31",
            "2026-02-28",
            "2026-03-31",
            "2026-04-30",
            "2026-05-31",
            "2026-06-30",
            "2026-07-31",
            "2026-08-31",
        ]
        .iter()
        .map(|d| interest_on(d, 1000))
        .collect()
    }

    /// One provider's capture for a test: its clock, rows and own total.
    struct Stream {
        capture: InterestCapture,
        rows: Vec<IncomeRow>,
    }

    fn stream(as_of: &str, rows: Vec<IncomeRow>, ytd: Option<(u16, i64)>) -> Stream {
        Stream {
            capture: InterestCapture {
                provider: "sfi".into(),
                as_of: as_of.into(),
                provider_ytd: ytd.map(|(year, cents)| ProviderYtd {
                    year,
                    amount: Amount::from_cents(cents),
                    source: "provider_estimate".into(),
                }),
            },
            rows,
        }
    }

    impl Stream {
        fn from(mut self, provider: &str) -> Stream {
            self.capture.provider = provider.into();
            self
        }
    }

    /// Sum every stream's rows (each re-stamped with its stream's provider)
    /// through [`sum`], then project — the only path the pull takes.
    fn project_streams(streams: &[Stream], year: u16) -> InterestProjection {
        let mut rows = Vec::new();
        for s in streams {
            rows.extend(s.rows.iter().cloned().map(|mut r| {
                r.provider = s.capture.provider.clone();
                r
            }));
        }
        let income = sum(&rows).expect("sums");
        let captures: Vec<InterestCapture> = streams.iter().map(|s| s.capture.clone()).collect();
        let p = project_interest(&income, &captures, year);
        assert_eq!(p.ytd, income.interest, "the projection counts sum's rows");
        p
    }

    #[test]
    fn interest_annualizes_through_the_latest_posting_not_the_capture_date() {
        // Captured Sep 29 with September not yet posted: $80.00 over the 243
        // days through Aug 31 → 80.00 × 365 / 243 = 120.16.
        let p = project_streams(&[stream("2026-09-29", eight_months(), None)], 2026);
        assert_eq!(p.ytd, Amount::from_cents(8000));
        assert_eq!(p.projected, Amount::from_cents(12016));
        assert_eq!(
            p.streams[0].basis,
            Basis::Annualized {
                through: "2026-08-31".into(),
                elapsed_days: 243
            }
        );
        assert!(p.notes[0].contains("PROJECTED"), "{:?}", p.notes);
        assert!(p.notes[0].contains("$80.00") && p.notes[0].contains("$120.16"));
    }

    #[test]
    fn a_quarterly_stream_keeps_projecting_between_its_postings() {
        let rows = vec![
            interest_on("2026-03-31", 3000),
            interest_on("2026-06-30", 3000),
            interest_on("2026-09-30", 3000),
        ];
        // 20 days after the last posting, well inside the 91-day cadence:
        // 90.00 × 365 / 273 = 120.33.
        let p = project_streams(&[stream("2026-10-20", rows.clone(), None)], 2026);
        assert_eq!(p.projected, Amount::from_cents(12033));
        // 92 days after the last posting is still inside 91 + 15.
        let p = project_streams(&[stream("2026-12-31", rows.clone(), None)], 2026);
        assert_eq!(p.streams[0].basis.label(), "annualized");
        // A missed quarter: 112 days of silence exceeds the 91-day gap plus
        // slack, so the stream has ended.
        let p = project_streams(&[stream("2026-10-20", rows[..2].to_vec(), None)], 2026);
        assert_eq!(p.streams[0].basis.label(), "ended");
        assert_eq!(p.projected, Amount::from_cents(6000));
    }

    #[test]
    fn a_stream_that_stopped_paying_counts_at_ytd() {
        let rows = eight_months().into_iter().take(3).collect();
        let p = project_streams(&[stream("2026-09-29", rows, None)], 2026);
        assert_eq!(p.projected, Amount::from_cents(3000));
        assert_eq!(
            p.streams[0].basis,
            Basis::Ended {
                last_posting: "2026-03-31".into(),
                idle_days: 182
            }
        );
        assert!(p.notes.iter().any(|n| n.contains("treated as ended")));
        // No stream annualized → no PROJECTED headline.
        assert!(!p.notes.iter().any(|n| n.contains("PROJECTED")));
    }

    #[test]
    fn a_closed_year_is_exact() {
        let p = project_streams(&[stream("2027-01-10", eight_months(), None)], 2026);
        assert_eq!(p.projected, Amount::from_cents(8000));
        assert_eq!(p.streams[0].basis, Basis::Closed);
    }

    #[test]
    fn only_taxable_interest_projects_and_datetimes_read() {
        let mut ira = interest_on("2026-08-31", 99_900);
        ira.account = AccountTax::Retirement;
        let div = row(IncomeKind::Dividend, 5000);
        let mut debit = interest_on("2026-08-31T21:00:00Z", -500);
        debit.date = "2026-08-31T21:00:00Z".into();
        let mut rows = eight_months();
        rows.extend([ira, div, debit]);
        let p = project_streams(&[stream("2026-09-29", rows, None)], 2026);
        // 80.00 − 5.00 debit = 75.00 → × 365 / 243 = 112.65.
        assert_eq!(p.ytd, Amount::from_cents(7500));
        assert_eq!(p.projected, Amount::from_cents(11265));
        // A recent stream netting to zero or less is never annualized, and
        // its basis says so.
        let p = project_streams(
            &[stream(
                "2026-09-29",
                vec![
                    interest_on("2026-08-31", 500),
                    interest_on("2026-09-15", -700),
                ],
                None,
            )],
            2026,
        );
        assert_eq!(p.streams[0].basis, Basis::NetNonPositive);
        assert_eq!(p.projected, Amount::from_cents(-200));
        // No readable date → YTD, named.
        let p = project_streams(
            &[stream("2026-09-29", vec![interest_on("soon", 500)], None)],
            2026,
        );
        assert_eq!(p.streams[0].basis, Basis::Undated);
        assert_eq!(p.projected, Amount::from_cents(500));
        assert!(p.notes.iter().any(|n| n.contains("understated")));
        // No interest rows at all.
        let p = project_streams(&[stream("2026-09-29", vec![], None)], 2026);
        assert_eq!(p.streams[0].basis, Basis::NoPostings);
        assert_eq!(p.projected, Amount::ZERO);
    }

    #[test]
    fn the_provider_ytd_cross_checks_and_floors_the_projection() {
        let check = |ytd: Option<(u16, i64)>| {
            let p = project_streams(&[stream("2026-09-29", eight_months(), ytd)], 2026);
            let s = p.streams[0].clone();
            (s.cross_check.map(|c| c.status), s.projected, p.notes)
        };
        let (status, projected, notes) = check(Some((2026, 8050)));
        assert_eq!(status, Some(CrossCheckStatus::Agrees));
        assert_eq!(projected, Amount::from_cents(12016));
        assert!(!notes.iter().any(|n| n.contains("reports")));

        let (status, projected, notes) = check(Some((2026, 8500)));
        assert_eq!(status, Some(CrossCheckStatus::ProviderAhead));
        assert_eq!(projected, Amount::from_cents(12016));
        assert!(notes.iter().any(|n| n.contains("accrued but not yet paid")));

        let (status, projected, notes) = check(Some((2026, 20000)));
        assert_eq!(status, Some(CrossCheckStatus::ProviderAboveProjection));
        assert_eq!(projected, Amount::from_cents(20000), "floored");
        assert!(notes.iter().any(|n| n.contains("floored")));

        let (status, projected, notes) = check(Some((2026, 5000)));
        assert_eq!(status, Some(CrossCheckStatus::RowsAboveProvider));
        assert_eq!(projected, Amount::from_cents(12016), "rows total kept");
        assert!(notes
            .iter()
            .any(|n| n.contains("$50.00") && n.contains("$80.00")));

        let (status, projected, _) = check(Some((2025, 99_999)));
        assert_eq!(status, Some(CrossCheckStatus::OtherYear));
        assert_eq!(projected, Amount::from_cents(12016));

        // A closed year whose provider total exceeds the rows: floored too.
        let p = project_streams(
            &[stream("2027-01-05", eight_months(), Some((2026, 9000)))],
            2026,
        );
        assert_eq!(p.projected, Amount::from_cents(9000));
    }

    #[test]
    fn streams_sum_across_providers() {
        let p = project_streams(
            &[
                stream("2026-09-29", eight_months(), None),
                stream("2026-09-29", eight_months(), None).from("rhd"),
                stream("2026-09-29", vec![], None).from("m1f"),
            ],
            2026,
        );
        assert_eq!(p.streams.len(), 3);
        assert_eq!(p.streams[2].basis, Basis::NoPostings);
        assert_eq!(p.ytd, Amount::from_cents(16000));
        assert_eq!(p.projected, Amount::from_cents(24032));
    }

    #[test]
    fn a_row_without_a_capture_still_counts_unclocked() {
        let income = sum(&eight_months()).expect("sums");
        let p = project_interest(&income, &[], 2026);
        assert_eq!(p.streams.len(), 1);
        assert_eq!(p.streams[0].provider, "sfi");
        // No clock: whether it still pays is unknown, so it holds at YTD.
        assert_eq!(p.streams[0].basis, Basis::Unclocked);
        assert_eq!(p.projected, Amount::from_cents(8000));
        assert!(p
            .notes
            .iter()
            .any(|n| n.contains("no readable capture date")));
    }

    #[test]
    fn a_repeated_capture_never_counts_a_row_twice() {
        let income = sum(&eight_months()).expect("sums");
        let capture = InterestCapture {
            provider: "sfi".into(),
            as_of: "2026-09-29".into(),
            provider_ytd: None,
        };
        let p = project_interest(&income, &[capture.clone(), capture], 2026);
        assert_eq!(p.streams.len(), 1);
        assert_eq!(p.ytd, income.interest);
        assert_eq!(p.projected, Amount::from_cents(12016));
    }
}
