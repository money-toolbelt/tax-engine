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

/// sfi's Invest rows stamp as etrd's do, tag each account by its SoFi
/// id, and place no retirement registration, since none has been seen.
#[test]
fn the_sfi_adapter_stamps_invest_rows_as_etrd_does() {
    let row = |reg: Option<&str>, ret: Option<bool>| {
        let mut row = serde_json::json!({ "symbol": "AAA", "account_id": "sample-1",
                                          "account_number": "SAMPLE2222" });
        if let Some(reg) = reg {
            row["registration"] = serde_json::json!(reg);
        }
        if let Some(ret) = ret {
            row["is_retirement"] = serde_json::json!(ret);
        }
        row
    };
    assert_eq!(
        sfi(&row(Some("INDIVIDUAL"), Some(false))),
        AccountTax::Household
    );
    assert_eq!(sfi(&row(Some("JOINT"), Some(false))), AccountTax::Household);
    assert_eq!(
        sfi(&row(Some("ROTH_IRA"), Some(true))),
        AccountTax::Retirement
    );
    assert_eq!(
        sfi(&row(Some("CUSTODIAL"), Some(false))),
        AccountTax::NotHousehold("CUSTODIAL".into())
    );
    assert_eq!(sfi(&row(None, None)), AccountTax::Unstamped);
    // Each row's account is its SoFi id.
    let tag = SFI.tag_of(&row(Some("INDIVIDUAL"), Some(false))).unwrap();
    assert_eq!(tag.number.as_deref(), Some("sample-1"));
    assert_eq!(tag.kind, "individual");
    // No SoFi retirement registration has been seen live: none is placed.
    assert!(matches!(
        sfi_owner(&serde_json::json!({ "registration": "ROTH_IRA" })),
        WashOwner::Unknown(_)
    ));
}

/// wfr's account types, one case per branch: whose book a row is, and whose
/// acquisition a retirement row's purchase is.
#[test]
fn the_wfr_adapter_maps_its_account_types() {
    let row = |kind: Option<&str>| {
        let mut row = serde_json::json!({ "symbol": "AAA", "account_id": "ACCT-XXXX-0001" });
        if let Some(kind) = kind {
            row["account_type"] = serde_json::json!(kind);
        }
        row
    };
    let tax = |kind: Option<&str>| wfr(&row(kind));
    for household in [
        "PERSONAL",
        "INDIVIDUAL",
        "JOINT",
        "TAXABLE_INVESTMENT",
        "PERSONAL_STOCK",
    ] {
        assert_eq!(tax(Some(household)), AccountTax::Household, "{household}");
    }
    for retirement in ["IRA_ROTH_NEW", "IRA_TRADITIONAL", "ROLLOVER_401K"] {
        assert_eq!(
            tax(Some(retirement)),
            AccountTax::Retirement,
            "{retirement}"
        );
    }
    assert_eq!(tax(Some("COLLEGE_529")), AccountTax::Education529);
    assert_eq!(tax(Some("TRUST")), AccountTax::NotHousehold("TRUST".into()));
    assert_eq!(tax(None), AccountTax::Unstamped);

    let owner = |kind: &str| wfr_owner(&row(Some(kind)));
    assert_eq!(owner("IRA_ROTH_NEW"), WashOwner::Household);
    assert_eq!(owner("ROLLOVER_401K"), WashOwner::Household);
    assert_eq!(
        owner("IRA_CUSTODIAL"),
        WashOwner::Other("IRA_CUSTODIAL".into())
    );
    assert_eq!(
        owner("INHERITED_IRA"),
        WashOwner::Unknown("INHERITED_IRA".into())
    );
    assert_eq!(
        owner("IRA_BENEFICIARY"),
        WashOwner::Unknown("IRA_BENEFICIARY".into())
    );

    // The tag: the account id, kind the type lowercased; none without an id.
    let tag = wfr_account(&row(Some("JOINT"))).unwrap();
    assert_eq!(tag.number.as_deref(), Some("ACCT-XXXX-0001"));
    assert_eq!(tag.kind, "joint");
    let mut bare = row(Some("JOINT"));
    bare.as_object_mut().unwrap().remove("account_id");
    assert!(wfr_account(&bare).is_none());
}
