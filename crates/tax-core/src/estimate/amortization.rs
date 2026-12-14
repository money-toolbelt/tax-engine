//! The **amortization engine** and the Form 1098 sanity check built on it.
//!
//! Given a fixed-rate installment loan — principal, annual rate, term, first
//! payment date, any extra principal and an optional payoff — [`amortize`]
//! produces the month-by-month schedule. [`check_mortgage`] then rebuilds the
//! current year from a servicer's captured `loan-summary/v1` figures (read by
//! `positions::captured_loan`) and compares the interest the schedule says
//! was paid this year with the servicer's own year-to-date figure, which is
//! what its Form 1098 box 1 will report. A gap beyond the tolerance is
//! flagged with its likely cause (see [`Cause`]).
//!
//! # Rounding convention (how servicers do it)
//!
//! Everything is integer cents; no float touches a figure.
//!
//! - **Monthly interest** is `balance × annual rate ÷ 12` (the 30/360
//!   month every US fixed-rate mortgage and the installment examples in the
//!   CFPB model forms use), rounded **half up to the cent each month** on the
//!   balance left after the previous installment. The rounded figure is what
//!   the servicer posts and what Form 1098 box 1 sums, so the year's interest
//!   is the sum of the twelve rounded figures, never a rounded annual figure.
//! - **The level payment** is the annuity formula `P·r / (1 − (1+r)^−n)`
//!   rounded half up to the cent (the CFPB H-24(B) sample: $162,000 at
//!   3.875% for 360 months → $761.78). It is evaluated in 10⁻¹² fixed point,
//!   far finer than the cent it rounds to. A servicer's stated P&I, when
//!   known, replaces it.
//! - **Principal** is `payment − interest`; the balance carries exact cents.
//! - **The final installment** pays whatever balance is left plus its
//!   interest. Because the level payment was rounded, it is a few cents
//!   short or long of the level payment (the H-24(B) loan ends on a $764.68
//!   payment); extra principal makes it shorter still, and ends the loan
//!   early.
//! - **Payoff interest** (a refinance or sale) accrues per diem from the last
//!   installment's due date: `balance × rate ÷ 365`, rounded to the cent
//!   **first** and then multiplied by the days, as payoff statements quote a
//!   per-diem figure.
//!
//! Extra principal is credited after the latest installment due on or before
//! its date, so it lowers the balance the next installment's interest accrues
//! on (monthly-interest loans accrue no per diem between installments). Extra
//! principal dated before the first installment lowers the opening principal.
//!
//! The year's interest is attributed by **due date**: Form 1098 box 1 reports
//! interest *received* in the calendar year, so a January installment paid in
//! December lands in the earlier year — the payment-timing cause below.

use std::fmt;

pub use crate::core::time::Ymd;
use crate::estimate::amount::{Amount, Rate};

// ------------------------------------------------------------------ inputs

/// Extra principal paid on a date (a curtailment), on top of the installment.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Extra {
    pub on: Ymd,
    pub amount: Amount,
}

/// A fixed-rate installment loan.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Loan {
    pub principal: Amount,
    pub annual_rate: Rate,
    pub term_months: u32,
    pub first_payment: Ymd,
    /// The servicer's stated principal-and-interest payment; `None` computes
    /// the level payment (see [`level_payment`]).
    pub payment: Option<Amount>,
    pub extra: Vec<Extra>,
    /// Paid off on this date (a refinance or a sale): installments due after
    /// it are not made and a per-diem payoff row closes the schedule.
    pub payoff: Option<Ymd>,
}

/// The longest term the engine accepts (40 years). Keeps the fixed-point
/// growth factor inside i128 at any accepted rate.
pub const MAX_TERM_MONTHS: u32 = 480;
/// The highest annual rate the engine accepts (25%), for the same reason.
pub const MAX_RATE: Rate = Rate::from_millionths(250_000);
/// The largest principal the engine accepts ($100 million). At the rate and
/// term limits the level-payment product `P·r·f` is about 4×10³⁶ in i128
/// fixed point, under its 1.7×10³⁸ ceiling.
pub const MAX_PRINCIPAL: Amount = Amount::from_cents(10_000_000_000);

/// Why a loan cannot be amortized.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AmortizeError {
    /// The principal is not positive, or above [`MAX_PRINCIPAL`].
    Principal,
    /// The term is 0 or above [`MAX_TERM_MONTHS`].
    Term(u32),
    /// The rate is negative or above [`MAX_RATE`].
    Rate,
    /// A stated payment that is not positive.
    Payment,
    /// Extra principal that is not positive.
    Extra,
    /// A payoff before the first payment.
    Payoff,
    /// The payment does not cover this installment's interest.
    NeverAmortizes {
        installment: u32,
        payment: Amount,
        interest: Amount,
    },
}

impl fmt::Display for AmortizeError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            AmortizeError::Principal => write!(
                f,
                "the principal must be positive and at most {}",
                MAX_PRINCIPAL.money().amount
            ),
            AmortizeError::Term(n) => {
                write!(f, "the term must be 1–{MAX_TERM_MONTHS} months (got {n})")
            }
            AmortizeError::Rate => f.write_str("the rate must be between 0% and 25%"),
            AmortizeError::Payment => f.write_str("the payment must be positive"),
            AmortizeError::Extra => f.write_str("extra principal must be positive"),
            AmortizeError::Payoff => f.write_str("the payoff date is before the first payment"),
            AmortizeError::NeverAmortizes {
                installment,
                payment,
                interest,
            } => write!(
                f,
                "the payment {} does not cover the {} interest of installment {installment} — \
                 the loan would never amortize",
                payment.money().amount,
                interest.money().amount
            ),
        }
    }
}

// ------------------------------------------------------------------ outputs

/// What a schedule row is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RowKind {
    /// A level installment.
    Regular,
    /// The last installment: the remaining balance plus its interest.
    Final,
    /// A payoff before maturity: the balance plus per-diem interest.
    Payoff,
}

impl RowKind {
    pub fn as_str(self) -> &'static str {
        match self {
            RowKind::Regular => "regular",
            RowKind::Final => "final",
            RowKind::Payoff => "payoff",
        }
    }
}

/// One installment (or the payoff).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Installment {
    /// 1-based installment number; the payoff row takes the next number.
    pub number: u32,
    pub due: Ymd,
    pub kind: RowKind,
    /// Interest + principal (the extra principal is separate).
    pub payment: Amount,
    pub interest: Amount,
    pub principal: Amount,
    /// Extra principal credited after this installment.
    pub extra: Amount,
    /// The balance after this installment and its extra principal.
    pub balance: Amount,
}

/// An amortization schedule.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Schedule {
    /// The level principal-and-interest payment the schedule ran on.
    pub payment: Amount,
    /// The principal after any extra paid before the first installment.
    pub opening_balance: Amount,
    pub rows: Vec<Installment>,
}

impl Schedule {
    /// Interest of the rows due in `year` (Form 1098 box 1, due-date basis).
    pub fn interest_in_year(&self, year: u16) -> Amount {
        self.rows
            .iter()
            .filter(|r| r.due.year == year)
            .map(|r| r.interest)
            .sum()
    }

    /// Principal (installment + extra) of the rows due in `year`.
    pub fn principal_in_year(&self, year: u16) -> Amount {
        self.rows
            .iter()
            .filter(|r| r.due.year == year)
            .map(|r| r.principal + r.extra)
            .sum()
    }

    /// Interest of the rows due in `[from, to)` — a partial-year split (a
    /// part-year residency, a home that became a rental mid-year).
    pub fn interest_between(&self, from: Ymd, to: Ymd) -> Amount {
        self.rows
            .iter()
            .filter(|r| r.due >= from && r.due < to)
            .map(|r| r.interest)
            .sum()
    }

    pub fn total_interest(&self) -> Amount {
        self.rows.iter().map(|r| r.interest).sum()
    }

    /// The balance after the last row due on or before `on`; the opening
    /// balance before the first row.
    pub fn balance_on(&self, on: Ymd) -> Amount {
        self.rows
            .iter()
            .take_while(|r| r.due <= on)
            .last()
            .map_or(self.opening_balance, |r| r.balance)
    }
}

// ------------------------------------------------------------------ the math

/// Fixed-point scale for the level-payment formula (10⁻¹²).
const SCALE: i128 = 1_000_000_000_000;
/// Rate millionths × 12 months: the monthly-rate denominator.
const MONTHLY_DENOM: i128 = 12_000_000;

fn div_half_up(numer: i128, denom: i128) -> i128 {
    // Non-negative operands only (balances, rates, days).
    (numer + denom / 2) / denom
}

/// One month's interest on `balance`: `balance × rate ÷ 12`, half up to the
/// cent.
pub fn monthly_interest(balance: Amount, annual_rate: Rate) -> Amount {
    Amount::from_cents(div_half_up(
        balance.cents() as i128 * annual_rate.millionths() as i128,
        MONTHLY_DENOM,
    ) as i64)
}

/// The per-diem interest a payoff statement quotes: `balance × rate ÷ 365`,
/// half up to the cent.
pub fn per_diem(balance: Amount, annual_rate: Rate) -> Amount {
    Amount::from_cents(div_half_up(
        balance.cents() as i128 * annual_rate.millionths() as i128,
        365 * 1_000_000,
    ) as i64)
}

/// The level monthly payment that retires `principal` over `term_months` at
/// `annual_rate`, half up to the cent. A zero rate divides evenly.
pub fn level_payment(principal: Amount, annual_rate: Rate, term_months: u32) -> Amount {
    let p = principal.cents() as i128;
    let n = term_months.max(1);
    if annual_rate.millionths() == 0 {
        return Amount::from_cents(div_half_up(p, n as i128) as i64);
    }
    // r in 10⁻¹² fixed point; f = (1 + r)^n by repeated squaring.
    let r = div_half_up(annual_rate.millionths() as i128 * SCALE, MONTHLY_DENOM);
    let mul = |a: i128, b: i128| div_half_up(a * b, SCALE);
    let (mut f, mut base, mut e) = (SCALE, SCALE + r, n);
    while e > 0 {
        if e & 1 == 1 {
            f = mul(f, base);
        }
        e >>= 1;
        if e > 0 {
            base = mul(base, base);
        }
    }
    // payment = P · r · f / (f − 1), with r and f in SCALE units.
    Amount::from_cents(div_half_up(p * r * f, (f - SCALE) * SCALE) as i64)
}

/// Validate a loan before running it.
fn validate(loan: &Loan) -> Result<(), AmortizeError> {
    if !loan.principal.is_positive() || loan.principal > MAX_PRINCIPAL {
        return Err(AmortizeError::Principal);
    }
    if loan.term_months == 0 || loan.term_months > MAX_TERM_MONTHS {
        return Err(AmortizeError::Term(loan.term_months));
    }
    if loan.annual_rate.millionths() < 0 || loan.annual_rate > MAX_RATE {
        return Err(AmortizeError::Rate);
    }
    if loan.payment.is_some_and(|p| !p.is_positive()) {
        return Err(AmortizeError::Payment);
    }
    if loan.extra.iter().any(|e| !e.amount.is_positive()) {
        return Err(AmortizeError::Extra);
    }
    if loan.payoff.is_some_and(|p| p < loan.first_payment) {
        return Err(AmortizeError::Payoff);
    }
    Ok(())
}

/// Run the schedule. Errors on an invalid loan, or a payment that does not
/// cover a month's interest (the loan would never amortize).
pub fn amortize(loan: &Loan) -> Result<Schedule, AmortizeError> {
    validate(loan)?;
    let rate = loan.annual_rate;
    let payment = loan
        .payment
        .unwrap_or_else(|| level_payment(loan.principal, rate, loan.term_months));
    let mut extras: Vec<Extra> = loan.extra.clone();
    extras.sort_by_key(|e| e.on);
    let due = |k: u32| loan.first_payment.add_months(k as i32);

    // Extra principal dated before the first installment lowers the opening
    // principal; the rest is credited row by row.
    let mut balance = loan.principal;
    let mut pending = extras.into_iter().peekable();
    while let Some(e) = pending.next_if(|e| e.on < loan.first_payment) {
        balance = balance - e.amount.min(balance);
    }
    let opening_balance = balance;
    let mut rows = Vec::new();
    for k in 0..loan.term_months {
        if balance.is_zero() {
            break;
        }
        let on = due(k);
        if loan.payoff.is_some_and(|p| on > p) {
            break;
        }
        let interest = monthly_interest(balance, rate);
        let last = k + 1 == loan.term_months;
        let (kind, principal) = if last || balance + interest <= payment {
            (RowKind::Final, balance)
        } else {
            let principal = payment - interest;
            if !principal.is_positive() {
                return Err(AmortizeError::NeverAmortizes {
                    installment: k + 1,
                    payment,
                    interest,
                });
            }
            (RowKind::Regular, principal)
        };
        balance = balance - principal;
        // Credit every extra dated before the next installment.
        let next = due(k + 1);
        let mut extra = Amount::ZERO;
        while let Some(e) = pending.next_if(|e| e.on < next) {
            let applied = e.amount.min(balance);
            extra += applied;
            balance = balance - applied;
        }
        let kind = if kind == RowKind::Regular && balance.is_zero() {
            RowKind::Final
        } else {
            kind
        };
        rows.push(Installment {
            number: k + 1,
            due: on,
            kind,
            payment: principal + interest,
            interest,
            principal,
            extra,
            balance,
        });
    }
    if let Some(p) = loan.payoff {
        if balance.is_positive() {
            let since = rows.last().map_or(loan.first_payment, |r| r.due);
            let days = p.days() - since.days();
            let interest = Amount::from_cents(per_diem(balance, rate).cents() * days.max(0));
            rows.push(Installment {
                number: rows.len() as u32 + 1,
                due: p,
                kind: RowKind::Payoff,
                payment: balance + interest,
                interest,
                principal: balance,
                extra: Amount::ZERO,
                balance: Amount::ZERO,
            });
        }
    }
    Ok(Schedule {
        payment,
        opening_balance,
        rows,
    })
}

// ------------------------------------------------------------------ the 1098 check

/// A servicer's captured loan figures (`loan-summary/v1`), typed. Every field
/// but the identity is optional: each servicer fills its own subset, and the
/// check names what it lacked rather than guessing.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct CapturedLoan {
    pub provider: String,
    /// The snapshot date.
    pub as_of: Option<Ymd>,
    pub principal_balance: Option<Amount>,
    pub rate: Option<Rate>,
    /// Monthly principal and interest.
    pub payment: Option<Amount>,
    /// The next installment due.
    pub next_due: Option<Ymd>,
    pub original_amount: Option<Amount>,
    pub term_months: Option<u32>,
    pub maturity: Option<Ymd>,
    pub ytd_interest_paid: Option<Amount>,
    pub ytd_principal_paid: Option<Amount>,
    pub delinquent_payments: Option<u32>,
}

/// The likely cause of a mismatch between the schedule and the servicer.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Cause {
    /// An installment due by the snapshot date was not paid.
    MissedPayment,
    /// More principal was paid this year than the schedule calls for.
    ExtraPrincipal,
    /// The P&I does not match the original terms at today's rate.
    RateChange,
    /// The gap is about one installment's interest: a payment posted in a
    /// different period than it was due.
    PaymentTiming,
    /// None of the above fits.
    Unexplained,
}

impl Cause {
    pub fn as_str(self) -> &'static str {
        match self {
            Cause::MissedPayment => "missed-payment",
            Cause::ExtraPrincipal => "extra-principal",
            Cause::RateChange => "rate-change",
            Cause::PaymentTiming => "payment-timing",
            Cause::Unexplained => "unexplained",
        }
    }

    pub fn reason(self) -> &'static str {
        match self {
            Cause::MissedPayment => {
                "an installment due by the snapshot date is unpaid, so less interest was \
                 received than the schedule expects"
            }
            Cause::ExtraPrincipal => {
                "more principal was paid this year than the schedule calls for (a \
                 curtailment), which lowers every later installment's interest"
            }
            Cause::RateChange => {
                "the monthly P&I does not match the original terms at today's rate: the rate \
                 changed, or the loan was modified or recast"
            }
            Cause::PaymentTiming => {
                "the gap is about one installment's interest: a payment posted in a \
                 different period than it was due (a January payment made in December, or a \
                 payment held in suspense while an escrow shortage was covered)"
            }
            Cause::Unexplained => {
                "no single cause fits; compare the servicer's transaction history with the \
                 schedule"
            }
        }
    }
}

/// The verdict of a check.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Status {
    /// Within the tolerance.
    Match,
    /// Beyond the tolerance; see the causes.
    Mismatch,
    /// The capture lacks a figure the check needs.
    NotComparable,
}

impl Status {
    pub fn as_str(self) -> &'static str {
        match self {
            Status::Match => "match",
            Status::Mismatch => "mismatch",
            Status::NotComparable => "not-comparable",
        }
    }
}

/// The original-terms comparison: the loan as written versus today.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct OriginalTerms {
    pub first_payment: Ymd,
    /// The level payment of the original amount and term at today's rate.
    pub level_payment: Amount,
    /// Whether the servicer's P&I is within a dollar of it.
    pub payment_matches: bool,
    /// The original schedule's balance before the next installment.
    pub scheduled_balance: Amount,
    /// Scheduled minus captured: positive when the loan is ahead of
    /// schedule (prepaid principal), negative when behind.
    pub ahead_by: Amount,
}

/// The 1098 sanity check of one captured mortgage.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MortgageCheck {
    pub provider: String,
    pub year: Option<u16>,
    pub status: Status,
    /// The capture's missing figures (for `NotComparable`).
    pub missing: Vec<&'static str>,
    /// Why the captured figures do not make an amortizable loan (for
    /// `NotComparable` with nothing missing): a zero start-of-year balance
    /// (paid off), a rate past the engine's limit, a P&I under the interest.
    pub unusable: Option<AmortizeError>,
    /// Installments counted as paid this year (due in the year, before the
    /// next due date).
    pub installments_paid: u32,
    /// Installments due in the year by the snapshot date (less a 15-day
    /// grace period).
    pub installments_due: u32,
    /// The balance at the start of the year: captured balance + YTD principal.
    pub start_of_year_balance: Option<Amount>,
    /// The schedule's interest for the installments due this year by the
    /// snapshot date, or paid when more were paid (a borrower ahead).
    pub expected_ytd_interest: Option<Amount>,
    pub captured_ytd_interest: Option<Amount>,
    /// Captured minus expected.
    pub difference: Option<Amount>,
    /// Principal paid this year beyond the schedule's (captured YTD principal
    /// minus the schedule's): extra principal, when positive.
    pub extra_principal_ytd: Option<Amount>,
    pub tolerance: Amount,
    /// The schedule's interest for every installment due in the year, from
    /// the start-of-year balance: the 1098 box 1 an on-schedule year reports.
    pub scheduled_box1: Option<Amount>,
    /// Captured YTD interest plus the scheduled interest of the installments
    /// still due this year: the best estimate of the 1098 box 1 to come.
    pub projected_box1: Option<Amount>,
    pub original_terms: Option<OriginalTerms>,
    pub causes: Vec<Cause>,
}

/// The default tolerance: the engine replicates the servicer's rounding, so a
/// clean year matches to the cent; $5 absorbs a servicer's own odd-cent
/// adjustments without hiding a missed or extra payment.
pub const DEFAULT_TOLERANCE: Amount = Amount::from_cents(500);

/// The late-charge grace period: an installment counts as due once this many
/// days have passed since its due date.
const GRACE_DAYS: i64 = 15;

/// Rebuild the year from a captured mortgage and compare it with the
/// servicer's year-to-date interest. Pure.
pub fn check_mortgage(c: &CapturedLoan, tolerance: Amount) -> MortgageCheck {
    let mut out = MortgageCheck {
        provider: c.provider.clone(),
        year: c.as_of.map(|d| d.year),
        status: Status::NotComparable,
        missing: Vec::new(),
        unusable: None,
        installments_paid: 0,
        installments_due: 0,
        start_of_year_balance: None,
        expected_ytd_interest: None,
        captured_ytd_interest: c.ytd_interest_paid,
        difference: None,
        extra_principal_ytd: None,
        tolerance,
        scheduled_box1: None,
        projected_box1: None,
        original_terms: None,
        causes: Vec::new(),
    };
    let fields: [(&'static str, bool); 7] = [
        ("as_of", c.as_of.is_some()),
        ("principal_balance", c.principal_balance.is_some()),
        ("interest_rate", c.rate.is_some()),
        ("monthly_principal_interest", c.payment.is_some()),
        ("due_date", c.next_due.is_some()),
        ("ytd_interest_paid", c.ytd_interest_paid.is_some()),
        ("ytd_principal_paid", c.ytd_principal_paid.is_some()),
    ];
    out.missing = fields
        .iter()
        .filter(|(_, ok)| !ok)
        .map(|(k, _)| *k)
        .collect();
    let (
        Some(as_of),
        Some(balance),
        Some(rate),
        Some(payment),
        Some(next_due),
        Some(ytd_interest),
        Some(ytd_principal),
    ) = (
        c.as_of,
        c.principal_balance,
        c.rate,
        c.payment,
        c.next_due,
        c.ytd_interest_paid,
        c.ytd_principal_paid,
    )
    else {
        return out;
    };
    let year = as_of.year;
    // The installment grid runs through the next due date. Its January
    // installment opens the year; those before the next due date are paid.
    let jan = Ymd {
        year,
        month: 1,
        day: 1,
    };
    // A next due date before January (a borrower behind since last year)
    // steps forward to January: nothing this year is paid.
    let back = jan.months_until(next_due);
    let first_in_year = next_due.add_months(-back);
    let paid = back.clamp(0, 12) as u32;
    let due_by = (0..12)
        .map(|k| first_in_year.add_months(k))
        .filter(|d| d.year == year && d.days() + GRACE_DAYS <= as_of.days())
        .count() as u32;
    out.installments_paid = paid;
    out.installments_due = due_by;

    let start = balance + ytd_principal;
    out.start_of_year_balance = Some(start);
    let remaining_term = c
        .maturity
        .map(|m| (first_in_year.months_until(m) + 1).max(1) as u32)
        .unwrap_or(MAX_TERM_MONTHS)
        .min(MAX_TERM_MONTHS);
    let on_schedule = Loan {
        principal: start,
        annual_rate: rate,
        term_months: remaining_term,
        first_payment: first_in_year,
        payment: Some(payment),
        extra: Vec::new(),
        payoff: None,
    };
    let year_schedule = match amortize(&on_schedule) {
        Ok(s) => s,
        Err(e) => {
            out.unusable = Some(e);
            return out;
        }
    };
    let in_year: Vec<&Installment> = year_schedule
        .rows
        .iter()
        .filter(|r| r.due.year == year)
        .collect();
    // The schedule expects every installment due by now — or every one paid,
    // when the borrower is ahead. An unpaid due installment is then a gap.
    let counted = paid.max(due_by) as usize;
    let expected: Amount = in_year.iter().take(counted).map(|r| r.interest).sum();
    let expected_principal: Amount = in_year.iter().take(counted).map(|r| r.principal).sum();
    out.expected_ytd_interest = Some(expected);
    out.extra_principal_ytd = Some(ytd_principal - expected_principal);
    out.scheduled_box1 = Some(year_schedule.interest_in_year(year));

    // The rest of the year, from the captured balance.
    let rest = remaining_loan(balance, rate, payment, next_due, c.maturity);
    let remaining = if balance.is_positive() {
        amortize(&rest).map_or(Amount::ZERO, |s| s.interest_in_year(year))
    } else {
        Amount::ZERO
    };
    out.projected_box1 = Some(ytd_interest + remaining);

    out.original_terms = original_terms(c, rate, payment, balance, next_due);

    let difference = ytd_interest - expected;
    out.difference = Some(difference);
    if difference.abs() <= tolerance {
        out.status = Status::Match;
        return out;
    }
    out.status = Status::Mismatch;
    if due_by > paid || c.delinquent_payments.is_some_and(|n| n > 0) {
        out.causes.push(Cause::MissedPayment);
    }
    if ytd_principal - expected_principal > tolerance {
        out.causes.push(Cause::ExtraPrincipal);
    }
    if out.original_terms.is_some_and(|o| !o.payment_matches) {
        out.causes.push(Cause::RateChange);
    }
    // About one installment's interest either way: a payment posted in a
    // different period than due.
    let one = in_year.first().map_or(Amount::ZERO, |r| r.interest);
    let slack = tolerance.max(Amount::from_cents(one.cents() / 10));
    if (difference.abs() - one).abs() <= slack {
        out.causes.push(Cause::PaymentTiming);
    }
    if out.causes.is_empty() {
        out.causes.push(Cause::Unexplained);
    }
    out
}

/// The loan from a captured balance onward: `balance` owed before the
/// installment due `next_due`, the stated P&I, and the months left to
/// `maturity` (the engine's longest term when the capture names none). The
/// rest of the year the 1098 check projects (`projected_box1`) and the
/// rental projection's remaining interest (`estimate::rental_projection`)
/// are both this loan's schedule.
pub fn remaining_loan(
    balance: Amount,
    rate: Rate,
    payment: Amount,
    next_due: Ymd,
    maturity: Option<Ymd>,
) -> Loan {
    Loan {
        principal: balance,
        annual_rate: rate,
        term_months: maturity
            .map(|m| (next_due.months_until(m) + 1).max(1) as u32)
            .unwrap_or(MAX_TERM_MONTHS)
            .min(MAX_TERM_MONTHS),
        first_payment: next_due,
        payment: Some(payment),
        extra: Vec::new(),
        payoff: None,
    }
}

/// The loan as originally written, rebuilt from the capture's original
/// amount, term and maturity at today's rate. `None` when the capture lacks
/// any of them, or when the original amount or term is outside the bounds
/// the schedule supports ([`MAX_PRINCIPAL`], [`MAX_TERM_MONTHS`]).
fn original_terms(
    c: &CapturedLoan,
    rate: Rate,
    payment: Amount,
    balance: Amount,
    next_due: Ymd,
) -> Option<OriginalTerms> {
    let (original, term, maturity) = (c.original_amount?, c.term_months?, c.maturity?);
    if term == 0 || term > MAX_TERM_MONTHS {
        return None;
    }
    // `level_payment` holds its fixed-point bound only up to MAX_PRINCIPAL;
    // a captured original amount outside it rebuilds nothing.
    if !original.is_positive() || original > MAX_PRINCIPAL {
        return None;
    }
    let first_payment = maturity.add_months(1 - term as i32);
    let level = level_payment(original, rate, term);
    let schedule = amortize(&Loan {
        principal: original,
        annual_rate: rate,
        term_months: term,
        first_payment,
        payment: Some(payment),
        extra: Vec::new(),
        payoff: None,
    })
    .ok()?;
    // The balance before the next installment: after the one due a month
    // earlier.
    let scheduled = schedule.balance_on(next_due.add_months(-1));
    Some(OriginalTerms {
        first_payment,
        level_payment: level,
        payment_matches: (level - payment).abs() <= Amount::from_cents(100),
        scheduled_balance: scheduled,
        ahead_by: scheduled - balance,
    })
}

// ------------------------------------------------------------------ student loans

/// One student loan's balance and rate (`loan-list/v1`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct StudentLoan {
    pub balance: Amount,
    pub rate: Rate,
}

/// The 1098-E side for one student-loan book: the year's accrual estimate.
/// Always not-comparable (see [`student_loan_accrual`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StudentLoanEstimate {
    pub provider: String,
    pub as_of: Ymd,
    /// Loans with a balance and a rate.
    pub loans: usize,
    /// Loans left out for lacking either.
    pub skipped: usize,
    pub accrual: Amount,
}

impl StudentLoanEstimate {
    pub const REASON: &'static str = "the capture carries no interest-paid figure; the 1098-E \
        reports interest paid. The estimate is the year's simple daily interest at today's \
        balances: what a current borrower would pay.";

    pub fn year(&self) -> u16 {
        self.as_of.year
    }
}

/// Interest a book of student loans accrues over `year` at today's balances:
/// simple daily interest (each loan's per diem × the year's days), the way
/// federal servicers accrue it. The 1098-E reports interest **paid**, which
/// no capture carries, so this is the accrual a fully current borrower would
/// pay — an estimate, never a comparison.
pub fn student_loan_accrual(loans: &[StudentLoan], year: u16) -> Amount {
    let days = i64::from(crate::core::time::days_in_year(year));
    loans
        .iter()
        .map(|l| Amount::from_cents(per_diem(l.balance, l.rate).cents() * days))
        .sum()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn d(s: &str) -> Ymd {
        Ymd::parse(s).unwrap()
    }
    fn amt(s: &str) -> Amount {
        Amount::parse(s).unwrap()
    }
    fn pct(s: &str) -> Rate {
        Rate::from_percent_str(s).unwrap()
    }
    fn loan(principal: &str, rate: &str, term: u32, first: &str) -> Loan {
        Loan {
            principal: amt(principal),
            annual_rate: pct(rate),
            term_months: term,
            first_payment: d(first),
            payment: None,
            extra: Vec::new(),
            payoff: None,
        }
    }

    // The published example: the CFPB's model Loan Estimate H-24(B), "Fixed
    // Rate Loan Sample" (12 CFR 1026 Appendix H; files.consumerfinance.gov/f/
    // 201403_cfpb_loan-estimate_fixed-rate-loan-sample-H24B.pdf): $162,000 at
    // 3.875% for 30 years — "Monthly Principal & Interest $761.78", and under
    // Comparisons "In 5 Years … $15,773 Principal you will have paid off".
    #[test]
    fn the_cfpb_h24b_sample_loan_reproduces_its_published_figures() {
        let s = amortize(&loan("162000", "3.875%", 360, "2014-05-01")).unwrap();
        assert_eq!(s.payment, amt("761.78"));
        // Month 1: 162,000 × 3.875% ÷ 12 = 523.125 → 523.13 (half up).
        assert_eq!(s.rows[0].interest, amt("523.13"));
        assert_eq!(s.rows[0].principal, amt("238.65"));
        // Principal paid off in five years, to the dollar the form shows.
        let paid_off = amt("162000") - s.rows[59].balance;
        assert_eq!(paid_off, amt("15772.58"));
        assert_eq!((paid_off.cents() + 50) / 100, 15_773);
        // 360 installments; the rounded-down payment leaves a long final one.
        assert_eq!(s.rows.len(), 360);
        let last = s.rows.last().unwrap();
        assert_eq!(last.kind, RowKind::Final);
        assert_eq!(last.payment, amt("764.68"));
        assert_eq!(last.balance, Amount::ZERO);
        assert_eq!(s.total_interest(), amt("112243.70"));
    }

    #[test]
    fn interest_and_principal_reconcile_to_the_cent() {
        let s = amortize(&loan("250000", "6.5%", 360, "2026-02-01")).unwrap();
        let principal: Amount = s.rows.iter().map(|r| r.principal + r.extra).sum();
        assert_eq!(principal, amt("250000"));
        let paid: Amount = s.rows.iter().map(|r| r.payment).sum();
        assert_eq!(paid, principal + s.total_interest());
        // Year attribution by due date: February–December 2026 is 11 rows.
        let y2026 = s.rows.iter().filter(|r| r.due.year == 2026).count();
        assert_eq!(y2026, 11);
        assert_eq!(
            s.interest_in_year(2026),
            s.rows[..11].iter().map(|r| r.interest).sum::<Amount>()
        );
    }

    #[test]
    fn a_rounded_up_payment_ends_on_a_short_final_installment() {
        // $1,000 at 12% over 12 months: 88.8488 → 88.85, a hair too much.
        let s = amortize(&loan("1000", "12%", 12, "2026-01-01")).unwrap();
        assert_eq!(s.payment, amt("88.85"));
        assert_eq!(s.rows.len(), 12);
        let last = s.rows.last().unwrap();
        assert_eq!(last.kind, RowKind::Final);
        assert!(last.payment < s.payment, "final {:?}", last.payment);
        assert_eq!(last.payment, amt("88.84"));
        assert_eq!(last.balance, Amount::ZERO);
    }

    #[test]
    fn extra_principal_lowers_later_interest_and_ends_the_loan_early() {
        let base = loan("20000", "6%", 60, "2026-01-01");
        let plain = amortize(&base).unwrap();
        let mut with_extra = base.clone();
        with_extra.extra = vec![Extra {
            on: d("2026-03-10"),
            amount: amt("5000"),
        }];
        let s = amortize(&with_extra).unwrap();
        // Credited after the March installment: April's interest falls.
        assert_eq!(s.rows[2].extra, amt("5000"));
        assert_eq!(s.rows[2].balance, plain.rows[2].balance - amt("5000"));
        assert_eq!(
            s.rows[3].interest,
            monthly_interest(s.rows[2].balance, pct("6%"))
        );
        assert!(s.rows[3].interest < plain.rows[3].interest);
        // Same payment, so the loan ends early on a short final installment.
        assert!(s.rows.len() < 60);
        let last = s.rows.last().unwrap();
        assert_eq!(last.kind, RowKind::Final);
        assert!(last.payment < s.payment);
        assert!(s.total_interest() < plain.total_interest());
        // Extra principal before the first installment lowers the opening
        // balance.
        let mut upfront = base.clone();
        upfront.extra = vec![Extra {
            on: d("2025-12-15"),
            amount: amt("1000"),
        }];
        let u = amortize(&upfront).unwrap();
        assert_eq!(u.opening_balance, amt("19000"));
        assert_eq!(u.rows[0].interest, amt("95.00"));
    }

    #[test]
    fn an_extra_payment_larger_than_the_balance_retires_it_and_stops() {
        let mut l = loan("5000", "5%", 24, "2026-01-01");
        l.extra = vec![Extra {
            on: d("2026-02-01"),
            amount: amt("99999"),
        }];
        let s = amortize(&l).unwrap();
        assert_eq!(s.rows.len(), 2);
        assert_eq!(s.rows[1].kind, RowKind::Final);
        assert_eq!(s.rows[1].balance, Amount::ZERO);
    }

    #[test]
    fn a_mid_year_refinance_splits_the_year_across_two_loans() {
        // Old loan paid off 2026-06-15 by a refinance; the new loan's first
        // installment is August 1st.
        let mut old = loan("300000", "7%", 360, "2025-01-01");
        old.payoff = Some(d("2026-06-15"));
        let old_s = amortize(&old).unwrap();
        let payoff = old_s.rows.last().unwrap();
        assert_eq!(payoff.kind, RowKind::Payoff);
        assert_eq!(payoff.due, d("2026-06-15"));
        assert_eq!(payoff.balance, Amount::ZERO);
        // Installments through June 1st, then 14 days of per diem.
        let june = old_s.rows[old_s.rows.len() - 2];
        assert_eq!(june.due, d("2026-06-01"));
        assert_eq!(
            payoff.interest,
            Amount::from_cents(per_diem(june.balance, pct("7%")).cents() * 14)
        );
        assert_eq!(payoff.principal, june.balance);
        // The old servicer's 1098: six 2026 installments plus the payoff.
        let old_2026: Amount = old_s.rows[12..].iter().map(|r| r.interest).sum();
        assert_eq!(old_s.rows[12..].len(), 7);
        assert_eq!(old_s.interest_in_year(2026), old_2026);

        let new = loan(&payoff.principal.money().amount, "6%", 360, "2026-08-01");
        let new_s = amortize(&new).unwrap();
        assert_eq!(new_s.rows.iter().filter(|r| r.due.year == 2026).count(), 5);
        let year = old_s.interest_in_year(2026) + new_s.interest_in_year(2026);
        assert_eq!(
            year,
            old_2026 + new_s.rows[..5].iter().map(|r| r.interest).sum::<Amount>()
        );
        // A partial-year split on the old loan: Jan–Mar vs the rest.
        let q1 = old_s.interest_between(d("2026-01-01"), d("2026-04-01"));
        let rest = old_s.interest_between(d("2026-04-01"), d("2027-01-01"));
        assert_eq!(q1 + rest, old_s.interest_in_year(2026));
    }

    #[test]
    fn due_dates_keep_their_day_and_clamp_short_months() {
        let s = amortize(&loan("1000", "5%", 3, "2026-01-31")).unwrap();
        let dues: Vec<String> = s.rows.iter().map(|r| r.due.iso()).collect();
        assert_eq!(dues, ["2026-01-31", "2026-02-28", "2026-03-31"]);
        assert_eq!(d("2027-11-15").add_months(-11), d("2026-12-15"));
    }

    #[test]
    fn a_zero_rate_divides_evenly_and_the_final_row_absorbs_the_cents() {
        let s = amortize(&loan("100", "0%", 3, "2026-01-01")).unwrap();
        assert_eq!(s.payment, amt("33.33"));
        assert_eq!(s.rows[2].payment, amt("33.34"));
        assert_eq!(s.total_interest(), Amount::ZERO);
    }

    #[test]
    fn invalid_loans_are_rejected() {
        assert!(amortize(&loan("0", "5%", 12, "2026-01-01")).is_err());
        assert!(amortize(&loan("1000", "5%", 0, "2026-01-01")).is_err());
        assert!(amortize(&loan("1000", "5%", 481, "2026-01-01")).is_err());
        assert!(amortize(&loan("1000", "26%", 12, "2026-01-01")).is_err());
        let mut short = loan("100000", "6%", 360, "2026-01-01");
        short.payment = Some(amt("400")); // under the 500.00 interest
        assert!(matches!(
            amortize(&short),
            Err(AmortizeError::NeverAmortizes { installment: 1, .. })
        ));
        assert_eq!(
            amortize(&loan("100000001", "5%", 12, "2026-01-01")),
            Err(AmortizeError::Principal)
        );
        assert!(Ymd::parse("2026-02-30").is_err());
    }

    #[test]
    fn the_level_payment_holds_at_the_engine_limits() {
        // 25% for 40 years must not overflow the fixed point.
        let p = level_payment(amt("10000000"), MAX_RATE, MAX_TERM_MONTHS);
        assert!(p > monthly_interest(amt("10000000"), MAX_RATE));
        assert_eq!(
            level_payment(amt("200000"), pct("6.5%"), 360),
            amt("1264.14")
        );
    }

    /// A synthetic captured mortgage that is exactly on schedule through
    /// September 2026, built from the engine itself.
    fn on_schedule_capture() -> CapturedLoan {
        let l = loan("300000", "6%", 360, "2024-01-01");
        let s = amortize(&l).unwrap();
        // 2026 installments due Jan..Sep are paid; Oct 1 is next.
        let paid: Vec<&Installment> = s
            .rows
            .iter()
            .filter(|r| r.due.year == 2026 && r.due.month <= 9)
            .collect();
        CapturedLoan {
            provider: "test-servicer".into(),
            as_of: Some(d("2026-09-23")),
            principal_balance: Some(paid.last().unwrap().balance),
            rate: Some(pct("6%")),
            payment: Some(s.payment),
            next_due: Some(d("2026-10-01")),
            original_amount: Some(amt("300000")),
            term_months: Some(360),
            maturity: Some(d("2053-12-01")),
            ytd_interest_paid: Some(paid.iter().map(|r| r.interest).sum()),
            ytd_principal_paid: Some(paid.iter().map(|r| r.principal).sum()),
            delinquent_payments: Some(0),
        }
    }

    #[test]
    fn an_on_schedule_mortgage_matches_to_the_cent() {
        let c = on_schedule_capture();
        let check = check_mortgage(&c, DEFAULT_TOLERANCE);
        assert_eq!(check.status, Status::Match, "{check:?}");
        assert_eq!(check.difference, Some(Amount::ZERO));
        assert_eq!(check.extra_principal_ytd, Some(Amount::ZERO));
        assert_eq!(check.installments_paid, 9);
        assert_eq!(check.installments_due, 9);
        let full = amortize(&loan("300000", "6%", 360, "2024-01-01")).unwrap();
        assert_eq!(check.scheduled_box1, Some(full.interest_in_year(2026)));
        assert_eq!(check.projected_box1, Some(full.interest_in_year(2026)));
        let o = check.original_terms.unwrap();
        assert_eq!(o.first_payment, d("2024-01-01"));
        assert!(o.payment_matches);
        assert_eq!(o.ahead_by, Amount::ZERO);
        assert!(check.causes.is_empty());
    }

    #[test]
    fn an_original_amount_past_the_principal_bound_rebuilds_nothing() {
        let mut c = on_schedule_capture();
        c.original_amount = Some(Amount::from_cents(i64::MAX / 2));
        let check = check_mortgage(&c, DEFAULT_TOLERANCE);
        assert_eq!(check.original_terms, None);
        assert_eq!(check.status, Status::Match, "{check:?}");
        c.original_amount = Some(amt("-1"));
        assert_eq!(check_mortgage(&c, DEFAULT_TOLERANCE).original_terms, None);
    }

    #[test]
    fn a_missed_payment_is_named() {
        // September was not paid: the next due date stays September 1st and
        // the servicer's YTD lacks that installment.
        let mut c = on_schedule_capture();
        let full = amortize(&loan("300000", "6%", 360, "2024-01-01")).unwrap();
        let sept = full.rows.iter().find(|r| r.due == d("2026-09-01")).unwrap();
        let aug = full.rows.iter().find(|r| r.due == d("2026-08-01")).unwrap();
        c.next_due = Some(d("2026-09-01"));
        c.principal_balance = Some(aug.balance);
        c.ytd_interest_paid = Some(c.ytd_interest_paid.unwrap() - sept.interest);
        c.ytd_principal_paid = Some(c.ytd_principal_paid.unwrap() - sept.principal);
        let check = check_mortgage(&c, DEFAULT_TOLERANCE);
        assert_eq!(check.installments_paid, 8);
        assert_eq!(check.installments_due, 9);
        assert_eq!(check.status, Status::Mismatch);
        assert_eq!(check.difference, Some(-sept.interest));
        assert_eq!(check.causes[0], Cause::MissedPayment, "{check:?}");
        // Within the grace period the same capture is not yet late.
        c.as_of = Some(d("2026-09-10"));
        let check = check_mortgage(&c, DEFAULT_TOLERANCE);
        assert_eq!(check.installments_due, 8);
        assert_eq!(check.status, Status::Match);
    }

    #[test]
    fn a_borrower_behind_since_last_year_paid_nothing_this_year() {
        let mut c = on_schedule_capture();
        c.next_due = Some(d("2025-11-01"));
        c.ytd_interest_paid = Some(Amount::ZERO);
        c.ytd_principal_paid = Some(Amount::ZERO);
        let check = check_mortgage(&c, DEFAULT_TOLERANCE);
        assert_eq!(check.installments_paid, 0);
        assert_eq!(check.installments_due, 9);
        assert_eq!(check.status, Status::Mismatch);
        assert_eq!(check.causes[0], Cause::MissedPayment);
    }

    /// The rest of the loan runs from the next due date to maturity: the
    /// term counts the installments from `next_due` through the maturity
    /// date, inclusive — the engine's longest term without one.
    #[test]
    fn the_remaining_loan_runs_from_the_next_due_date_to_maturity() {
        let rest = |next: &str, maturity: Option<&str>| {
            remaining_loan(
                amt("180000"),
                pct("6%"),
                amt("1200"),
                d(next),
                maturity.map(d),
            )
        };
        let l = rest("2026-11-01", Some("2053-06-01"));
        assert_eq!(l.term_months, 320);
        assert_eq!(
            (l.first_payment, l.payment),
            (d("2026-11-01"), Some(amt("1200")))
        );
        assert_eq!((l.principal, l.payoff), (amt("180000"), None));
        assert_eq!(rest("2026-11-01", None).term_months, MAX_TERM_MONTHS);
        // A next due date before January (a borrower behind since last year)
        // keeps every overdue installment in the term.
        assert_eq!(rest("2025-11-01", Some("2026-03-01")).term_months, 5);
        // A maturity already past still leaves the one installment owed.
        assert_eq!(rest("2026-11-01", Some("2026-01-01")).term_months, 1);
    }

    /// A borrower behind since last year on a loan maturing this year: the
    /// rest of the year runs from the overdue December installment through
    /// the March maturity, so March's interest counts toward the 1098
    /// projection. (Before `remaining_loan`, the rest-of-year term was
    /// counted from January and ended a month early: 25.09, not 30.13.)
    #[test]
    fn a_behind_borrowers_projection_keeps_the_maturing_installment() {
        let c = CapturedLoan {
            provider: "test-servicer".into(),
            as_of: Some(d("2026-02-20")),
            principal_balance: Some(amt("4000")),
            rate: Some(pct("6%")),
            payment: Some(amt("1012.56")),
            next_due: Some(d("2025-12-01")),
            maturity: Some(d("2026-03-01")),
            ytd_interest_paid: Some(Amount::ZERO),
            ytd_principal_paid: Some(Amount::ZERO),
            ..CapturedLoan::default()
        };
        let check = check_mortgage(&c, DEFAULT_TOLERANCE);
        assert_eq!(check.installments_paid, 0);
        assert_eq!(check.installments_due, 2);
        // Jan 15.04 + Feb 10.05 + Mar 5.04 (Dec 2025's 20.00 is last year's).
        assert_eq!(check.projected_box1, Some(amt("30.13")));
        assert_eq!(check.status, Status::Mismatch);
        assert_eq!(check.causes[0], Cause::MissedPayment);
    }

    #[test]
    fn a_borrower_paid_ahead_is_not_flagged() {
        // October's installment paid early: the next due date is November.
        let mut c = on_schedule_capture();
        let full = amortize(&loan("300000", "6%", 360, "2024-01-01")).unwrap();
        let oct = full.rows.iter().find(|r| r.due == d("2026-10-01")).unwrap();
        c.next_due = Some(d("2026-11-01"));
        c.principal_balance = Some(oct.balance);
        c.ytd_interest_paid = Some(c.ytd_interest_paid.unwrap() + oct.interest);
        c.ytd_principal_paid = Some(c.ytd_principal_paid.unwrap() + oct.principal);
        let check = check_mortgage(&c, DEFAULT_TOLERANCE);
        assert_eq!(check.installments_paid, 10);
        assert_eq!(check.status, Status::Match, "{check:?}");
        assert_eq!(check.projected_box1, Some(full.interest_in_year(2026)));
    }

    #[test]
    fn extra_principal_this_year_is_named() {
        // $20,000 extra paid with the March installment.
        let mut l = loan("300000", "6%", 360, "2024-01-01");
        l.extra = vec![Extra {
            on: d("2026-03-05"),
            amount: amt("20000"),
        }];
        let s = amortize(&l).unwrap();
        let paid: Vec<&Installment> = s
            .rows
            .iter()
            .filter(|r| r.due.year == 2026 && r.due.month <= 9)
            .collect();
        let mut c = on_schedule_capture();
        c.principal_balance = Some(paid.last().unwrap().balance);
        c.ytd_interest_paid = Some(paid.iter().map(|r| r.interest).sum());
        c.ytd_principal_paid = Some(paid.iter().map(|r| r.principal + r.extra).sum());
        let check = check_mortgage(&c, DEFAULT_TOLERANCE);
        assert_eq!(check.status, Status::Mismatch, "{check:?}");
        assert!(check.difference.unwrap().is_negative());
        assert_eq!(check.causes, [Cause::ExtraPrincipal]);
        // The curtailment, plus the principal its lower interest shifted
        // into each later installment.
        let beyond = check.extra_principal_ytd.unwrap();
        assert!(beyond > amt("20000") && beyond < amt("21000"), "{beyond:?}");
        // The projection runs the rest of the year from the lower balance.
        assert_eq!(check.projected_box1, Some(s.interest_in_year(2026)));
        // Ahead of the original schedule by the curtailment, net of its
        // effect on later principal.
        assert!(check.original_terms.unwrap().ahead_by > amt("20000"));
    }

    #[test]
    fn a_rate_change_is_named() {
        // The servicer now charges 7% on a loan written at 6%: its P&I no
        // longer matches the original terms at today's rate, and the year's
        // interest differs from what the captured rate would produce.
        let mut c = on_schedule_capture();
        c.rate = Some(pct("7%"));
        let check = check_mortgage(&c, DEFAULT_TOLERANCE);
        assert_eq!(check.status, Status::Mismatch);
        assert!(check.causes.contains(&Cause::RateChange), "{check:?}");
        assert!(!check.original_terms.unwrap().payment_matches);
    }

    #[test]
    fn about_one_installment_of_interest_reads_as_payment_timing() {
        // The January installment was paid in December 2025, so the
        // servicer's 2026 YTD lacks it.
        let mut c = on_schedule_capture();
        let full = amortize(&loan("300000", "6%", 360, "2024-01-01")).unwrap();
        let jan = full.rows.iter().find(|r| r.due == d("2026-01-01")).unwrap();
        c.ytd_interest_paid = Some(c.ytd_interest_paid.unwrap() - jan.interest);
        c.ytd_principal_paid = Some(c.ytd_principal_paid.unwrap() - jan.principal);
        let check = check_mortgage(&c, DEFAULT_TOLERANCE);
        assert_eq!(check.status, Status::Mismatch);
        assert!(check.causes.contains(&Cause::PaymentTiming), "{check:?}");
    }

    #[test]
    fn a_capture_without_ytd_figures_is_not_comparable() {
        let mut c = on_schedule_capture();
        c.ytd_interest_paid = None;
        let check = check_mortgage(&c, DEFAULT_TOLERANCE);
        assert_eq!(check.status, Status::NotComparable);
        assert_eq!(check.missing, ["ytd_interest_paid"]);
    }

    #[test]
    fn a_paid_off_loan_is_not_comparable_for_its_balance_not_its_payment() {
        let mut c = on_schedule_capture();
        c.principal_balance = Some(Amount::ZERO);
        c.ytd_principal_paid = Some(Amount::ZERO);
        let check = check_mortgage(&c, DEFAULT_TOLERANCE);
        assert_eq!(check.status, Status::NotComparable);
        assert!(check.missing.is_empty());
        assert_eq!(check.unusable, Some(AmortizeError::Principal));
    }

    #[test]
    fn a_tolerance_absorbs_odd_cents() {
        let mut c = on_schedule_capture();
        c.ytd_interest_paid = Some(c.ytd_interest_paid.unwrap() + amt("0.03"));
        assert_eq!(check_mortgage(&c, DEFAULT_TOLERANCE).status, Status::Match);
        assert_eq!(check_mortgage(&c, Amount::ZERO).status, Status::Mismatch);
    }

    #[test]
    fn student_loans_accrue_simple_daily_interest() {
        let loans = [
            StudentLoan {
                balance: amt("10000"),
                rate: pct("5%"),
            },
            StudentLoan {
                balance: amt("3650"),
                rate: pct("4%"),
            },
        ];
        // 10,000 × 5% ÷ 365 = 1.369… → 1.37 a day; 3,650 × 4% ÷ 365 = 0.40.
        assert_eq!(student_loan_accrual(&loans, 2026), amt("646.05"));
        assert_eq!(student_loan_accrual(&loans, 2028), amt("647.82"));
    }
}
