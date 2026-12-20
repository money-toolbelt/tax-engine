//! Debts: how each loan's interest is treated, and the loans a snapshot
//! describes.

use super::*;

/// A debt's interest treatment: a rental-property mortgage when an open entity
/// linked to `provider` names a rental property ([`Entity::property_key`]),
/// else the registry's ([`PositionSource::interest_treatment`]), else none.
pub fn treatment_for(entities: &[Entity], provider: &str) -> Option<InterestTreatment> {
    let rental = entities.iter().any(|e| {
        e.linked_cli() == Some(provider)
            && e.property_key().is_some()
            && e.lifecycle() != crate::store::EntityStatus::Closed
    });
    if rental {
        return Some(InterestTreatment::RentalMortgage);
    }
    source_for(provider).and_then(|s| s.interest_treatment)
}

/// Why a debt reads as non-deductible when the registry leaves its
/// treatment to the household (a mortgage servicer's) and no open entity
/// linked to `provider` names a rental property: the sentence the debt row
/// carries as `interest_treatment_note` and [`DebtPosition::treatment_note`]
/// passes on. A rental's mortgage needs the key ([`Entity::property`]); the
/// predecessor's registry assumed it for one servicer, and a household that
/// relied on that sees this until the entity has it. `None` for a provider
/// whose registry row names a treatment, or that is not a debt source.
pub(super) fn unkeyed_mortgage(entities: &[Entity], provider: &str) -> Option<String> {
    let source = source_for(provider)?;
    if source.kind != PositionKind::Debt || source.interest_treatment.is_some() {
        return None;
    }
    let entity = entities.iter().find(|e| {
        e.linked_cli() == Some(provider) && e.lifecycle() != crate::store::EntityStatus::Closed
    });
    let whose = match entity {
        Some(e) => format!("the entity `{}`'s", e.id),
        None => "its entity's".to_string(),
    };
    Some(format!(
        "the loan of {provider} reads as non-deductible, a residence's mortgage: if it is a \
         rental property's, set {whose} `property` to that property's key"
    ))
}

/// The captured debts as typed [`DebtPosition`]s for the optimizer. This is the
/// one place the debt display shape (APR string, balance figures) is read for the
/// optimizer, so a reshape of `debt_view` is caught here — not silently as an empty
/// `tax optimize`. The APR is parsed from the provider's percent string once, and
/// the tax treatment is [`treatment_for`]'s (a debt with none falls back to
/// non-deductible). A debt provider whose newest capture was left out
/// ([`LeftOut`]) is listed with no rate or balance and the cause in
/// [`DebtPosition::left_out`], so the ranking names it as skipped rather
/// than leaving the debt out unseen.
pub fn debts(store: &Store, year: Option<u16>) -> Result<Vec<DebtPosition>, CliError> {
    let snapshot = read_positions(store, year)?;
    let Some(providers) = snapshot.get("providers").and_then(Value::as_array) else {
        return Ok(Vec::new());
    };
    let mut out = Vec::new();
    let left_out: Vec<&Value> = snapshot
        .get("left_out")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter(|l| {
            l.get("provider")
                .and_then(Value::as_str)
                .and_then(source_for)
                .is_some_and(|s| s.kind == PositionKind::Debt)
        })
        .collect();
    let entities = if left_out.is_empty() {
        Vec::new()
    } else {
        store.load_entities()?
    };
    for l in left_out {
        let text = |k: &str| l.get(k).and_then(Value::as_str).unwrap_or_default();
        let provider = text("provider");
        let treatment = treatment_for(&entities, provider);
        out.push(DebtPosition {
            provider: provider.to_string(),
            treatment: treatment.unwrap_or(InterestTreatment::NonDeductible),
            treatment_note: treatment
                .is_none()
                .then(|| unkeyed_mortgage(&entities, provider))
                .flatten(),
            apr: None,
            apr_partial: false,
            principal_balance: None,
            payoff_amount: None,
            left_out: Some(format!(
                "its newest capture ({}) is left out: {} — {}",
                text("as_of"),
                text("reason"),
                text("remedy")
            )),
        });
    }
    for row in providers {
        if row.get("kind").and_then(Value::as_str) != Some(PositionKind::Debt.as_str()) {
            continue;
        }
        let provider = row
            .get("provider")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string();
        let treatment = row
            .get("interest_treatment")
            .and_then(Value::as_str)
            .and_then(InterestTreatment::parse)
            .unwrap_or(InterestTreatment::NonDeductible);
        let apr = row
            .get("interest_rate")
            .and_then(Value::as_str)
            .and_then(|s| Rate::from_percent_str(s).ok());
        let money = |k: &str| {
            row.get(k)
                .and_then(|v| v.get("amount"))
                .and_then(Value::as_str)
                .and_then(|s| Amount::parse(s).ok())
        };
        out.push(DebtPosition {
            treatment_note: row
                .get("interest_treatment_note")
                .and_then(Value::as_str)
                .map(str::to_string),
            provider,
            treatment,
            apr,
            apr_partial: row
                .get("interest_rate_partial")
                .and_then(Value::as_bool)
                .unwrap_or(false),
            principal_balance: money("principal_balance"),
            payoff_amount: money("payoff_amount"),
            left_out: None,
        });
    }
    Ok(out)
}

/// The captured loan figures of a debt snapshot's `loan-summary/v1`, typed for
/// the amortization check (`tax amortize check`). `None` for a snapshot that is
/// not a debt or carries no summary. Each servicer fills its own subset of the
/// shared shape — PennyMac's mortgage publishes the P&I, original terms and
/// year-to-date interest/principal; a student-loan summary publishes none of
/// them — so every field is optional and the check names what is missing.
pub fn captured_loan(snap: &Value) -> Option<crate::estimate::amortization::CapturedLoan> {
    if snap.get("kind").and_then(Value::as_str) != Some(PositionKind::Debt.as_str()) {
        return None;
    }
    let s = snap.get("sources")?.get("loan-summary/v1")?;
    Some(loan_summary(
        snap.get("provider")?.as_str()?,
        snap.get("as_of").and_then(Value::as_str),
        s,
    ))
}

/// One `loan-summary/v1` DTO typed, wherever it was captured — a debt
/// position snapshot ([`captured_loan`]) or the rental capture of the
/// mortgage servicer (`crate::rental`, read by the rental projection).
/// `as_of` is the capture's date.
pub fn loan_summary(
    provider: &str,
    as_of: Option<&str>,
    s: &Value,
) -> crate::estimate::amortization::CapturedLoan {
    use crate::estimate::amortization::{CapturedLoan, Ymd};
    let money = |k: &str| {
        s.pointer(&format!("/{k}/amount"))
            .and_then(Value::as_str)
            .and_then(|a| Amount::parse(a).ok())
    };
    let date = |v: Option<&Value>| v.and_then(Value::as_str).and_then(|d| Ymd::parse(d).ok());
    let count = |k: &str| s.get(k).and_then(Value::as_u64).map(|n| n as u32);
    CapturedLoan {
        provider: provider.to_string(),
        as_of: as_of.and_then(|d| Ymd::parse(d).ok()),
        principal_balance: money("principal_balance"),
        rate: s
            .get("interest_rate")
            .and_then(Value::as_str)
            .and_then(|r| Rate::from_percent_str(r).ok()),
        payment: money("monthly_principal_interest"),
        next_due: date(s.get("due_date").or_else(|| s.get("next_payment_due_date"))),
        original_amount: money("original_amount"),
        term_months: count("term_months"),
        maturity: date(s.get("maturity_date")),
        ytd_interest_paid: money("ytd_interest_paid"),
        ytd_principal_paid: money("ytd_principal_paid"),
        delinquent_payments: count("delinquent_payments"),
    }
}

/// The per-loan balances and rates of a debt snapshot's `loan-list/v1` (the
/// student-loan book), for the 1098-E accrual estimate. A loan missing either
/// figure is left out and counted in the second value, so the caller can say
/// the estimate is partial.
pub fn student_loans(snap: &Value) -> (Vec<crate::estimate::amortization::StudentLoan>, usize) {
    use crate::estimate::amortization::StudentLoan;
    let Some(items) = snap
        .pointer("/sources/loan-list~1v1/items")
        .and_then(Value::as_array)
    else {
        return (Vec::new(), 0);
    };
    let mut loans = Vec::new();
    let mut skipped = 0;
    for item in items {
        let balance = item
            .pointer("/principal_balance/amount")
            .and_then(Value::as_str)
            .and_then(|a| Amount::parse(a).ok());
        let rate = item
            .get("interest_rate")
            .and_then(Value::as_str)
            .and_then(|r| Rate::from_percent_str(r).ok());
        match (balance, rate) {
            (Some(balance), Some(rate)) if !balance.is_negative() => {
                loans.push(StudentLoan { balance, rate })
            }
            _ => skipped += 1,
        }
    }
    (loans, skipped)
}

/// The Form 1098 checks over a set of snapshots (`tax amortize check` and
/// the doctor's `1098-check` row read the same verdicts). A debt snapshot
/// with a `loan-list/v1` book is a student-loan book and gets the year's
/// accrual estimate; any other debt snapshot with a `loan-summary/v1` gets
/// the mortgage check. A book whose `as_of` is not a date is skipped. Pure.
pub fn loan_checks(
    snaps: &[Value],
    tolerance: Amount,
) -> (
    Vec<crate::estimate::amortization::MortgageCheck>,
    Vec<crate::estimate::amortization::StudentLoanEstimate>,
) {
    use crate::estimate::amortization::{
        check_mortgage, student_loan_accrual, StudentLoanEstimate, Ymd,
    };
    let mut mortgages = Vec::new();
    let mut student = Vec::new();
    for snap in snaps {
        if snap.get("kind").and_then(Value::as_str) != Some(PositionKind::Debt.as_str()) {
            continue;
        }
        if snap.pointer("/sources/loan-list~1v1").is_some() {
            let Some(as_of) = snap
                .get("as_of")
                .and_then(Value::as_str)
                .and_then(|d| Ymd::parse(d).ok())
            else {
                continue;
            };
            let (loans, skipped) = student_loans(snap);
            student.push(StudentLoanEstimate {
                provider: snap["provider"].as_str().unwrap_or_default().to_string(),
                as_of,
                loans: loans.len(),
                skipped,
                accrual: student_loan_accrual(&loans, as_of.year),
            });
        } else if let Some(c) = captured_loan(snap) {
            mortgages.push(check_mortgage(&c, tolerance));
        }
    }
    (mortgages, student)
}
