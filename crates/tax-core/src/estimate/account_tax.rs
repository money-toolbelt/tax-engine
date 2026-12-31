//! Whose return an account's income lands on — the one policy every reader of
//! a provider's per-account tax stamp applies, so the income capture and the
//! holdings join cannot disagree about an account.
//!
//! A provider that stamps its rows with the account's tax status is read
//! through [`classify`], on typed inputs: the capture layer owns each
//! provider's wire vocabulary and maps it to a retirement flag and a
//! [`Registration`] (the adapters live in `crate::stamps`). A
//! retirement account's income is not current-year taxable income; any
//! registration that is not the household's own (custodial income is the
//! child's, a trust or business files its own return) and a row missing the
//! retirement flag are named, never guessed. A provider that does not stamp
//! at all is `Unreported`: assumed taxable (the assumption every feed ran on
//! before stamps existed) and named.
//!
//! [`AccountTax::treatment`] is the one decision both consumers apply: the
//! income summation and the holdings join match on [`Treatment`], each with
//! its own consequence (a refusal for income, a note for positions).
//!
//! A § 529 qualified tuition program account is its own status
//! ([`AccountTax::Education529`]), never a retirement account: its earnings
//! are not income (§ 529(a), (c)(1)), so its rows are in no taxable figure.
//! Its purchases are no wash-sale replacement either, unlike a retirement
//! account's: the trades capture never holds them for the wash pass
//! (docs/estimation.md "529 plans" has the reasoning).

/// Whose account a stamped row's registration names, as mapped from the
/// provider's own vocabulary by the capture layer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Registration {
    /// The household's own individual or joint account.
    Household,
    /// A § 529 qualified tuition program account (the family spelling
    /// `EDUCATION_529`).
    Education529,
    /// Any other registration, verbatim from the provider for the message.
    Other(String),
    /// The row names no registration: half the stamp is missing.
    Missing,
}

/// An account's tax status, as read from a provider's stamp (or its absence).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AccountTax {
    /// The household's own taxable account, read from the provider's stamp.
    Household,
    /// A provider that does not stamp its rows with the account's tax status.
    /// Treated as the household's taxable account — an assumption, not a
    /// reading — and named in a note so the assumption is visible.
    Unreported,
    /// A tax-advantaged retirement account (the provider's own flag).
    Retirement,
    /// A § 529 qualified tuition program account. Its earnings are not
    /// income of the owner or the beneficiary while they stay in the plan
    /// (§ 529(a), (c)(1)), so its dividends, distributions and trades feed
    /// no taxable figure, no Form 8949 row and no loss-harvest screen; a
    /// withdrawal is a Form 1099-Q event instead. Not a retirement account,
    /// and not retirement money in the household's picture.
    Education529,
    /// A taxable account whose income does not go on the return's own 1040
    /// income. Carries the registration for the message.
    NotHousehold(String),
    /// A row from a stamping provider whose stamp is incomplete (no
    /// retirement flag, or a non-retirement row with no registration) — an
    /// older provider CLI, or a shape change.
    Unstamped,
}

/// What a consumer does with a row of a given [`AccountTax`] status.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Treatment {
    /// Counts in the return's taxable figures, read from a stamp.
    Taxable,
    /// Counts as taxable on an assumption, not a reading (no stamp to
    /// read); consumers name the provider in a note.
    AssumedTaxable,
    /// In neither taxable figure; its total is noted.
    Sheltered,
    /// A § 529 account's: in neither taxable figure, like a sheltered row,
    /// but education savings rather than retirement money, so each consumer
    /// names it as such and none applies a retirement rule to it (an IRA's
    /// withholding, Rev. Rul. 2008-5).
    Education,
    /// Whose return it lands on is an owner decision: refused (income) or set
    /// aside (holdings), with this reason.
    Refuse(RefuseReason),
}

/// Why the policy cannot decide a row on its own. `Display` renders a
/// standalone clause, so each consumer frames it ("… is refused: {reason}").
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RefuseReason {
    /// A taxable account whose income does not go on the return's own 1040
    /// income; carries the registration.
    NotHousehold(String),
    /// A stamping provider's row with an incomplete stamp.
    Unstamped,
}

impl std::fmt::Display for RefuseReason {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            RefuseReason::NotHousehold(reg) => write!(
                f,
                "the account is registered `{reg}`, whose income does not go on the return's \
                 own 1040 without a decision"
            ),
            RefuseReason::Unstamped => f.write_str(
                "the row's account-tax stamp is incomplete (no retirement-account flag, or \
                 no registration); update the provider CLI so the account's tax status is \
                 known",
            ),
        }
    }
}

/// Classify a stamped row: the retirement flag decides first, then the
/// registration. A missing flag is `Unstamped` whatever the registration; a
/// non-retirement row with no registration is `Unstamped` too.
pub fn classify(is_retirement: Option<bool>, registration: Registration) -> AccountTax {
    match (is_retirement, registration) {
        (None, _) => AccountTax::Unstamped,
        (Some(true), _) => AccountTax::Retirement,
        (Some(false), Registration::Household) => AccountTax::Household,
        (Some(false), Registration::Education529) => AccountTax::Education529,
        (Some(false), Registration::Other(reg)) => AccountTax::NotHousehold(reg),
        (Some(false), Registration::Missing) => AccountTax::Unstamped,
    }
}

/// What a retirement account's registration says about whose account it is,
/// as the capture layer maps the provider's vocabulary (`crate::stamps`).
/// [`classify`] decides that the account is a retirement account; this
/// decides whose acquisition its purchases are.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RetirementRegistration {
    /// The holder's own IRA, Roth IRA, SEP, SIMPLE, HSA or employer plan
    /// (a 401(k), a 403(b) and the like).
    Own,
    /// An IRA the holder inherited as its beneficiary.
    Inherited,
    /// A registration whose owner or beneficiary is someone other than the
    /// login's holder: a minor's or custodial IRA, or an IRA a trust or an
    /// estate inherited. Verbatim, for the message.
    Other(String),
    /// A registration the provider's vocabulary does not place, or none.
    /// Verbatim (empty when the row names none), for the message.
    Unplaced(String),
}

/// Whose acquisition a purchase kept off the taxable books is, for § 1091.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WashOwner {
    /// A return taxpayer's. The wash pass applies the purchase.
    Household,
    /// Someone else's, such as a child's. The purchase is named and never
    /// applied. Carries the registration.
    Other(String),
    /// Not known. The purchase is named and never applied. Carries the
    /// registration, or the account kind when the row names none.
    Unknown(String),
}

/// Whose acquisition a retirement account's purchase is (§ 1091(a)).
///
/// - A return taxpayer's own account is the household's (Rev. Rul.
///   2008-5). A spouse's purchase counts too (Pub 550, "Wash Sales").
/// - An inherited IRA under the household's own login is the household's.
///   The beneficiary owns and directs the account, so the ruling's reasoning
///   holds. No ruling or regulation addresses it: this is tax-cli's call.
/// - A minor's or custodial IRA is the child's acquisition, and § 1091 is
///   not extended to a child. An IRA a trust or an estate inherited is that
///   taxpayer's. Both are someone else's.
/// - A registration the vocabulary does not place is unknown.
pub fn wash_owner(registration: RetirementRegistration) -> WashOwner {
    match registration {
        RetirementRegistration::Own | RetirementRegistration::Inherited => WashOwner::Household,
        RetirementRegistration::Other(reg) => WashOwner::Other(reg),
        RetirementRegistration::Unplaced(reg) => WashOwner::Unknown(reg),
    }
}

impl AccountTax {
    /// The policy's decision for this status. Exhaustive with no wildcard, so
    /// a new status must choose its treatment here before it compiles.
    pub fn treatment(&self) -> Treatment {
        match self {
            AccountTax::Household => Treatment::Taxable,
            AccountTax::Unreported => Treatment::AssumedTaxable,
            AccountTax::Retirement => Treatment::Sheltered,
            AccountTax::Education529 => Treatment::Education,
            AccountTax::NotHousehold(reg) => {
                Treatment::Refuse(RefuseReason::NotHousehold(reg.clone()))
            }
            AccountTax::Unstamped => Treatment::Refuse(RefuseReason::Unstamped),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_retirement_flag_decides_first() {
        assert_eq!(
            classify(Some(true), Registration::Other("ROTH_IRA".into())),
            AccountTax::Retirement
        );
        // A flagged account is sheltered whatever its registration says.
        assert_eq!(
            classify(Some(true), Registration::Household),
            AccountTax::Retirement
        );
    }

    #[test]
    fn only_the_household_registration_is_the_household() {
        assert_eq!(
            classify(Some(false), Registration::Household),
            AccountTax::Household
        );
        assert_eq!(
            classify(Some(false), Registration::Other("CUSTODIAL".into())),
            AccountTax::NotHousehold("CUSTODIAL".into())
        );
    }

    /// A 529 is its own status, not a retirement account and not a
    /// registration that needs the owner's decision.
    #[test]
    fn a_529_registration_is_education_savings() {
        assert_eq!(
            classify(Some(false), Registration::Education529),
            AccountTax::Education529
        );
        assert_eq!(
            classify(None, Registration::Education529),
            AccountTax::Unstamped
        );
    }

    #[test]
    fn a_missing_registration_is_an_incomplete_stamp_unless_retirement() {
        assert_eq!(
            classify(Some(false), Registration::Missing),
            AccountTax::Unstamped
        );
        assert_eq!(
            classify(Some(true), Registration::Missing),
            AccountTax::Retirement
        );
    }

    #[test]
    fn a_missing_flag_is_unstamped_and_explained() {
        let status = classify(None, Registration::Household);
        assert_eq!(status, AccountTax::Unstamped);
        assert_eq!(
            status.treatment(),
            Treatment::Refuse(RefuseReason::Unstamped)
        );
        assert!(RefuseReason::Unstamped
            .to_string()
            .contains("retirement-account flag"));
    }

    #[test]
    fn only_a_return_taxpayers_retirement_purchase_is_the_households() {
        assert_eq!(
            wash_owner(RetirementRegistration::Own),
            WashOwner::Household
        );
        assert_eq!(
            wash_owner(RetirementRegistration::Inherited),
            WashOwner::Household
        );
        assert_eq!(
            wash_owner(RetirementRegistration::Other("ROTH_IRA_MINORS".into())),
            WashOwner::Other("ROTH_IRA_MINORS".into())
        );
        assert_eq!(
            wash_owner(RetirementRegistration::Unplaced("NEW_KIND".into())),
            WashOwner::Unknown("NEW_KIND".into())
        );
    }

    #[test]
    fn each_status_has_one_treatment() {
        assert_eq!(AccountTax::Household.treatment(), Treatment::Taxable);
        assert_eq!(
            AccountTax::Unreported.treatment(),
            Treatment::AssumedTaxable
        );
        assert_eq!(AccountTax::Retirement.treatment(), Treatment::Sheltered);
        assert_eq!(AccountTax::Education529.treatment(), Treatment::Education);
        assert_eq!(
            AccountTax::NotHousehold("TRUST".into()).treatment(),
            Treatment::Refuse(RefuseReason::NotHousehold("TRUST".into()))
        );
    }
}
