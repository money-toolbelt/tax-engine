//! Per-provider account-tax stamp adapters: each maps one provider's wire
//! vocabulary (field names, registration strings) onto the typed inputs of
//! [`account_tax::classify`]. Both capture stores call these — the position
//! store through its registry's `account_tax` field, the income capture
//! directly — so neither store imports the other, and a provider's stamp
//! vocabulary changes in one place.

use serde_json::Value;

use crate::estimate::account_tax::{
    self, AccountTax, Registration, RetirementRegistration, WashOwner,
};

/// m1f's registrations whose income is the household's own 1040 income.
const M1F_HOUSEHOLD_REGISTRATIONS: &[&str] = &["INDIVIDUAL", "JOINT"];

/// The family's registration for a § 529 qualified tuition program account
/// (fidelity-cli's and florida-prepaid-cli's spelling): the one registration
/// every stamping provider reads the same way, since its tax status is the
/// statute's, not the provider's.
pub const EDUCATION_529: &str = "EDUCATION_529";

/// A row stamped with `is_retirement` and `registration` (m1-cli's fields,
/// which etrade-cli and fidelity-cli copied), classified by the provider's
/// own list of the registrations whose income is the household's. A 529 is
/// education savings at any provider ([`EDUCATION_529`]).
fn stamped(row: &Value, household: &[&str]) -> AccountTax {
    let registration = match row.get("registration").and_then(Value::as_str) {
        Some(EDUCATION_529) => Registration::Education529,
        Some(reg) if household.contains(&reg) => Registration::Household,
        Some(reg) => Registration::Other(reg.to_string()),
        None => Registration::Missing,
    };
    account_tax::classify(
        row.get("is_retirement").and_then(Value::as_bool),
        registration,
    )
}

/// m1f stamps every position and dividend row with `is_retirement` and
/// `registration`.
pub fn m1f(row: &Value) -> AccountTax {
    stamped(row, M1F_HOUSEHOLD_REGISTRATIONS)
}

/// E*TRADE's `accountType` values whose income is the household's own 1040
/// income: an individual account and the joint forms (joint tenancy, with
/// right of survivorship, tenancy in common, community property). Every
/// other registration of its roughly ninety (custodial, trust, estate, the
/// business entities, an education account) is named, never assumed.
const ETRD_HOUSEHOLD_REGISTRATIONS: &[&str] =
    &["INDIVIDUAL", "JOINT", "JTTEN", "JTWROS", "TIC", "COMM_PROP"];

/// etrd stamps every position and transaction row with its account's
/// `registration` (E*TRADE's `accountType`) and `is_retirement`, beside
/// `account_type`, all three or none. A row with none (an account its
/// account list does not describe, warned `account-unstamped`, or a
/// transaction row from an etrd before it stamped them) is `Unstamped`;
/// `account_type` alone never stamps a row.
pub fn etrd(row: &Value) -> AccountTax {
    stamped(row, ETRD_HOUSEHOLD_REGISTRATIONS)
}

/// fidelity-cli's registrations (m1-cli's spelling) whose income is the
/// household's own. An HSA, an employer plan and every IRA carry
/// `is_retirement: true`; a 529, custodial or trust account is named.
const FID_HOUSEHOLD_REGISTRATIONS: &[&str] = &["INDIVIDUAL", "JOINT"];

/// fid stamps every position and transaction row with the account tag
/// (`registration`, `is_retirement`). An account whose kind fid could not
/// tell from its name carries neither, and is `Unstamped`.
pub fn fid(row: &Value) -> AccountTax {
    stamped(row, FID_HOUSEHOLD_REGISTRATIONS)
}

/// vanguard-cli stamps every position and transaction row with
/// fidelity-cli's account tag, from the same kind table (vanguard-cli
/// `src/kind.rs`), so its rows read as fid's do. An account whose kind vgd
/// could not tell carries neither field, and is `Unstamped`.
pub fn vgd(row: &Value) -> AccountTax {
    stamped(row, FID_HOUSEHOLD_REGISTRATIONS)
}

/// lincoln-cli stamps every row with fidelity-cli's account tag. It holds
/// retirement plans and IRAs only, so no registration is the household's
/// own taxable account: any other is named, never assumed.
pub fn lnc(row: &Value) -> AccountTax {
    stamped(row, &[])
}

/// florida-prepaid-cli stamps every position, account and transaction row
/// of its 529 plans with the family's 529 tag (`account_kind` `529`,
/// `registration` `EDUCATION_529`, `is_retirement` false). It holds no
/// account of the household's own taxable kind, so any other registration
/// is named, never assumed.
pub fn fpp(row: &Value) -> AccountTax {
    stamped(row, &[])
}

/// A minor's or custodial form of a registration, in any provider's
/// spelling (E*TRADE's `IRA_MINOR`, `TRD_IRA_MINORS`, `ROTH_IRA_MINORS` and
/// `BENF_MINOR_IRA`, a UTMA or UGMA account, a custodial one).
fn minors(registration: &str) -> bool {
    let reg = registration.to_ascii_uppercase();
    ["MINOR", "CUSTOD", "UTMA", "UGMA"]
        .iter()
        .any(|form| reg.contains(form))
}

/// Whose acquisition a retirement row's purchases are, from the row's
/// `field` (its registration). A minor's or custodial form is someone
/// else's whatever else it names. `own` lists the holder's own accounts;
/// `inherited` says which registrations are a beneficiary IRA and whether
/// that beneficiary is the holder (`Some(true)`) or a trust or estate
/// (`Some(false)`).
fn retirement_owner(
    row: &Value,
    field: &str,
    own: &[&str],
    inherited: fn(&str) -> Option<bool>,
) -> WashOwner {
    let reg = row.get(field).and_then(Value::as_str).unwrap_or_default();
    let registration = if minors(reg) {
        RetirementRegistration::Other(reg.to_string())
    } else if own.contains(&reg) {
        RetirementRegistration::Own
    } else {
        match inherited(reg) {
            Some(true) => RetirementRegistration::Inherited,
            Some(false) => RetirementRegistration::Other(reg.to_string()),
            None => RetirementRegistration::Unplaced(reg.to_string()),
        }
    };
    account_tax::wash_owner(registration)
}

/// m1f's own retirement registrations (m1-cli docs/api.md). M1 offers no
/// inherited IRA.
const M1F_OWN_RETIREMENT: &[&str] = &["TRADITIONAL_IRA", "ROTH_IRA", "SEP_IRA"];

/// Whose acquisition an m1f retirement row's purchases are.
pub fn m1f_owner(row: &Value) -> WashOwner {
    retirement_owner(row, "registration", M1F_OWN_RETIREMENT, |_| None)
}

/// rhd's own retirement designations (robinhood-cli docs/api.md §3.2).
const RHD_OWN_RETIREMENT: &[&str] = &["ira_traditional", "ira_roth"];

/// Whose acquisition an rhd retirement row's purchases are, by its
/// `account_kind`.
pub fn rhd_owner(row: &Value) -> WashOwner {
    retirement_owner(row, "account_kind", RHD_OWN_RETIREMENT, |_| None)
}

/// E*TRADE's own retirement `accountType`s: the traditional, rollover,
/// Roth, SEP and SIMPLE IRAs, and the employer plans (the solo 401(k)s, the
/// money-purchase and profit-sharing plans).
const ETRD_OWN_RETIREMENT: &[&str] = &[
    "IRA",
    "IRA_ROLLOVER",
    "ROTHIRA",
    "CONVERSION_ROTH_IRA",
    "SEPIRA",
    "SARSEPIRA",
    "SIMPLE_IRA",
    "INDIVIDUAL_K",
    "ROTH_INDIVIDUAL_K",
    "MONEY_PURCHASE",
    "PROFIT_SHARING",
];

/// E*TRADE's beneficiary IRAs, the `BENF` forms. One a trust or an estate
/// inherited (`BENF_TRUST_IRA`, `BENF_ROTH_ESTATE_IRA`, …) is that
/// taxpayer's, not the holder's.
fn etrd_inherited(registration: &str) -> Option<bool> {
    registration
        .starts_with("BENF")
        .then(|| !(registration.contains("TRUST") || registration.contains("ESTATE")))
}

/// Whose acquisition an etrd retirement row's purchases are.
pub fn etrd_owner(row: &Value) -> WashOwner {
    retirement_owner(row, "registration", ETRD_OWN_RETIREMENT, etrd_inherited)
}

/// fidelity-cli's own retirement registrations (`account::KINDS`): every
/// IRA but the inherited one, an HSA, and an employer plan (a 401(k),
/// 403(b) or 457(b)).
const FID_OWN_RETIREMENT: &[&str] = &[
    "IRA",
    "ROLLOVER_IRA",
    "ROTH_IRA",
    "SEP_IRA",
    "SIMPLE_IRA",
    "HSA",
    "EMPLOYER_PLAN",
];

/// Whose acquisition a retirement row of fpp's is: none is, since fpp lists
/// 529 plans only, so a row that ever reads as retirement is unplaced.
pub fn fpp_owner(row: &Value) -> WashOwner {
    retirement_owner(row, "registration", &[], |_| None)
}

/// Whose acquisition a fid retirement row's purchases are. Its inherited
/// IRA is `INHERITED_IRA`.
pub fn fid_owner(row: &Value) -> WashOwner {
    retirement_owner(row, "registration", FID_OWN_RETIREMENT, |reg| {
        (reg == "INHERITED_IRA").then_some(true)
    })
}

/// The account inside a provider's login a row belongs to, as the provider
/// tags it. Read through the registry's per-provider reader
/// ([`AccountReader`]), so the generic readers never name a provider's
/// fields.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AccountTag {
    /// The account's number; `None` when the row names its kind only.
    pub number: Option<String>,
    /// The provider's designation of the account (`individual`, `ira_roth`…).
    pub kind: String,
    /// The login's default account.
    pub default: bool,
}

impl AccountTag {
    /// The book the row belongs to: `None` for the default account (and a
    /// row naming no number), else the account number.
    pub fn book(&self) -> Option<String> {
        if self.default {
            None
        } else {
            self.number.clone()
        }
    }
}

/// A provider's account-tag reader: `None` for a row that carries no tag
/// (a capture from before the provider read every account).
pub type AccountReader = fn(&Value) -> Option<AccountTag>;

/// rhd's tags on an every-account read (`--all-accounts`):
/// `account_number`, `account_kind`, and `account_default: true` on the
/// login's default account. A row without `account_kind` predates the
/// tags; it is the default account's even when it names its number.
pub fn rhd_account(row: &Value) -> Option<AccountTag> {
    let kind = row.get("account_kind").and_then(Value::as_str)?;
    Some(AccountTag {
        number: row
            .get("account_number")
            .and_then(Value::as_str)
            .filter(|n| !n.is_empty())
            .map(str::to_string),
        kind: kind.to_string(),
        default: row.get("account_default").and_then(Value::as_bool) == Some(true),
    })
}

/// The brokerage profile's account tag (etrade-cli, fidelity-cli): every
/// row names its account by `account_id` (etrd: E*TRADE's account key; fid:
/// the shortest unique tail of the number) and its kind by `account_kind`
/// (fid's family spelling), else `registration` (etrd), lowercased. These
/// logins have no default account, so each account keeps its own book. A
/// row naming no account carries no tag.
pub fn brokerage_account(row: &Value) -> Option<AccountTag> {
    let text = |key: &str| {
        row.get(key)
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
    };
    let number = text("account_id").or_else(|| text("account_number"))?;
    let kind = text("account_kind")
        .or_else(|| text("registration"))
        .map_or_else(|| "unknown".to_string(), str::to_ascii_lowercase);
    Some(AccountTag {
        number: Some(number.to_string()),
        kind,
        default: false,
    })
}

/// A provider's account reading, one shape for both capture registries
/// (`positions::PositionSource::account`, `trades::TradeSource::accounts`):
/// the tag naming each row's account, when the provider tags rows, and the
/// account-tax stamp that says whose return the account's income is, and,
/// for a retirement account's row, whose acquisition its purchases are
/// (§ 1091).
#[derive(Clone, Copy)]
pub struct AccountStamp {
    pub tag: Option<AccountReader>,
    pub tax: fn(&Value) -> AccountTax,
    /// Read only for a row `tax` calls [`AccountTax::Retirement`].
    pub owner: fn(&Value) -> WashOwner,
}

impl AccountStamp {
    /// The row's account tag, when the provider tags rows and this one has
    /// a tag.
    pub fn tag_of(&self, row: &Value) -> Option<AccountTag> {
        self.tag.and_then(|read| read(row))
    }
}

/// m1f stamps its rows' tax status but tags no account.
pub const M1F: AccountStamp = AccountStamp {
    tag: None,
    tax: m1f,
    owner: m1f_owner,
};

/// rhd tags every row of an every-account read and stamps it by its kind.
pub const RHD: AccountStamp = AccountStamp {
    tag: Some(rhd_account),
    tax: rhd,
    owner: rhd_owner,
};

/// etrd tags each row with its account and stamps it with the account's
/// registration.
pub const ETRD: AccountStamp = AccountStamp {
    tag: Some(brokerage_account),
    tax: etrd,
    owner: etrd_owner,
};

/// fid tags and stamps every row the same way.
pub const FID: AccountStamp = AccountStamp {
    tag: Some(brokerage_account),
    tax: fid,
    owner: fid_owner,
};

/// lnc tags every row as fid does, and stamps it as a retirement CLI
/// ([`lnc`]); whose acquisition a row is reads as fid's.
pub const LNC: AccountStamp = AccountStamp {
    tag: Some(brokerage_account),
    tax: lnc,
    owner: fid_owner,
};

/// vgd tags and stamps every row as fid does.
pub const VGD: AccountStamp = AccountStamp {
    tag: Some(brokerage_account),
    tax: vgd,
    owner: fid_owner,
};

/// fpp tags each row with its plan (`account_id`, the plan number's last
/// four) and stamps it as a 529.
pub const FPP: AccountStamp = AccountStamp {
    tag: Some(brokerage_account),
    tax: fpp,
    owner: fpp_owner,
};

/// rhd's account designations whose income is the household's own 1040
/// income (robinhood-cli docs/api.md §3.2: `individual` and the joint
/// registrations; `cash`/`margin` is the coarser designation rhd falls back
/// to when the richer one is absent, and only a self-directed account has
/// it).
fn rhd_household(kind: &str) -> bool {
    matches!(kind, "individual" | "cash" | "margin") || kind.starts_with("joint")
}

/// rhd tags every row of an every-account read (`--all-accounts`) with
/// `account_kind`, the account's designation (`individual`,
/// `ira_traditional`, `ira_roth`, `joint_tenancy_with_ros`, …). A row with
/// no `account_kind` predates the tags: rhd read the login's default
/// account only, so the row is `Unreported` (assumed taxable, as every rhd
/// row was before), never `Unstamped`.
pub fn rhd(row: &Value) -> AccountTax {
    let Some(kind) = row.get("account_kind").and_then(Value::as_str) else {
        return AccountTax::Unreported;
    };
    let retirement = kind.starts_with("ira") || kind.contains("roth") || kind.contains("401k");
    let registration = if rhd_household(kind) {
        Registration::Household
    } else {
        Registration::Other(kind.to_string())
    };
    account_tax::classify(Some(retirement), registration)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_rhd_adapter_maps_its_account_kinds() {
        let tax = |kind: Option<&str>| {
            let mut row = serde_json::json!({ "symbol": "AAA" });
            if let Some(kind) = kind {
                row["account_kind"] = serde_json::json!(kind);
            }
            rhd(&row)
        };
        assert_eq!(tax(Some("individual")), AccountTax::Household);
        assert_eq!(tax(Some("joint_tenancy_with_ros")), AccountTax::Household);
        assert_eq!(tax(Some("ira_traditional")), AccountTax::Retirement);
        assert_eq!(tax(Some("ira_roth")), AccountTax::Retirement);
        assert_eq!(
            tax(Some("custodial")),
            AccountTax::NotHousehold("custodial".into())
        );
        // A row from before the tags: the default account, assumed taxable.
        assert_eq!(tax(None), AccountTax::Unreported);
    }

    #[test]
    fn the_brokerage_adapters_map_their_registrations() {
        let row = |reg: Option<&str>, ret: Option<bool>| {
            let mut row = serde_json::json!({ "symbol": "AAA", "account_id": "dummyKey1111" });
            if let Some(reg) = reg {
                row["registration"] = serde_json::json!(reg);
            }
            if let Some(ret) = ret {
                row["is_retirement"] = serde_json::json!(ret);
            }
            row
        };
        assert_eq!(
            etrd(&row(Some("INDIVIDUAL"), Some(false))),
            AccountTax::Household
        );
        assert_eq!(
            etrd(&row(Some("JTWROS"), Some(false))),
            AccountTax::Household
        );
        assert_eq!(
            etrd(&row(Some("ROTHIRA"), Some(true))),
            AccountTax::Retirement
        );
        assert_eq!(
            etrd(&row(Some("CUSTODIAL"), Some(false))),
            AccountTax::NotHousehold("CUSTODIAL".into())
        );
        // etrd's row naming an account its list does not describe carries
        // its account_id but none of the stamp: named, never assumed. An
        // account_type alone does not stamp it.
        assert_eq!(etrd(&row(None, None)), AccountTax::Unstamped);
        let mut typed_only = row(None, None);
        typed_only["account_type"] = serde_json::json!("MARGIN");
        assert_eq!(etrd(&typed_only), AccountTax::Unstamped);
        assert_eq!(fid(&row(Some("JOINT"), Some(false))), AccountTax::Household);
        assert_eq!(fid(&row(Some("HSA"), Some(true))), AccountTax::Retirement);
        // A 529 is education savings at any stamping provider, not a
        // registration that needs the owner's decision.
        assert_eq!(
            fid(&row(Some("EDUCATION_529"), Some(false))),
            AccountTax::Education529
        );
        assert_eq!(
            fpp(&row(Some("EDUCATION_529"), Some(false))),
            AccountTax::Education529
        );
        assert_eq!(
            fpp(&row(Some("INDIVIDUAL"), Some(false))),
            AccountTax::NotHousehold("INDIVIDUAL".into())
        );
        assert_eq!(fpp(&row(None, None)), AccountTax::Unstamped);
        // An account fid could not type carries neither field.
        assert_eq!(fid(&row(None, None)), AccountTax::Unstamped);
    }

    #[test]
    fn the_brokerage_tag_names_each_account_by_its_id_and_kind() {
        let fid_row = serde_json::json!({ "account_id": "1111", "account_number": "…1111",
                                          "account_kind": "ira_roth", "registration": "ROTH_IRA" });
        assert_eq!(
            brokerage_account(&fid_row),
            Some(AccountTag {
                number: Some("1111".into()),
                kind: "ira_roth".into(),
                default: false,
            })
        );
        let etrd_row =
            serde_json::json!({ "account_id": "dummyKey1111", "registration": "INDIVIDUAL" });
        let tag = brokerage_account(&etrd_row).unwrap();
        assert_eq!(tag.kind, "individual");
        assert_eq!(tag.book(), Some("dummyKey1111".into()));
        assert_eq!(
            brokerage_account(&serde_json::json!({ "symbol": "AAA" })),
            None
        );
    }

    #[test]
    fn the_m1f_adapter_maps_its_vocabulary() {
        let tax = |reg: Option<&str>, ret: Option<bool>| {
            let mut row = serde_json::json!({ "symbol": "VTI" });
            if let Some(reg) = reg {
                row["registration"] = serde_json::json!(reg);
            }
            if let Some(ret) = ret {
                row["is_retirement"] = serde_json::json!(ret);
            }
            m1f(&row)
        };
        assert_eq!(tax(Some("INDIVIDUAL"), Some(false)), AccountTax::Household);
        assert_eq!(tax(Some("JOINT"), Some(false)), AccountTax::Household);
        assert_eq!(tax(Some("ROTH_IRA"), Some(true)), AccountTax::Retirement);
        assert_eq!(
            tax(Some("CUSTODIAL"), Some(false)),
            AccountTax::NotHousehold("CUSTODIAL".into())
        );
        // A missing registration is an incomplete stamp, not a registration.
        assert_eq!(tax(None, Some(false)), AccountTax::Unstamped);
        assert_eq!(tax(None, Some(true)), AccountTax::Retirement);
        assert_eq!(tax(Some("INDIVIDUAL"), None), AccountTax::Unstamped);
    }

    /// Each provider's retirement registrations, placed: the holder's own
    /// account and an inherited IRA are the household's, a minor's,
    /// custodial, trust's or estate's IRA is someone else's, and a
    /// registration the vocabulary does not list is unknown.
    #[test]
    fn the_owner_readers_place_each_retirement_registration() {
        let reg = |field: &str, value: &str| serde_json::json!({ field: value });
        for r in [
            "IRA",
            "ROTHIRA",
            "SEPIRA",
            "INDIVIDUAL_K",
            "BENFIRA",
            "BENFROTHIRA",
        ] {
            assert_eq!(
                etrd_owner(&reg("registration", r)),
                WashOwner::Household,
                "{r}"
            );
        }
        for r in [
            "IRA_MINOR",
            "TRD_IRA_MINORS",
            "ROTH_IRA_MINORS",
            "BENF_MINOR_IRA",
            "BENF_TRUST_IRA",
            "BENF_ROTH_ESTATE_IRA",
            "UTMA_IRA",
        ] {
            assert_eq!(
                etrd_owner(&reg("registration", r)),
                WashOwner::Other(r.into()),
                "{r}"
            );
        }
        assert_eq!(
            etrd_owner(&reg("registration", "PREFIRACD")),
            WashOwner::Unknown("PREFIRACD".into())
        );
        for r in ["IRA", "ROTH_IRA", "HSA", "EMPLOYER_PLAN", "INHERITED_IRA"] {
            assert_eq!(
                fid_owner(&reg("registration", r)),
                WashOwner::Household,
                "{r}"
            );
        }
        assert_eq!(
            fid_owner(&reg("registration", "CUSTODIAL")),
            WashOwner::Other("CUSTODIAL".into())
        );
        assert_eq!(
            fid_owner(&serde_json::json!({})),
            WashOwner::Unknown(String::new())
        );
        assert_eq!(
            rhd_owner(&reg("account_kind", "ira_roth")),
            WashOwner::Household
        );
        assert_eq!(
            rhd_owner(&reg("account_kind", "ira_custodial")),
            WashOwner::Other("ira_custodial".into())
        );
        assert_eq!(
            m1f_owner(&reg("registration", "ROTH_IRA")),
            WashOwner::Household
        );
    }
}
