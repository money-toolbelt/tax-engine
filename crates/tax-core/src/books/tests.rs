use super::*;

fn facts(
    kind: Option<&str>,
    nickname: Option<&str>,
    default: bool,
    opened: Option<&str>,
) -> AccountFacts {
    AccountFacts {
        kind: kind.map(str::to_string),
        nickname: nickname.map(str::to_string),
        default,
        opened: opened.map(str::to_string),
    }
}

fn labels(accounts: &[(&str, AccountFacts)]) -> BTreeMap<String, String> {
    let map = accounts
        .iter()
        .map(|(n, f)| (n.to_string(), f.clone()))
        .collect();
    account_labels("Robinhood", &map)
}

#[test]
fn a_nickname_names_the_account() {
    let l = labels(&[
        ("SAMPLE01", facts(Some("individual"), None, true, None)),
        (
            "SAMPLE02",
            facts(Some("individual"), Some("Nickname (sample)"), false, None),
        ),
    ]);
    assert_eq!(l["SAMPLE02"], "Robinhood · Nickname (sample)");
    // The default account is the provider's own book: no label here.
    assert!(!l.contains_key("SAMPLE01"));
}

#[test]
fn a_unique_kind_names_the_account() {
    let l = labels(&[
        ("SAMPLE01", facts(Some("individual"), None, true, None)),
        (
            "SAMPLE04",
            facts(Some("joint_tenancy_with_ros"), None, false, None),
        ),
        ("SAMPLE05", facts(Some("ira_roth"), None, false, None)),
    ]);
    assert_eq!(l["SAMPLE04"], "Robinhood · joint");
    assert_eq!(l["SAMPLE05"], "Robinhood · Roth IRA");
}

#[test]
fn accounts_sharing_a_kind_take_an_ordinal_when_every_one_is_dated() {
    let l = labels(&[
        ("SAMPLE01", facts(Some("individual"), None, true, None)),
        (
            "SAMPLE03",
            facts(Some("individual"), None, false, Some("2025-01-02")),
        ),
        (
            "SAMPLE02",
            facts(Some("individual"), None, false, Some("2024-06-01")),
        ),
    ]);
    // The default first, then by the day each opened — not by number.
    assert_eq!(l["SAMPLE02"], "Robinhood · individual (2)");
    assert_eq!(l["SAMPLE03"], "Robinhood · individual (3)");
}

#[test]
fn undated_accounts_sharing_a_kind_take_their_last_four_digits() {
    let l = labels(&[
        ("SAMPLE01", facts(Some("individual"), None, true, None)),
        ("SAMPLE0002", facts(Some("individual"), None, false, None)),
    ]);
    assert_eq!(l["SAMPLE0002"], "Robinhood · individual …0002");
}

#[test]
fn accounts_sharing_a_nickname_and_last_four_are_numbered() {
    let l = labels(&[
        (
            "AAAA0002",
            facts(Some("individual"), Some("Twin"), false, None),
        ),
        (
            "BBBB0002",
            facts(Some("individual"), Some("Twin"), false, None),
        ),
        (
            "CCCC0003",
            facts(Some("individual"), Some("Twin"), false, None),
        ),
    ]);
    assert_eq!(l["AAAA0002"], "Robinhood · Twin …0002 #1");
    assert_eq!(l["BBBB0002"], "Robinhood · Twin …0002 #2");
    assert_eq!(l["CCCC0003"], "Robinhood · Twin …0003");
    let l = labels(&[
        ("SAMPLE01", facts(Some("individual"), None, true, None)),
        ("AAAA0002", facts(Some("individual"), None, false, None)),
        ("BBBB0002", facts(Some("individual"), None, false, None)),
    ]);
    assert_eq!(l["AAAA0002"], "Robinhood · individual …0002 #1");
    assert_eq!(l["BBBB0002"], "Robinhood · individual …0002 #2");
}

#[test]
fn no_label_shows_the_full_account_number() {
    let l = labels(&[
        ("SAMPLE0001", facts(Some("individual"), None, true, None)),
        ("SAMPLE0002", facts(None, None, false, None)),
        ("SAMPLE0003", facts(Some("individual"), None, false, None)),
        (
            "SAMPLE0004",
            facts(Some("individual"), Some("Twin"), false, None),
        ),
        (
            "SAMPLE0005",
            facts(Some("individual"), Some("Twin"), false, None),
        ),
    ]);
    assert_eq!(l["SAMPLE0002"], "Robinhood · account …0002");
    assert_eq!(l["SAMPLE0004"], "Robinhood · Twin …0004");
    assert_eq!(l["SAMPLE0005"], "Robinhood · Twin …0005");
    for (number, label) in &l {
        assert!(!label.contains(number.as_str()), "{label}");
    }
    assert_eq!(
        crate::accounts::fallback_label("rhd:SAMPLE0009"),
        "rhd · account …0009"
    );
    assert_eq!(crate::accounts::fallback_label("rhd"), "rhd");
}
